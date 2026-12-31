//! Group 4.14: compaction and the run summary (the token count's unit tests are in
//! `src/context.rs` and `src/compactor.rs`).

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;
use stonetread_core::{
    Answer, Compaction, ContextPolicy, ErrorCode, Message, ModelCallPurpose, ModelError,
    ModelProvider, ModelRequest, ModelSpec, ModelStream, Outcome, RunStatus, SummaryPolicy, Usage,
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::tools::{held, send_mail};
use support::*;

fn small_window() -> ModelSpec {
    ModelSpec::new().context_window(50)
}

fn policy(compaction: Compaction, run_summary: SummaryPolicy) -> ContextPolicy {
    ContextPolicy::new()
        .compaction(compaction)
        .run_summary(run_summary)
}

async fn compaction_rows(
    h: &Harness,
    run: &stonetread_core::RunRef,
) -> Vec<stonetread_core::ModelCallRecord> {
    h.base
        .model_calls(run)
        .await
        .unwrap()
        .into_iter()
        .filter(|call| call.purpose == ModelCallPurpose::Compaction)
        .collect()
}

#[tokio::test]
async fn a_request_over_the_trigger_is_compacted_before_it_is_sent() {
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(2_000))
        .then_text("앞부분 요약")
        .then_text("done");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let long: Vec<Message> = (1..=30)
        .map(|i| said("minsu", &format!("{i}: {}", "가".repeat(100))))
        .collect();
    h.a().engine.append(&t, long).await.unwrap();
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    handle.wait().await.unwrap();
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0]
            .instructions()
            .starts_with("Summarize the conversation")
    );
    assert_empty(&requests[0].tool_names());
    // Summary models choose their own defaults. Some reject reasoning.effort=none.
    assert_eq!(requests[0].request.params.thinking, None);
    // The conversation written out for the summary is the framework's own message (D25).
    assert_eq!(
        requests[0].request.messages[0].framework(),
        None,
        "the system message"
    );
    assert_eq!(
        marks(&requests[0]),
        [Some(stonetread_core::FrameworkMessage::CompactionInput)]
    );
    assert_eq!(
        texts(&requests[1])[0],
        "The conversation before this point, summarized:\n앞부분 요약"
    );
    assert_eq!(texts(&requests[1]).len(), 21, "the summary and the 20 kept");
    let calls = h.base.model_calls(&handle.run_ref()).await.unwrap();
    assert_eq!(calls[0].purpose, ModelCallPurpose::Step);
    assert_eq!(calls[1].purpose, ModelCallPurpose::Compaction);
    assert_eq!(model.remaining(), 0);
}

/// D25, place 6: when what is summarized ends on the agent's own answer, the summary request
/// leaves the framework's "continue" message out; it is found by its mark, not its text.
#[tokio::test]
async fn the_summary_request_leaves_the_continue_message_out() {
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(2_000))
        .then_text("앞부분 요약")
        .then_text("done");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let line = |i: usize| format!("{i}: {}", "가".repeat(100));
    let mut long: Vec<Message> = (1..=9).map(|i| said("minsu", &line(i))).collect();
    long.push(Message::assistant(line(10)).author(stonetread_core::Author::new("a")));
    long.extend((11..=30).map(|i| said("minsu", &line(i))));
    h.a().engine.append(&t, long).await.unwrap();
    h.a()
        .engine
        .run(ask(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let requests = model.requests();
    let summarized = requests[0].messages()[0].text().to_owned();
    let last = summarized.rsplit("\n\n").next().unwrap();
    assert!(
        last.starts_with("assistant: 10: "),
        "what is summarized ends on the agent's own answer: {last}"
    );
    assert!(!summarized.contains("user: Continue."), "{summarized}");
    assert_eq!(model.remaining(), 0);
}

/// The case that tells the mark from the text (the review of 2026-11-17, item 5): an
/// application's own message whose text is exactly "Continue." is part of the conversation, so
/// the summary input keeps it, as the last thing it holds.
#[tokio::test]
async fn an_applications_continue_message_stays_in_the_summary_input() {
    for own in [
        Message::system("Continue."),
        Message::developer("Continue."),
    ] {
        let model = ScriptedProvider::new()
            .spec(ModelSpec::new().context_window(2_000))
            .then_text("앞부분 요약")
            .then_text("done");
        let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
        let t = thread("t");
        let line = |i: usize| format!("{i}: {}", "가".repeat(100));
        let mut long: Vec<Message> = (1..=9).map(|i| said("minsu", &line(i))).collect();
        long.push(own);
        long.extend((11..=30).map(|i| said("minsu", &line(i))));
        h.a().engine.append(&t, long).await.unwrap();
        h.a()
            .engine
            .run(ask(&t, "a"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let summarized = model.requests()[0].messages()[0].text().to_owned();
        assert!(
            summarized.ends_with("user: Continue."),
            "the application's message is kept: {summarized}"
        );
        assert_eq!(model.remaining(), 0);
    }
}

#[tokio::test]
async fn the_cut_never_falls_inside_a_call_and_its_results() {
    let hold = support::Hold::new();
    let (work, _) = held("work", &hold);
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then_call("work", json!({}))
        .then_text("S")
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(work)
                .context_policy(policy(
                    Compaction::auto().keep_recent(1),
                    SummaryPolicy::cut(),
                ))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 4).await;
    let handle = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap();
    hold.entered().await;
    h.a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m6"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.release();
    handle.wait().await.unwrap();
    let compaction = h
        .base
        .latest_compaction(&t, &"a".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        compaction.through_seq, 4,
        "before the block of seq 5 and its result"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn keep_recent_messages_stay_as_they_are() {
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then_text("S")
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .context_policy(policy(
                    Compaction::auto().keep_recent(3),
                    SummaryPolicy::cut(),
                ))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 10).await;
    ran(&h, ask(&t, "a")).await;
    assert_eq!(
        texts(&model.requests()[1]),
        [
            "The conversation before this point, summarized:\nS",
            "[user:minsu] m8",
            "[user:minsu] m9",
            "[user:minsu] m10"
        ]
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn reply_labels_survive_for_the_question_reinserted_after_compaction() {
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then_text("Summary")
        .then_text("done");
    let policy = policy(Compaction::auto().keep_recent(2), SummaryPolicy::cut());
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").context_policy(policy).build().unwrap()),
    )
    .await;
    let t = thread("linked");
    thread_of(&h, &t, 6).await;
    h.a()
        .engine
        .append(
            &t,
            vec![
                said("lee", "old question").id("old"),
                said("sam", "latest question").id("kept"),
                Message::assistant("First")
                    .author("a")
                    .metadata("replyTo", "kept"),
                Message::assistant("Second")
                    .author("a")
                    .metadata("replyTo", "old"),
            ],
        )
        .await
        .unwrap();
    ran(&h, ask(&t, "a")).await;
    let requests = model.requests();
    let conversation = texts(&requests[1]);
    assert!(
        conversation
            .iter()
            .any(|s| s == "[user:sam] latest question")
    );
    assert!(
        conversation
            .iter()
            .any(|s| s == "(reply to [user:sam]) First"),
        "{conversation:?}"
    );
    assert!(conversation.iter().any(|s| s == "Second"));
    assert!(!conversation.iter().any(|s| s.contains("user:lee")));
}

#[tokio::test]
async fn compaction_is_per_agent() {
    let model = ScriptedProvider::new()
        .spec(small_window())
        .script("a", [Reply::text("Sa"), Reply::text("a")])
        .script("b", [Reply::text("Sb"), Reply::text("b")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent_own("a").build().unwrap())
            .agent(agent_own("b").build().unwrap()),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    ran(&h, ask(&t, "a")).await;
    ran(&h, ask(&t, "b")).await;
    let a = h
        .base
        .latest_compaction(&t, &"a".into())
        .await
        .unwrap()
        .unwrap();
    let b = h
        .base
        .latest_compaction(&t, &"b".into())
        .await
        .unwrap()
        .unwrap();
    // One row per agent; b also reads a's answer, so its cut is one message later.
    assert_eq!((a.summary.as_str(), b.summary.as_str()), ("Sa", "Sb"));
    assert_eq!(b.through_seq, a.through_seq + 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_compactions_model_call_row_is_written_before_its_request() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then(Reply::text("S").pause_after(0, pause.clone()))
        .then_text("done");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    assert_eq!(h.a().store.count("start_model_call"), 1);
    pause.release();
    handle.wait().await.unwrap();
    let rows = compaction_rows(&h, &handle.run_ref()).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].finished_at.is_some());
    assert!(!rows[0].usage_estimated);
    assert!(rows[0].usage.input_tokens > 0);
    assert_eq!(
        h.a().store.count("finish_model_call"),
        0,
        "finished with the summary"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn compaction_counts_reasoning_without_publishing_it() {
    for reported in [None, Some(Usage::new(17, 7).reasoning_tokens(4))] {
        let reply = Reply::text("S").reasoning("secret").in_pieces(1);
        let model = ScriptedProvider::new()
            .spec(small_window())
            .then(match reported {
                Some(usage) => reply.usage(usage),
                None => reply.without_usage(),
            })
            .then(Reply::text("done").usage(Usage::default()));
        let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
        let t = thread("t");
        thread_of(&h, &t, 30).await;
        let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
        let result = run.wait().await.unwrap();
        assert_eq!(result.outcome, Outcome::Succeeded);
        let rows = compaction_rows(&h, &run.run_ref()).await;
        let summary = &rows[0];
        assert_eq!(summary.usage_estimated, reported.is_none());
        if let Some(usage) = reported {
            assert_eq!(summary.usage, usage);
        } else {
            // The default tokenizer counts "secret" as two tokens and "S" as one.
            assert_eq!(summary.usage.reasoning_tokens, 2);
            assert_eq!(summary.usage.output_tokens, 3);
        }
        assert_eq!(result.usage, summary.usage);
        assert_eq!(
            texts(&model.requests()[1])[0],
            "The conversation before this point, summarized:\nS"
        );
        assert_empty(&payloads(&h.events(&t).await, "REASONING_DELTA"));
        model.assert_done();
    }
}

#[tokio::test]
async fn oversized_summary_reasoning_preserves_the_window_and_counts_the_prefix() {
    use stonetread_core::limits::MAX_PAYLOAD_BYTES;

    let model = ScriptedProvider::new()
        .spec(small_window())
        .then(
            Reply::text("unused")
                .reasoning("가".repeat(MAX_PAYLOAD_BYTES / 3 + 1))
                .in_pieces(1024 * 1024)
                .without_usage(),
        )
        .then(Reply::text("done").usage(Usage::default()));
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    let result = run.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(texts(&model.requests()[1]).len(), 30);
    let rows = compaction_rows(&h, &run.run_ref()).await;
    let summary = &rows[0];
    assert!(summary.usage_estimated);
    assert_eq!(
        summary.usage.reasoning_tokens,
        (MAX_PAYLOAD_BYTES / 3) as u64
    );
    assert_eq!(summary.usage.output_tokens, summary.usage.reasoning_tokens);
    assert_eq!(result.usage, summary.usage);
    assert_empty(&payloads(&h.events(&t).await, "REASONING_DELTA"));
    model.assert_done();
}

#[tokio::test]
async fn a_failed_compaction_leaves_the_thread_as_it_is() {
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then(Reply::text("부분 요약").fails_after(1, model_down()))
        .then_text("done");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    assert_eq!(handle.wait().await.unwrap().outcome, Outcome::Succeeded);
    assert!(
        h.base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(texts(&model.requests()[1]).len(), 30, "the full request");
    let rows = compaction_rows(&h, &handle.run_ref()).await;
    assert!(rows[0].finished_at.is_some() && rows[0].usage_estimated);
    assert_eq!(h.a().store.count("finish_model_call"), 1);
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_stop_during_compaction_finishes_both_model_calls);
async fn a_stop_during_compaction_finishes_both_model_calls(backend: Backend) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then(Reply::text("S").pause_after(0, pause.clone()));
    let parts = Parts::new(&model).agent(agent("a").build().unwrap());
    let Some(h) = Harness::agents_on(backend, 1, parts).await else {
        return;
    };
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    h.a().engine.cancel(&handle.run_ref()).await.unwrap();
    let result = handle.wait().await.unwrap();
    pause.release();
    assert_eq!(result.outcome, Outcome::Cancelled);

    let rows = h.base.model_calls(&handle.run_ref()).await.unwrap();
    let [step, summary] = rows.as_slice() else {
        panic!("expected a reserved step and a summary, got {rows:?}");
    };
    assert_eq!(step.purpose, ModelCallPurpose::Step);
    assert!(step.finished_at.is_some());
    assert_eq!(
        step.detail,
        Some(json!({"dispatched": false, "reason": "cancelled"}))
    );
    assert_eq!(step.usage, Usage::default());
    assert!(!step.usage_estimated);
    assert_eq!(summary.purpose, ModelCallPurpose::Compaction);
    assert!(summary.finished_at.is_some() && summary.usage_estimated);
    assert_eq!(result.usage, summary.usage);
    assert_eq!(model.requests().len(), 1, "no step request after the stop");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stop_before_summary_dispatch_charges_neither_call() {
    let model = ScriptedProvider::new().spec(small_window());
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    let reserved = Hold::new();
    h.a()
        .store
        .fault_next("start_model_call", Fault::HoldReply(reserved.clone()));
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    reserved.entered().await;
    h.a().engine.cancel(&handle.run_ref()).await.unwrap();
    reserved.release();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Cancelled);
    assert_eq!(result.usage, Usage::default());
    assert!(model.requests().is_empty());
    let calls = h.base.model_calls(&handle.run_ref()).await.unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert!(call.finished_at.is_some());
        assert_eq!(call.usage, Usage::default());
        assert!(!call.usage_estimated);
    }
}

crate::both!(a_refused_compaction_settles_both_calls_without_saving_the_summary);
async fn a_refused_compaction_settles_both_calls_without_saving_the_summary(backend: Backend) {
    for method in ["save_compaction", "finish_model_call", "flush_events"] {
        let usage = Usage::new(17, 3);
        let pause = Pause::new();
        let reply = Reply::text("summary").usage(usage);
        let reply = match method {
            "finish_model_call" => reply.fails_after(2, model_down()),
            "flush_events" => reply.pause_after(2, pause.clone()),
            _ => reply,
        };
        let model = ScriptedProvider::new().spec(small_window()).then(reply);
        let parts = Parts::new(&model).agent(agent("a").build().unwrap());
        let Some(h) = Harness::agents_on(backend, 1, parts).await else {
            return;
        };
        let t = thread("t");
        thread_of(&h, &t, 30).await;
        let refuse = || {
            h.a()
                .store
                .fault_next(method, Fault::Refuse(ErrorCode::InvalidArgument));
        };
        refuse();
        let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
        if method == "flush_events" {
            pause.entered().await;
            // Reject both the cycle and the individual batch while the summary is open.
            refuse();
            h.a().tick_flush().await;
        }
        let result = tokio::time::timeout(PATIENCE, handle.wait())
            .await
            .unwrap()
            .unwrap();
        pause.release();
        assert_eq!(failure(&result).code(), ErrorCode::Internal);
        let rows = h.base.model_calls(&handle.run_ref()).await.unwrap();
        let [step, summary] = rows.as_slice() else {
            panic!("expected a reserved step and a summary, got {rows:?}");
        };
        assert!(step.finished_at.is_some());
        assert_eq!(step.usage, Usage::default());
        assert!(summary.finished_at.is_some(), "{method}");
        assert_eq!(summary.usage, usage);
        assert!(!summary.usage_estimated);
        assert_eq!(summary.detail, None);
        assert_eq!(result.usage, usage);
        assert_eq!(model.requests().len(), 1);
        assert_eq!(
            h.a().store.count("save_compaction"),
            usize::from(method == "save_compaction")
        );
        assert!(
            h.base
                .latest_compaction(&t, &"a".into())
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn a_failed_window_read_closes_the_undispatched_step() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    h.a()
        .store
        .fault_next("latest_compaction", Fault::Refuse(ErrorCode::Internal));
    let handle = h.a().engine.run(ask(&thread("t"), "a")).await.unwrap();
    let result = handle.wait().await.unwrap();
    assert_eq!(failure(&result).code(), ErrorCode::Internal);
    let rows = h.base.model_calls(&handle.run_ref()).await.unwrap();
    assert_eq!(rows.len(), 1);
    let step = &rows[0];
    assert_eq!(step.purpose, ModelCallPurpose::Step);
    assert!(step.finished_at.is_some());
    assert_eq!(
        step.detail,
        Some(json!({"dispatched": false, "reason": "failed"}))
    );
    assert_eq!(step.usage, Usage::default());
    assert!(!step.usage_estimated);
    assert_eq!(result.usage, Usage::default());
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn compaction_off_never_compacts() {
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .context_policy(policy(Compaction::Off, SummaryPolicy::cut()))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    ran(&h, ask(&t, "a")).await;
    assert_eq!(model.requests().len(), 1);
    assert!(
        h.base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(model.remaining(), 0);
}

/// A scripted provider under another name.
struct Named(&'static str, ScriptedProvider);

impl ModelProvider for Named {
    fn name(&self) -> &str {
        self.0
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.1.stream(request)
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.1.model_spec(model)
    }
}

#[tokio::test]
async fn the_summary_model_writes_the_compaction() {
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then_text("done");
    let other = ScriptedProvider::new().then_text("다른 모델의 요약");
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .provider(Arc::new(Named("other", other.clone())))
            .agent(
                agent("a")
                    .context_policy(policy(
                        Compaction::auto().summary_model("other"),
                        SummaryPolicy::cut(),
                    ))
                    .build()
                    .unwrap(),
            ),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    ran(&h, ask(&t, "a")).await;
    assert_eq!(other.requests().len(), 1);
    assert_eq!(
        h.base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .unwrap()
            .summary,
        "다른 모델의 요약"
    );
    assert_eq!((model.remaining(), other.remaining()), (0, 0));
}

#[tokio::test]
async fn a_succeeded_run_leaves_its_summary_cut_to_the_policy() {
    let model = ScriptedProvider::new().then_text("123456789");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .context_policy(policy(
                    Compaction::auto(),
                    SummaryPolicy::cut().request_chars(5).response_chars(4),
                ))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "abcdefghij")))
        .await
        .unwrap();
    handle.wait().await.unwrap();
    let summary = h.run(&handle.run_ref()).await.summary.unwrap();
    assert_eq!(summary.request, "…fghij");
    assert_eq!(summary.response, "1234…");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn failed_interrupted_and_cancelled_runs_leave_no_summary() {
    let pause = Pause::new();
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .then(Reply::fails(model_down()))
        .then_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"}))
        .then(Reply::text("x").pause_after(0, pause.clone()));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let mut ended = Vec::new();
    for (i, name) in ["failed", "interrupted", "cancelled"].iter().enumerate() {
        let t = thread(name);
        let handle = h
            .a()
            .engine
            .run(ask(&t, "a").message(said("minsu", "hi")))
            .await
            .unwrap();
        if i == 2 {
            pause.entered().await;
            h.a().engine.cancel(&handle.run_ref()).await.unwrap();
        }
        handle.wait().await.unwrap();
        ended.push(h.run(&handle.run_ref()).await);
    }
    let statuses: Vec<RunStatus> = ended.iter().map(|run| run.status).collect();
    assert_eq!(
        statuses,
        [
            RunStatus::Failed,
            RunStatus::Interrupted,
            RunStatus::Cancelled
        ]
    );
    assert!(ended.iter().all(|run| run.summary.is_none()));
    pause.release();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn summary_off_leaves_none() {
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .context_policy(policy(Compaction::auto(), SummaryPolicy::Off))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "hi")))
        .await
        .unwrap();
    handle.wait().await.unwrap();
    assert!(h.run(&handle.run_ref()).await.summary.is_none());
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_run_that_carried_on_an_approval_summarizes_the_first_request_and_the_last_answer() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .then_call(
            "send_mail",
            json!({"to": "team@example.com", "subject": "회의 취소", "body": "b"}),
        )
        .then_text("보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let minsu = person("minsu");
    let first = ran(
        &h,
        ask(&t, "a")
            .message(Message::user("팀에 회의 취소 메일 보내 줘").author(minsu.clone()))
            .requested_by(minsu.clone()),
    )
    .await;
    let carrier = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(interrupts(&first)[0].id.clone())],
            &minsu,
        )
        .await
        .unwrap();
    carrier.wait().await.unwrap();
    let summary = h.run(&carrier.run_ref()).await.summary.unwrap();
    assert_eq!(summary.request, "팀에 회의 취소 메일 보내 줘");
    assert_eq!(summary.response, "보냈습니다");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_request_is_every_persons_message_the_run_read() {
    let hold = support::Hold::new();
    let (work, _) = held("work", &hold);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(work).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m1"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.entered().await;
    h.a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m2"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.release();
    handle.wait().await.unwrap();
    assert_eq!(
        h.run(&handle.run_ref()).await.summary.unwrap().request,
        "m1\nm2"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_filtered_or_truncated_compaction_preserves_the_window_and_reported_usage() {
    for reason in [
        stonetread_core::FinishReason::Length,
        stonetread_core::FinishReason::ContentFilter,
    ] {
        let usage = Usage::new(15, 3);
        let model = ScriptedProvider::new()
            .spec(small_window())
            .then(
                Reply::text("partial summary")
                    .finish_reason(reason)
                    .usage(usage),
            )
            .then_text("done");
        let h = Harness::agents(
            1,
            Parts::new(&model).agent(
                agent("a")
                    .context_policy(policy(
                        Compaction::auto().keep_recent(1),
                        SummaryPolicy::cut(),
                    ))
                    .build()
                    .unwrap(),
            ),
        )
        .await;
        let t = thread("t");
        thread_of(&h, &t, 8).await;
        let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
        handle.wait().await.unwrap();
        let rows = compaction_rows(&h, &handle.run_ref()).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].usage, usage);
        assert!(!rows[0].usage_estimated);
        assert!(
            h.base
                .latest_compaction(&t, &"a".into())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !texts(&model.requests()[1])
                .join(" ")
                .contains("partial summary")
        );
    }
}

#[tokio::test]
async fn neither_compactor_covers_input_that_arrived_during_a_tool_call() {
    use stonetread_core::CompactionOutput;
    use support::policies::{Compacts, FakeCompaction};
    for compaction in [
        Compaction::auto().keep_recent(0),
        Compaction::custom(
            "trim",
            FakeCompaction::new([
                Compacts::Not,
                Compacts::At(CompactionOutput::new(6, "through the tool result")),
            ]),
        ),
    ] {
        let hold = Hold::new();
        let (work, _) = held("work", &hold);
        let model = ScriptedProvider::new()
            .spec(small_window())
            .then_call("work", json!({}))
            .then_text("first complete")
            .then_text("next");
        let model = if matches!(compaction, Compaction::Auto { .. }) {
            model.then_text("done")
        } else {
            model
        };
        let h = Harness::agents(
            1,
            Parts::new(&model).agent(
                agent("a")
                    .tool(work)
                    .read_messages_while_running(false)
                    .context_policy(policy(compaction, SummaryPolicy::cut()))
                    .build()
                    .unwrap(),
            ),
        )
        .await;
        let t = thread("t");
        thread_of(&h, &t, 3).await;
        let first = h.a().engine.run(ask(&t, "a")).await.unwrap();
        hold.entered().await;
        h.a()
            .engine
            .append(&t, vec![said("someone", "arrived during work")])
            .await
            .unwrap();
        hold.release();
        first.wait().await.unwrap();
        assert!(
            h.base
                .latest_compaction(&t, &"a".into())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(model.requests().len(), 2);
        ran(&h, ask(&t, "a")).await;
        assert!(
            model.requests()[2..]
                .iter()
                .any(|r| texts(r).join(" ").contains("arrived during work"))
        );
    }
}

#[tokio::test]
async fn compaction_usage_can_exhaust_the_budget_before_dispatching_the_reserved_step() {
    let model = ScriptedProvider::new()
        .spec(small_window())
        .then(Reply::text("summary").usage(Usage::new(4, 2)));
    let h = Setup::new(1)
        .auto()
        .settings(|s| s.limits.operation_max_tokens = Some(4))
        .agents(
            Parts::new(&model).agent(
                agent("a")
                    .context_policy(policy(
                        Compaction::auto().keep_recent(0),
                        SummaryPolicy::cut(),
                    ))
                    .build()
                    .unwrap(),
            ),
        )
        .memory()
        .await;
    let t = thread("budget");
    thread_of(&h, &t, 5).await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    run.wait().await.unwrap();
    let record = h.run(&run.run_ref()).await;
    assert_eq!(record.error.unwrap().code(), ErrorCode::BudgetExceeded);
    let calls = h.base.model_calls(&run.run_ref()).await.unwrap();
    assert_eq!(calls.len(), 2);
    let step = calls
        .iter()
        .find(|c| c.purpose == ModelCallPurpose::Step)
        .unwrap();
    assert_eq!(
        step.detail,
        Some(json!({"dispatched": false, "reason": "operation_token_budget"}))
    );
    assert!(step.finished_at.is_some());
    assert_eq!(model.requests().len(), 1);
}

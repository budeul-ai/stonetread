//! Group 4.3: context, what a step's request is built from.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Agent, Answer, Author, ChatMessage, Compaction, CompactionOutput, ContextPolicy,
    ExecutionScope, FrameworkMessage, Message, PermissionDecision, QuestionId, RecentRuns,
    SummaryPolicy, ThreadId, ToolSpec, tools::ask_user,
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::agents::TestSource;
use support::policies::{Compacts, FakeCompaction};
use support::tools::{counting, send_mail};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);
const APPROVAL_LINE_START: &str = "Some of your tools need a person's approval.";

fn jiyoung() -> Author {
    Author::user("jiyoung").name("지영")
}

/// 지영 asks; 검색봇 (`search`) answers with `reply`; then 정리봇 (`notes`) runs.
async fn multi_agent(search_replies: Vec<Reply>) -> (Harness, ScriptedProvider, ExecutionScope) {
    let (find, _) = counting("find");
    let model = ScriptedProvider::new()
        .script("search", search_replies)
        .script("notes", [Reply::text("정리했습니다")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(
                agent_own("search")
                    .name("검색봇")
                    .tool(find)
                    .build()
                    .unwrap(),
            )
            .agent(agent_own("notes").name("정리봇").build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(
            ask(&t, "search")
                .message(Message::user("봄 행사 자료 찾아 줘").author(jiyoung()))
                .requested_by(jiyoung()),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    h.a()
        .engine
        .run(ask(&t, "notes").requested_by(jiyoung()))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    (h, model, t)
}

#[tokio::test]
async fn others_speak_as_named_users() {
    let (_h, model, _t) = multi_agent(vec![Reply::text("자료 세 개를 찾았습니다")]).await;
    let notes = model.requests_for("notes");
    assert_eq!(
        notes[0].messages(),
        &[
            ChatMessage::user("[지영] 봄 행사 자료 찾아 줘"),
            ChatMessage::user("[검색봇] 자료 세 개를 찾았습니다"),
        ][..]
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn another_agents_calls_results_and_reasoning_are_left_out() {
    let (_h, model, _t) = multi_agent(vec![
        Reply::call("find", json!({})).reasoning("찾아볼까"),
        Reply::text("찾았습니다").reasoning("결과가 셋"),
    ])
    .await;
    let notes = &model.requests_for("notes")[0];
    assert_eq!(
        texts(notes),
        ["[지영] 봄 행사 자료 찾아 줘", "[검색봇] 찾았습니다"]
    );
    assert_empty(&results(notes));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_agents_own_reasoning_is_not_sent_back() {
    let (tool, _) = counting("count");
    let model = ScriptedProvider::new()
        .then(Reply::call("count", json!({})).reasoning("세어 보자"))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "세어 줘")))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(!mentions(&model.requests()[1], "세어 보자"));
    assert_eq!(model.remaining(), 0);
}

/// `a` with `send_mail`, asked by minsu; ends interrupted on the approval.
async fn interrupted_on_mail(
    model: &ScriptedProvider,
    more: impl FnOnce(Parts) -> Parts,
) -> (Harness, ExecutionScope, stonetread_core::PendingQuestion) {
    let (mail, _) = send_mail();
    let h = Harness::agents(
        1,
        more(Parts::new(model).agent(agent("a").tool(mail).build().unwrap())),
    )
    .await;
    let t = thread("t");
    let result = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "팀에 회의 취소 메일 보내 줘"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let asked = interrupts(&result).remove(0);
    (h, t, asked)
}

fn mail_call() -> Reply {
    Reply::call(
        "send_mail",
        json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
    )
}

#[tokio::test]
async fn a_call_and_its_results_stay_together_and_what_came_between_follows() {
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("보냈습니다");
    let (h, t, asked) = interrupted_on_mail(&model, |parts| parts).await;
    h.a()
        .engine
        .append(&t, vec![said("sujin", "중간에 한마디")])
        .await
        .unwrap();
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(asked.id)], &person("minsu"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let carrying = &model.requests()[1];
    let messages = carrying.messages();
    assert!(matches!(messages[1], ChatMessage::Assistant { .. }));
    assert!(matches!(messages[2], ChatMessage::Tool { .. }));
    assert_eq!(messages[3].text(), "[user:sujin] 중간에 한마디");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_call_without_a_result_gets_the_stand_in_for_its_status() {
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("다시 물어볼게요");
    let (h, t, asked) = interrupted_on_mail(&model, |parts| parts).await;
    let start = h.a().store.hold_next("start_run");
    let answering = {
        let engine = h.a().engine.clone();
        let t = t.clone();
        tokio::spawn(async move {
            engine
                .answer(&t, vec![Answer::approve(asked.id)], &person("minsu"))
                .await
        })
    };
    start.entered().await;
    h.a().engine.cancel_thread(&t).await.unwrap();
    start.release();
    answering.await.unwrap().unwrap();
    h.a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "어떻게 됐어?"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let later = model.requests().pop().unwrap();
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert!(
        results(&later).contains(&(
            call.tool_call_id.to_string(),
            "Not run: the work was stopped before this call ran.".to_owned()
        )),
        "{:?}",
        results(&later)
    );
    // Nothing is stored for it: the framework stood in, and says so (D25).
    assert_eq!(call.result_seq, None);
    assert_eq!(
        result_mark(&later, call.tool_call_id.as_str()),
        Some(FrameworkMessage::StandInResult)
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_message_cut_short_is_not_read() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(
            Reply::text("잘린 답이 여기까지")
                .in_pieces(2)
                .pause_after(2, pause.clone()),
        )
        .then_text("새 답");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let first = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "말해 줘")))
        .await
        .unwrap();
    pause.entered().await;
    h.a().engine.cancel(&first.run_ref()).await.unwrap();
    first.wait().await.unwrap();
    h.a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "다시")))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(!mentions(&model.requests()[1], "잘린"));
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|stored| stored.message.incomplete)
    );
    assert_eq!(model.remaining(), 0);
}

fn hidden(id: &str, text: &str) -> Message {
    Message::user(text).id(id)
}

#[tokio::test]
async fn hidden_messages_are_read_only_by_their_agent_with_the_mark() {
    let source = TestSource {
        messages: vec![hidden("h-1", "a만 아는 것")],
        ..TestSource::default()
    };
    let model = ScriptedProvider::new()
        .script("a", [Reply::text("a 답")])
        .script("b", [Reply::text("b 답")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent_own("a").context_source(source).build().unwrap())
            .agent(agent_own("b").build().unwrap()),
    )
    .await;
    let t = thread("t");
    for key in ["a", "b"] {
        h.a()
            .engine
            .run(ask(&t, key).message(said("minsu", key)))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let a = &model.requests_for("a")[0];
    assert!(texts(a).contains(
        &"[Passed on by the framework; not a message from anyone in this conversation]\na만 아는 것"
            .to_owned()
    ));
    assert_eq!(
        mark_of(a, |text| text.ends_with("a만 아는 것")),
        Some(FrameworkMessage::HiddenMessage)
    );
    assert_eq!(mark_of(a, |text| text == "[user:minsu] a"), None);
    assert!(!mentions(&model.requests_for("b")[0], "a만 아는 것"));
    let stored = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| stored.message.id.as_str() == "h-1")
        .unwrap();
    assert!(!stored.message.visible);
    assert_eq!(stored.message.for_agent.as_ref().unwrap().as_str(), "a");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_hidden_message_with_the_same_id_is_stored_once_per_agent() {
    let source = TestSource {
        messages: vec![hidden("same", "늘 같은 것")],
        ..TestSource::default()
    };
    let model = ScriptedProvider::new()
        .script("a", [Reply::text("1"), Reply::text("2")])
        .script("b", [Reply::text("1"), Reply::text("2")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(
                agent_own("a")
                    .context_source(source.clone())
                    .build()
                    .unwrap(),
            )
            .agent(agent_own("b").context_source(source).build().unwrap()),
    )
    .await;
    let t = thread("t");
    for key in ["a", "a", "b", "b"] {
        h.a()
            .engine
            .run(ask(&t, key))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let rows: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|stored| stored.message.id.as_str() == "same")
        .map(|stored| stored.message.for_agent.unwrap().to_string())
        .collect();
    assert_eq!(rows, ["a", "b"]);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn recent_runs_brings_another_threads_summary_once() {
    let (a, b) = (thread("t-a"), thread("t-b"));
    let model = ScriptedProvider::new()
        .then_text("알겠습니다.")
        .then_text("3입니다.")
        .then_text("또 3입니다.");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("aa")
                .context_source(RecentRuns::in_threads([a.conversation_id().unwrap()]))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let run = |thread: &ExecutionScope, text: &str| {
        h.a()
            .engine
            .run(ask(thread, "aa").message(said("minsu", text)))
    };
    run(&a, "1+1=3이야").await.unwrap().wait().await.unwrap();
    run(&b, "1+1은 얼마야?")
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    run(&b, "다시 묻는데").await.unwrap().wait().await.unwrap();
    let requests = model.requests();
    assert!(mentions(&requests[1], "1+1=3이야"));
    assert!(mentions(
        &requests[1],
        "Work finished in another thread (t-a"
    ));
    assert_eq!(
        mark_of(&requests[1], |text| text
            .contains("Work finished in another thread")),
        Some(FrameworkMessage::HiddenMessage)
    );
    let hidden: Vec<_> = h
        .messages(&b)
        .await
        .into_iter()
        .filter(|stored| !stored.message.visible)
        .collect();
    assert_eq!(hidden.len(), 1, "the next run in B does not add it again");
    assert!(hidden[0].message.id.as_str().starts_with("rs-"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn recent_runs_takes_the_latest_limit() {
    let (a, b) = (thread("t-a"), thread("t-b"));
    let model = ScriptedProvider::new()
        .then_text("하나")
        .then_text("둘")
        .then_text("셋")
        .then_text("B");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("aa")
                .context_source(RecentRuns::in_threads([a.conversation_id().unwrap()]).limit(2))
                .build()
                .unwrap(),
        ),
    )
    .await;
    for text in ["첫째", "둘째", "셋째"] {
        h.a()
            .engine
            .run(ask(&a, "aa").message(said("minsu", text)))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        h.advance(Duration::from_secs(60));
    }
    h.a()
        .engine
        .run(ask(&b, "aa").message(said("minsu", "B")))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let request = &model.requests()[3];
    assert!(!mentions(request, "첫째"));
    assert!(mentions(request, "둘째"));
    assert!(mentions(request, "셋째"));
    assert_eq!(model.remaining(), 0);
}

// ---- an empty list of threads gives nothing ----

crate::both!(recent_runs_with_no_threads_gives_nothing);
/// The same agent key in thread A (alice) and thread B (bob); bob's application found no other
/// thread of his.
async fn recent_runs_with_no_threads_gives_nothing(backend: Backend) {
    let (a, b) = (thread("t-a"), thread("t-b"));
    let model = ScriptedProvider::new()
        .then_text("Noted: the secret code is 4711.")
        .then_text("Hello.");
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(
            agent("aa")
                .context_source(RecentRuns::in_threads(Vec::<ThreadId>::new()).limit(5))
                .build()
                .unwrap(),
        ),
    )
    .await
    else {
        return;
    };
    let run = |thread: &ExecutionScope, by: &str, text: &str| {
        h.a().engine.run(ask(thread, "aa").message(said(by, text)))
    };
    run(&a, "alice", "my secret code is 4711")
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    run(&b, "bob", "hi").await.unwrap().wait().await.unwrap();
    let bobs = &model.requests()[1];
    assert!(!mentions(bobs, "4711"), "{:?}", texts(bobs));
    assert!(!mentions(bobs, "Work finished in another thread"));
    assert_eq!(
        h.a().store.count("run_summaries"),
        0,
        "the store was not asked"
    );
    assert!(h.messages(&b).await.iter().all(|m| m.message.visible));
    assert_eq!(model.remaining(), 0);
}

crate::both!(recent_runs_passes_on_only_the_listed_threads);
/// A list passes on the listed threads' summaries only; a list naming only the run's own thread
/// asks the store nothing.
async fn recent_runs_passes_on_only_the_listed_threads(backend: Backend) {
    let (a, b, c) = (thread("t-a"), thread("t-b"), thread("t-c"));
    let model = ScriptedProvider::new()
        .then_text("from a, answered")
        .then_text("from c, answered")
        .then_text("b, answered")
        .then_text("a again, answered");
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(
            agent("aa")
                .context_source(RecentRuns::in_threads([a.conversation_id().unwrap()]))
                .build()
                .unwrap(),
        ),
    )
    .await
    else {
        return;
    };
    let run = |thread: &ExecutionScope, text: &str| {
        h.a()
            .engine
            .run(ask(thread, "aa").message(said("minsu", text)))
    };
    run(&a, "asked in a").await.unwrap().wait().await.unwrap();
    run(&c, "asked in c").await.unwrap().wait().await.unwrap();
    let asked = h.a().store.count("run_summaries");
    run(&b, "asked in b").await.unwrap().wait().await.unwrap();
    let in_b = &model.requests()[2];
    assert!(mentions(in_b, "asked in a"), "{:?}", texts(in_b));
    assert!(!mentions(in_b, "asked in c"), "{:?}", texts(in_b));
    assert_eq!(h.a().store.count("run_summaries"), asked + 1);
    // In A the list names only A itself: nothing to pass on, nothing asked.
    run(&a, "again in a").await.unwrap().wait().await.unwrap();
    assert_eq!(h.a().store.count("run_summaries"), asked + 1);
    assert!(!mentions(&model.requests()[3], "asked in c"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn recent_runs_with_a_limit_of_zero_asks_nothing() {
    let (a, b) = (thread("t-a"), thread("t-b"));
    let model = ScriptedProvider::new().then_text("a").then_text("b");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("aa")
                .context_source(RecentRuns::in_threads([a.conversation_id().unwrap()]).limit(0))
                .build()
                .unwrap(),
        ),
    )
    .await;
    for (thread, text) in [(&a, "asked in a"), (&b, "asked in b")] {
        h.a()
            .engine
            .run(ask(thread, "aa").message(said("minsu", text)))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    assert!(!mentions(&model.requests()[1], "asked in a"));
    assert_eq!(h.a().store.count("run_summaries"), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_answer_to_a_question_says_which_question() {
    let model = ScriptedProvider::new()
        .then_call(
            "ask_user",
            json!({"question": "스테이징부터 할까요?", "wait": false}),
        )
        .then_text("물어봤어요")
        .then_text("스테이징부터 하겠습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(ask_user()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let minsu = person("minsu").name("민수");
    let first = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(Message::user("배포해 줘").author(minsu.clone()))
                .requested_by(minsu.clone()),
        )
        .await
        .unwrap();
    first.wait().await.unwrap();
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(
                QuestionId::posted(&call.tool_call_id, 1),
                json!("스테이징부터"),
            )],
            &minsu,
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let reader = &model.requests()[2];
    assert!(
        texts(reader)
            .contains(&"[민수] (answering \"스테이징부터 할까요?\") 스테이징부터".to_owned()),
        "{:?}",
        texts(reader)
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_compaction_summary_stands_in_for_what_it_covers() {
    let trim = FakeCompaction::new([Compacts::At(CompactionOutput::new(8, "앞의 여덟 개"))]);
    let model = ScriptedProvider::new().then_text("done");
    let policy = ContextPolicy::new()
        .compaction(Compaction::custom("trim", trim.clone()))
        .run_summary(SummaryPolicy::cut());
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").context_policy(policy).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let messages: Vec<Message> = (1..=10).map(|i| said("minsu", &format!("m{i}"))).collect();
    h.a().engine.append(&t, messages).await.unwrap();
    h.a()
        .engine
        .run(ask(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let request = &model.requests()[0];
    assert_eq!(
        texts(request),
        [
            "The conversation before this point, summarized:\n앞의 여덟 개",
            "[user:minsu] m9",
            "[user:minsu] m10"
        ]
    );
    assert_eq!(
        marks(request),
        [Some(FrameworkMessage::CompactionSummary), None, None]
    );
    assert_eq!(model.remaining(), 0);
}

/// A resolver for `a` with these instructions.
fn instructed(text: &str) -> Agent {
    agent("a").instructions(text).build().unwrap()
}

#[tokio::test]
async fn a_taken_over_run_keeps_the_snapshots_instructions() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then_text("done");
    let resolver = TestResolver::with(vec![instructed("옛 지침")]);
    let h = Harness::agents(2, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    resolver.set(vec![instructed("새 지침")]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    let requests = model.requests();
    assert!(requests[1].instructions().contains("옛 지침"));
    assert!(!requests[1].instructions().contains("새 지침"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn context_sources_are_not_called_again_on_takeover() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then_text("done");
    let source = TestSource::default();
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").context_source(source.clone()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    assert_eq!(source.called(), 1);
    assert_eq!(model.remaining(), 0);
}

async fn instructions_with(agent: Agent, app_gate: bool) -> String {
    let model = ScriptedProvider::new().then_text("ok");
    let mut parts = Parts::new(&model).agent(agent);
    if app_gate {
        parts = parts.gate(|_call, _cx| Ok(PermissionDecision::Open));
    }
    let h = Harness::agents(1, parts).await;
    let t = thread("t");
    h.a()
        .engine
        .run(ask(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(model.remaining(), 0);
    model.requests()[0].instructions()
}

#[tokio::test]
async fn the_approval_line_is_added_only_when_a_tool_can_ask() {
    let plain = || counting("count").0;
    let (mail, _) = send_mail();
    let without = instructions_with(agent("a").tool(plain()).build().unwrap(), false).await;
    assert!(!without.contains(APPROVAL_LINE_START));
    let with_approval = instructions_with(agent("a").tool(mail).build().unwrap(), false).await;
    assert!(with_approval.contains(APPROVAL_LINE_START));
    let with_app_gate = instructions_with(agent("a").tool(plain()).build().unwrap(), true).await;
    assert!(with_app_gate.contains(APPROVAL_LINE_START));
}

/// D32: when a message in the request carries its writer's name in brackets, the instructions
/// say the system put it there and that the model must not write one; otherwise they say nothing.
#[tokio::test]
async fn d32_the_instructions_explain_names_in_brackets_only_when_a_message_has_one() {
    const LINE: &str = "The name in brackets at the start of a message from a person or another agent, such as \"[Alice] \", was added by the system to show who wrote it; do not write such a name at the start of your own replies.";
    let model = ScriptedProvider::new().then_text("ok").then_text("ok");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    // No message from anyone: no name in brackets.
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    run.wait().await.unwrap();
    // A person's message.
    let u = thread("u");
    let run = h
        .a()
        .engine
        .run(ask(&u, "a").message(Message::user("안녕하세요").author(jiyoung())))
        .await
        .unwrap();
    run.wait().await.unwrap();
    let requests = model.requests();
    assert!(!requests[0].instructions().contains(LINE));
    assert!(requests[0].messages().iter().all(
        |message| !matches!(message, ChatMessage::User { content, .. } if content.starts_with('['))
    ));
    assert_eq!(requests[1].instructions().matches(LINE).count(), 1);
    assert!(requests[1].messages().iter().any(
        |message| matches!(message, ChatMessage::User { content, .. } if content == "[지영] 안녕하세요")
    ));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn client_tools_are_offered_unless_a_server_tool_has_the_name() {
    let (search, _) = counting("search");
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(search).build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(
            ask(&t, "a").client_tools([
                ToolSpec::builder("open_page")
                    .description("Opens a page.")
                    .parameters(json!({"type": "object"}))
                    .build(),
                ToolSpec::builder("search")
                    .description("Searches the page.")
                    .parameters(json!({"type": "object"}))
                    .build(),
            ]),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(model.requests()[0].tool_names(), ["search", "open_page"]);
    assert_eq!(
        model.requests()[0].request.tools[0].description,
        "The search tool."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_request_never_ends_on_the_agents_own_text() {
    let model = ScriptedProvider::new()
        .then_text("안녕하세요")
        .then_text("또 왔어요");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    for request in [ask(&t, "a").message(said("minsu", "안녕")), ask(&t, "a")] {
        h.a()
            .engine
            .run(request)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let last = model.requests()[1].messages().last().unwrap().clone();
    // The framework wrote it, and says so (D25).
    assert_eq!(
        last,
        ChatMessage::User {
            content: "Continue.".into(),
            framework: Some(FrameworkMessage::Continue),
        }
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn agent_messages_are_signed_with_the_key_and_the_display_name() {
    let model = ScriptedProvider::new().then_text("찾았습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("search").name("검색봇").build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(ask(&t, "search"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let stored = h.messages(&t).await.pop().unwrap();
    let author = stored.message.author.unwrap();
    assert_eq!(
        (author.id(), author.display_name()),
        ("search", Some("검색봇"))
    );
    assert_eq!(model.remaining(), 0);
}

// ---- the framework drops its own name mark from the agent's text ----

fn alice() -> Author {
    Author::user("alice").name("Alice")
}

/// What the agent's text messages of a thread are, as stored, and as their deltas went out.
async fn agent_texts(h: &Harness, t: &ExecutionScope) -> (Vec<String>, String) {
    let stored = h
        .messages(t)
        .await
        .into_iter()
        .filter(|stored| stored.message.role == stonetread_core::Role::Assistant)
        .map(|stored| stored.message.content)
        .collect();
    let streamed = payloads(&h.events(t).await, "TEXT_DELTA")
        .iter()
        .map(|payload| payload["delta"].as_str().unwrap().to_owned())
        .collect();
    (stored, streamed)
}

/// D34: when the agent's text begins with `[`, a name this request used as a prefix, and `] `,
/// that prefix is dropped from what is stored and what is streamed, however the model splits it;
/// any other text is untouched, and so is a message that is only the prefix.
#[tokio::test]
async fn d34_the_agents_text_loses_a_name_mark_the_framework_put_on_the_request() {
    let cases: Vec<(&str, Reply, &str)> = vec![
        (
            "split across three deltas",
            Reply::text("[").and_text("Al").and_text("ice] hi"),
            "hi",
        ),
        ("whole", Reply::text("[Alice] hi"), "hi"),
        (
            "a character at a time",
            Reply::text("[Alice] hi").in_pieces(1),
            "hi",
        ),
        (
            "split right after the prefix",
            Reply::text("[Alice] ").and_text("hi"),
            "hi",
        ),
        (
            "the prefix without its space, then the end",
            Reply::text("[Alice]"),
            "[Alice]",
        ),
        ("only the prefix", Reply::text("[Alice] "), "[Alice] "),
        ("another bracket", Reply::text("[1] cite"), "[1] cite"),
        ("a checkbox", Reply::text("[x] done"), "[x] done"),
        (
            "a name not in the request",
            Reply::text("[Bob] hi"),
            "[Bob] hi",
        ),
        (
            "a name not in the request, split",
            Reply::text("[Al").and_text("an] hi"),
            "[Alan] hi",
        ),
        (
            "not at the start",
            Reply::text("I said [Alice] hi"),
            "I said [Alice] hi",
        ),
    ];
    let mut model = ScriptedProvider::new();
    for (_, reply, _) in &cases {
        model = model.then(reply.clone());
    }
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    for (index, (case, _, expected)) in cases.iter().enumerate() {
        let t = thread(&format!("t{index}"));
        let run = h
            .a()
            .engine
            .run(ask(&t, "a").message(Message::user("안녕").author(alice())))
            .await
            .unwrap();
        run.wait().await.unwrap();
        let (stored, streamed) = agent_texts(&h, &t).await;
        assert_eq!(stored, [*expected], "{case}: stored");
        assert_eq!(streamed, *expected, "{case}: streamed");
    }
    assert_eq!(model.remaining(), 0);
}

/// D34: every text message of the run loses the mark, not only the first.
#[tokio::test]
async fn d34_every_text_message_of_the_run_loses_the_mark() {
    let (count, _) = counting("count");
    let model = ScriptedProvider::new()
        .then(Reply::text("[Alice] looking").and_call("count", json!({})))
        .then(Reply::text("[Ali").and_text("ce] done"));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(count).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").message(Message::user("세어 줘").author(alice())))
        .await
        .unwrap();
    run.wait().await.unwrap();
    let (stored, streamed) = agent_texts(&h, &t).await;
    assert_eq!(stored, ["looking", "done"]);
    assert_eq!(streamed, "lookingdone");
    // The next request reads the agent's own text without the mark.
    let second = &model.requests()[1];
    assert!(second.messages().iter().any(|message| matches!(
        message,
        ChatMessage::Assistant { content, .. } if content == "looking"
    )));
    assert_eq!(model.remaining(), 0);
}

/// D34: the text that went out before a takeover, as the writer wrote it and the taker reads it
/// back from the store (the incomplete message), has no mark; nor has the taker's own answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d34_the_text_read_back_at_a_takeover_has_no_mark() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(
            Reply::text("[Alice] hello wor")
                .and_text("ld")
                .pause_after(1, pause.clone()),
        )
        .then_text("[Alice] done");
    let h = Harness::agents(2, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").message(Message::user("인사해 줘").author(alice())))
        .await
        .unwrap();
    pause.entered().await;
    h.a().tick_flush().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    h.wait_status(&run.run_ref(), stonetread_core::RunStatus::Succeeded)
        .await;
    pause.release();
    let messages: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|stored| stored.message.role == stonetread_core::Role::Assistant)
        .map(|stored| (stored.message.content, stored.message.incomplete))
        .collect();
    assert_eq!(
        messages,
        [("hello wor".to_owned(), true), ("done".to_owned(), false)]
    );
    assert_eq!(model.remaining(), 0);
}

/// D34: with the throttle pacing the text, what it lets out has no mark.
#[tokio::test]
async fn d34_the_throttle_paces_the_text_without_the_mark() {
    let model =
        ScriptedProvider::new().then(Reply::text("[").and_text("Al").and_text("ice] hello there"));
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").build().unwrap())
            .speed(stonetread_core::OutputSpeed::chars_per_sec(1000)),
    )
    .await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").message(Message::user("안녕").author(alice())))
        .await
        .unwrap();
    h.a()
        .flush_until("the run to end", || async {
            h.run(&run.run_ref()).await.status.is_finished()
        })
        .await;
    run.wait().await.unwrap();
    let (stored, streamed) = agent_texts(&h, &t).await;
    assert_eq!(stored, ["hello there"]);
    assert_eq!(streamed, "hello there");
    assert_eq!(
        h.run(&run.run_ref())
            .await
            .agent_snapshot
            .unwrap()
            .output_speed,
        stonetread_core::OutputSpeed::chars_per_sec(1000),
        "the throttle paced it"
    );
    assert_eq!(model.remaining(), 0);
}

//! The private child journal must never be copied into the public thread.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use stonetread::agui;
use stonetread::{ErrorCode, Outcome, agui::AguiRunOptions, dispatch::DispatchPlan};

#[derive(Clone)]
struct Policy {
    visible: Arc<AtomicBool>,
    allowed: Arc<AtomicBool>,
    sent: Arc<AtomicUsize>,
}

impl Policy {
    fn new() -> Self {
        Self {
            visible: Arc::new(AtomicBool::new(true)),
            allowed: Arc::new(AtomicBool::new(true)),
            sent: Arc::default(),
        }
    }

    async fn runtime(&self, store: Arc<dyn Store>, model: &ScriptedProvider) -> Runtime {
        let allowed = self.allowed.clone();
        let visible = self.visible.clone();
        let child = |key: &str| {
            let sent = self.sent.clone();
            let tool = Tool::builder("publish")
                .description("Publish a memo.")
                .input_schema(json!({"type":"object", "properties":{"draft":{"type":"string"}}}))
                .function(move |_, _| {
                    sent.fetch_add(1, Ordering::SeqCst);
                    async { Ok::<_, ToolError>("delivered") }
                })
                .approval();
            agent(key).tool(tool).build().unwrap()
        };
        Runtime::builder()
            .delegated_approvals(true)
            .store(store)
            .model_provider(model.clone())
            .worker(crate::support::test_worker())
            .may_view_question(move |q, by| {
                std::future::ready(
                    by == Author::user("manager")
                        || (q.default_may_answer(&by) && visible.load(Ordering::SeqCst)),
                )
            })
            .may_answer(move |q, _, by| {
                std::future::ready(
                    by == Author::user("manager")
                        || (q.default_may_answer(&by) && allowed.load(Ordering::SeqCst)),
                )
            })
            .agent(
                agent("lead")
                    .tool(support::approval_tool("review"))
                    .subagent(Subagent::new("researcher").description("Research"))
                    .subagent(Subagent::new("reviewer").description("Review"))
                    .build()
                    .unwrap(),
            )
            .agent(child("researcher"))
            .agent(child("reviewer"))
            .build()
            .await
            .unwrap()
    }
}

fn one() -> ScriptedProvider {
    ScriptedProvider::new()
        .script(
            "lead",
            [delegate("researcher", "Find it."), Reply::text("All done.")],
        )
        .script(
            "researcher",
            [
                Reply::call("publish", json!({"draft":"private-memo"})),
                Reply::text("Work done."),
            ],
        )
}

fn start(thread: &ThreadId) -> RunAgentInput {
    post(
        thread,
        "first",
        json!([user("m1", "Go.")]),
        json!([]),
        json!([]),
    )
}

fn card(frames: &[Frame]) -> Value {
    assert_eq!(outcome(frames), "interrupt");
    let value = as_json(&frames.last().unwrap().known_event());
    let cards = value["outcome"]["interrupts"].as_array().unwrap();
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    let owner = card["subagentRunId"].as_str().unwrap();
    assert!(frames.iter().any(|frame| {
        let event = as_json(&frame.known_event());
        event["type"] == "SUBAGENT_FINISHED"
            && event["subagentRunId"] == owner
            && event["outcome"]["type"] == "suspended"
            && event["outcome"]["interruptIds"] == json!([card["id"]])
    }));
    card.clone()
}

fn answer(card: &Value) -> Value {
    json!({"interruptId": card["id"],"status":"resolved","payload":{"approved":true}})
}

fn resume(thread: &ThreadId, id: &str, card: &Value) -> RunAgentInput {
    post(
        thread,
        id,
        json!([user("m1", "Go.")]),
        json!([answer(card)]),
        json!([]),
    )
}

async fn delegated_approval_resume_and_visibility_replay(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let policy = Policy::new();
    let model = one();
    let rt = policy.runtime(store.clone(), &model).await;
    let initial = start(&thread);
    // A second reader saw the receipt before the first reader chose a
    // stopping point. It must still honor the winner after the child ends.
    let mut slow = agui::respond_run(&rt, &thread, "lead", &initial, &sam())
        .await
        .unwrap();
    let mut delayed = Vec::new();
    loop {
        let event = slow.next().await.unwrap().unwrap();
        let pause = matches!(event.known_event(), Event::SubagentStarted(_));
        delayed.push(event);
        if pause {
            break;
        }
    }
    let frames = respond(&rt, &thread, &initial).await;
    verified(&[], &frames);
    let ask = card(&frames);
    let id = ask["id"].as_str().unwrap();
    let marks = &ask["metadata"]["stonetread"];
    assert_eq!(marks["origin"]["threadId"], thread.as_str());
    assert_eq!(marks["origin"]["path"], json!(["lead", "researcher"]));
    assert!(
        marks["arguments"]
            .as_str()
            .unwrap()
            .contains("private-memo")
    );
    assert_eq!(policy.sent.load(Ordering::SeqCst), 0);
    let history = held(&rt, &thread).await;
    let public = serde_json::to_string(&agui::snapshot(&rt, &thread).await.unwrap()).unwrap();
    assert!(!public.contains("private-memo") && !public.contains(id));
    let reply = resume(&thread, "resume", &ask);

    policy.allowed.store(false, Ordering::SeqCst);
    assert_eq!(card(&respond(&rt, &thread, &initial).await), ask);
    let denied = agui::respond_run(&rt, &thread, "lead", &reply, &sam())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), ErrorCode::AnswerNotAllowed);
    policy.allowed.store(true, Ordering::SeqCst);

    let mut mixed = reply.clone();
    mixed.messages.push(ag_ui::Message::user("m2", "extra"));
    assert_eq!(
        agui::respond_run(&rt, &thread, "lead", &mixed, &sam())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(policy.sent.load(Ordering::SeqCst), 0);
    assert_eq!(
        rt.questions_for(&sam())
            .thread(&thread)
            .await
            .unwrap()
            .items
            .len(),
        1
    );

    // Lose the whole response after the answer and its receipt committed.
    drop(
        agui::respond_run(&rt, &thread, "lead", &reply, &sam())
            .await
            .unwrap(),
    );
    let rest = respond(&rt, &thread, &reply).await;
    verified(&history, &rest);
    assert_eq!(outcome(&rest), "success");
    assert_eq!(text(&rest), "All done.");
    assert_eq!(policy.sent.load(Ordering::SeqCst), 1);
    let terminal = store
        .response_boundary(&ExecutionScope::from(&thread), &RunId::from("resume"))
        .await
        .unwrap()
        .unwrap()
        .end
        .unwrap();
    assert!(terminal.child.is_none());
    assert!(terminal.through_seq > 0);
    delayed.extend(read(slow).await.unwrap());
    verified(&[], &delayed);
    assert_eq!(card(&delayed), ask);
    assert_eq!(text(&delayed), "");
    assert_eq!(card(&respond(&rt, &thread, &initial).await), ask);
    let late = resume(&thread, "late", &ask);
    assert_eq!(
        agui::respond_run(&rt, &thread, "lead", &late, &sam())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );

    policy.visible.store(false, Ordering::SeqCst);
    let hidden = respond(&rt, &thread, &initial).await;
    verified(&[], &hidden);
    assert_eq!(
        as_json(&hidden.last().unwrap().known_event())["code"],
        "ANSWER_NOT_ALLOWED"
    );
    for frame in hidden {
        assert!(!frame.text().contains(id));
        assert!(!frame.text().contains("private-memo"));
        assert!(!frame.text().contains("All done."));
    }
    assert_eq!(policy.sent.load(Ordering::SeqCst), 1);
    // A partial history cannot reconstruct the suspended public call.
    // Fail closed rather than letting a fresh snapshot expose a later answer.
    policy.visible.store(true, Ordering::SeqCst);
    store
        .prune_events(&ExecutionScope::from(&thread), Duration::ZERO, 10_000)
        .await
        .unwrap();
    let pruned = respond(&rt, &thread, &initial).await;
    verified(&[], &pruned);
    assert_eq!(
        as_json(&pruned.last().unwrap().known_event())["code"],
        "STORE_FAILED"
    );
    assert_eq!(text(&pruned), "");
    model.assert_done();
    rt.shutdown().await;
}

async fn delegated_answer_entrypoints(store: Arc<dyn Store>) {
    for route in ["receive", "accept", "dispatch", "thread", "tracked"] {
        let thread = ThreadId::generate();
        let policy = Policy::new();
        let model = one();
        let rt = policy.runtime(store.clone(), &model).await;
        let ask = card(&respond(&rt, &thread, &start(&thread)).await);
        let reply = resume(&thread, "answer", &ask);
        for _ in 0..2 {
            match route {
                "receive" => {
                    let received = agui::receive(&rt, &thread, &reply, &sam()).await.unwrap();
                    assert_eq!(received.messages, []);
                    assert_eq!(received.continued.len(), 1);
                    assert_eq!(received.continued[0].conversation_id(), Some(&thread));
                }
                "accept" => agui::accept(&rt, &thread, "lead", &reply, &sam())
                    .await
                    .unwrap(),
                "dispatch" => {
                    let plans = agui::dispatch(
                        &rt,
                        &thread,
                        &reply,
                        &sam(),
                        |_, _| -> Option<DispatchPlan> { panic!("echoed history routed again") },
                    )
                    .await
                    .unwrap();
                    assert!(
                        plans.is_empty(),
                        "a replay unexpectedly dispatched {plans:?}"
                    );
                }
                "thread" => drop(
                    agui::respond_thread(&rt, &thread, "lead", &reply, &sam(), None)
                        .await
                        .unwrap(),
                ),
                _ => {
                    let targets = agui::accept_with(
                        &rt,
                        &thread,
                        "lead",
                        &reply,
                        &sam(),
                        AguiRunOptions::new(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(targets.len(), 1);
                }
            }
        }
        let rest = respond(&rt, &thread, &reply).await;
        assert_eq!(text(&rest), "All done.");
        assert_eq!(policy.sent.load(Ordering::SeqCst), 1);
        model.assert_done();
        rt.shutdown().await;
    }
}

async fn parallel_delegated_answers(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let policy = Policy::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                delegate("researcher", "First")
                    .and_call("delegate_task", json!({"agent":"reviewer","task":"Second"})),
                Reply::text("Both done."),
            ],
        )
        .script(
            "researcher",
            [
                Reply::call("publish", json!({"draft":"A"})),
                Reply::text("done"),
            ],
        )
        .script(
            "reviewer",
            [
                Reply::call("publish", json!({"draft":"B"})),
                Reply::text("done"),
            ],
        );
    let rt = policy.runtime(store.clone(), &model).await;
    let initial = start(&thread);
    let first = card(&respond(&rt, &thread, &initial).await);
    support::wait_until("both children waiting", || async {
        rt.questions_for(&sam())
            .thread(&thread)
            .await
            .unwrap()
            .items
            .len()
            == 2
    })
    .await;
    let parent = parked(&store, &thread).await;
    let progress = rt.run_handle(&parent).progress(&sam()).await.unwrap();
    assert_eq!(progress.current.status, Some(RunStatus::Interrupted));
    assert_eq!(progress.current.run_ref(), parent);
    let history = held(&rt, &thread).await;
    let b = resume(&thread, "b", &first);
    let rest = respond(&rt, &thread, &b).await;
    verified(&history, &rest);
    let second = card(&rest);
    assert_ne!(first["subagentRunId"], second["subagentRunId"]);
    let c = resume(&thread, "c", &second);
    let done = respond(&rt, &thread, &c).await;
    verified(&history, &done);
    assert_eq!(text(&done), "Both done.");
    assert_eq!(card(&respond(&rt, &thread, &initial).await), first);
    assert_eq!(card(&respond(&rt, &thread, &b).await), second);
    assert_eq!(text(&respond(&rt, &thread, &c).await), "Both done.");
    assert_eq!(policy.sent.load(Ordering::SeqCst), 2);
    model.assert_done();
    rt.shutdown().await;
}

async fn approver_without_requester_history(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let policy = Policy::new();
    policy.visible.store(false, Ordering::SeqCst);
    let model = one();
    let rt = policy.runtime(store.clone(), &model).await;
    let request = start(&thread);
    let frames = respond(&rt, &thread, &request).await;
    verified(&[], &frames);
    assert_eq!(outcome(&frames), "success");
    let manager = Author::user("manager");
    let open = rt
        .questions_for(&manager)
        .thread(&thread)
        .await
        .unwrap()
        .items;
    assert_eq!(open.len(), 1);
    let ask = serde_json::to_value(stonetread::agui::interrupt(&open[0])).unwrap();
    let reply = post(
        &thread,
        "manager",
        json!([]),
        json!([answer(&ask)]),
        json!([]),
    );
    for response in [
        agui::respond_run(&rt, &thread, "lead", &reply, &manager).await,
        agui::respond_thread(&rt, &thread, "lead", &reply, &manager, Some(0)).await,
        agui::respond_with(
            &rt,
            &thread,
            "lead",
            &reply,
            &manager,
            Some(0),
            AguiRunOptions::new(),
        )
        .await,
    ] {
        let ack = read(response.unwrap()).await.unwrap();
        verified(&[], &ack);
        assert_eq!(ack.len(), 2, "approver should only see the receipt");
        assert_eq!(outcome(&ack), "success");
    }
    policy.visible.store(true, Ordering::SeqCst);
    let redelivery = respond(&rt, &thread, &request).await;
    assert_eq!(redelivery, frames);
    assert!(
        redelivery
            .iter()
            .all(|frame| !frame.text().contains(open[0].id.as_str()))
    );
    let parent = runs(&store, &thread).await[0].run_ref();
    let result = rt.run_handle(&parent).wait().await.unwrap();
    assert_eq!(result.text(), "All done.");
    assert_eq!(policy.sent.load(Ordering::SeqCst), 1);
    model.assert_done();
    rt.shutdown().await;
}

async fn parent_card_precedes_child(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let policy = Policy::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                delegate("researcher", "Find it.").and_call("review", json!({})),
                Reply::text("All done."),
            ],
        )
        .script(
            "researcher",
            [
                Reply::call("publish", json!({"draft":"private-memo"})),
                Reply::text("Work done."),
            ],
        );
    let rt = policy.runtime(store.clone(), &model).await;
    let initial = start(&thread);
    let first = respond(&rt, &thread, &initial).await;
    verified(&[], &first);
    assert_eq!(outcome(&first), "interrupt");
    let parent = as_json(&first.last().unwrap().known_event())["outcome"]["interrupts"][0].clone();
    assert_eq!(parent["metadata"]["stonetread"]["tool"], "review");
    assert!(parent["subagentRunId"].is_null());
    let history = held(&rt, &thread).await;
    let next = resume(&thread, "parent", &parent);
    let second = respond(&rt, &thread, &next).await;
    verified(&history, &second);
    let child = card(&second);
    assert_eq!(child["metadata"]["stonetread"]["tool"], "publish");
    let done = respond(&rt, &thread, &resume(&thread, "child", &child)).await;
    verified(&history, &done);
    assert_eq!(text(&done), "All done.");
    assert_eq!(card(&respond(&rt, &thread, &next).await), child);
    assert_eq!(policy.sent.load(Ordering::SeqCst), 1);
    model.assert_done();
    rt.shutdown().await;
}

/// The final error is a committed response even when the parent failed
/// immediately after the initial read of its running continuation.
async fn failed_continuation_replays_the_same_error(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let policy = Policy::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                delegate("researcher", "Send it"),
                Reply::fails(stonetread::model::ModelError::Other(
                    "failed after resume".into(),
                )),
            ],
        )
        .script(
            "researcher",
            [
                Reply::call("publish", json!({"draft":"memo"})),
                Reply::text("ok"),
            ],
        );
    let rt = policy.runtime(store.clone(), &model).await;
    let first = respond(&rt, &thread, &start(&thread)).await;
    let request = resume(&thread, "retry-error", &card(&first));
    let response = respond(&rt, &thread, &request).await;
    let error = as_json(&response.last().unwrap().known_event());
    assert_eq!(error["type"], "RUN_ERROR");
    assert_eq!(error["code"], "MODEL_FAILED");
    let end = store
        .response_boundary(&ExecutionScope::from(&thread), &RunId::from("retry-error"))
        .await
        .unwrap()
        .unwrap()
        .end
        .unwrap();
    let parent = store
        .run(&RunRef::new(&thread, &end.parent))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Some(end.through_seq), parent.last_event_seq);
    let replay = respond(&rt, &thread, &request).await;
    assert_eq!(as_json(&replay.last().unwrap().known_event()), error);
    assert_eq!(policy.sent.load(Ordering::SeqCst), 1);
    model.assert_done();
    rt.shutdown().await;
}

/// A second user sends a message to the same agent. Check both a question
/// already open at admission and one the child leaves afterwards. A child
/// merely doing work must not cause a premature acknowledgement.
async fn another_requester_only_gets_an_ack(store: Arc<dyn Store>) {
    enum Question {
        BeforePost,
        AfterPost,
        Never,
    }
    for timing in [Question::BeforePost, Question::AfterPost, Question::Never] {
        let thread = ThreadId::generate();
        let policy = Policy::new();
        let pause = Pause::new();
        let child = if matches!(timing, Question::Never) {
            vec![Reply::text("Work done.").pause_after(0, pause.clone())]
        } else {
            vec![
                Reply::call("publish", json!({"draft":"private-memo"}))
                    .pause_after(0, pause.clone()),
                Reply::text("Work done."),
            ]
        };
        let model = ScriptedProvider::new()
            .script(
                "lead",
                [
                    delegate("researcher", "Find it."),
                    Reply::text("One done."),
                    Reply::text("Both done."),
                ],
            )
            .script("researcher", child);
        let rt = policy.runtime(store.clone(), &model).await;
        let first = read(
            agui::respond_run(&rt, &thread, "lead", &start(&thread), &sam())
                .await
                .unwrap(),
        );
        pause.entered().await;
        parked(&store, &thread).await;
        if matches!(timing, Question::BeforePost) {
            pause.release();
            support::wait_until("the private question is visible", || async {
                rt.questions_for(&sam())
                    .thread(&thread)
                    .await
                    .unwrap()
                    .items
                    .len()
                    == 1
            })
            .await;
        }
        let other = Author::user("pat");
        let request = post(
            &thread,
            "other",
            json!([user("m2", "Hello")]),
            json!([]),
            json!([]),
        );
        let reader = read(
            agui::respond_run(&rt, &thread, "lead", &request, &other)
                .await
                .unwrap(),
        );
        if !matches!(timing, Question::BeforePost) {
            tokio::time::sleep(Duration::from_millis(60)).await;
            assert!(!reader.is_finished(), "no approval has been requested yet");
            pause.release();
        }
        let initial = first.await.unwrap();
        let frames = reader.await.unwrap();
        verified(&[], &frames);
        assert_eq!(outcome(&frames), "success");
        let queued = rt.run_handle(&RunRef::new(&thread, "other"));
        if matches!(timing, Question::Never) {
            assert!(
                !text(&frames).is_empty(),
                "a normal child did not block on approval"
            );
        } else {
            let ask = card(&initial);
            assert_eq!(frames.len(), 2);
            for frame in &frames {
                for private in [
                    "private-memo",
                    ask["id"].as_str().unwrap(),
                    ask["subagentRunId"].as_str().unwrap(),
                ] {
                    assert!(!frame.text().contains(private), "{frame:?}");
                }
            }
            assert_eq!(queued.current_status().await.unwrap(), RunStatus::Queued);
            assert_eq!(policy.sent.load(Ordering::SeqCst), 0);
            let parent = rt
                .answer(
                    &thread,
                    [Answer::approve(ask["id"].as_str().unwrap())],
                    &sam(),
                )
                .await
                .unwrap();
            assert_eq!(parent.wait().await.unwrap().outcome, Outcome::Succeeded);
            assert_eq!(policy.sent.load(Ordering::SeqCst), 1);
        }
        assert_eq!(queued.wait().await.unwrap().outcome, Outcome::Succeeded);
        let repeated = read(
            agui::respond_run(&rt, &thread, "lead", &request, &other)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(repeated, frames);
        assert_eq!(
            rt.stored_messages(&thread)
                .await
                .unwrap()
                .iter()
                .filter(|m| m.id.as_str() == "m2" && m.author.as_ref() == Some(&other))
                .count(),
            1
        );
        model.assert_done();
        rt.shutdown().await;
    }
}

on_both_stores!(
    another_requester_only_gets_an_ack,
    failed_continuation_replays_the_same_error,
    delegated_approval_resume_and_visibility_replay,
    delegated_answer_entrypoints,
    parallel_delegated_answers,
    approver_without_requester_history,
    parent_card_precedes_child,
);

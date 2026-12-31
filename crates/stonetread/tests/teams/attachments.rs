//! A task owns one question and only its final files can be published.
use super::{
    Arc, ClockOffset, Duration, MemoryStore, Pause, Reply, ScriptedProvider, Shared, TestDatabase,
    author, json, model_input, spawn, wait,
};
use futures::future::BoxFuture;
use std::sync::atomic::{AtomicBool, Ordering};
use stonetread::files::{FileContext, FilePurpose, FileStore};
use stonetread::output::MessageCursor;
use stonetread::prelude::*;
use stonetread::store::MessageQuery;
use stonetread::{ContentPart, Error, ExecutionScope, FileRef, SubagentContext, TaskStatus};

fn file(id: &str, revision: u32) -> FileRef {
    FileRef::new(id, revision, format!("{id}.png"), "image/png", 1).unwrap()
}

#[derive(Clone, Default)]
struct Revoked {
    publish: Arc<AtomicBool>,
    admit: Arc<AtomicBool>,
    delegate: Arc<AtomicBool>,
}

impl FileStore for Revoked {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<()>> {
        Box::pin(async move {
            let denied = match cx.purpose {
                FilePurpose::Publish if cx.scope.conversation_id().is_some() => {
                    // The first file is permitted. Deny the second file only.
                    file.id == "key" && self.publish.load(Ordering::SeqCst)
                }
                FilePurpose::Admit => self.admit.load(Ordering::SeqCst),
                FilePurpose::Delegate => {
                    let team = cx.team.as_ref().unwrap();
                    let agent = if team.task == team.root {
                        "lead"
                    } else {
                        "mail"
                    };
                    assert_eq!(cx.agent.as_ref().unwrap().as_str(), agent);
                    assert_eq!(cx.scope.conversation_id(), Some(&team.thread));
                    assert_eq!(cx.run_id.as_ref().unwrap().as_str(), team.instance);
                    self.delegate.load(Ordering::SeqCst)
                }
                _ => false,
            };
            if denied || cx.by != author() {
                return Err(Error::invalid_argument("file access was revoked"));
            }
            Ok(())
        })
    }

    fn read<'a>(
        &'a self,
        _cx: &'a FileContext,
        _file: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<Vec<u8>>> {
        Box::pin(async { Ok(vec![1]) })
    }
}

async fn host(
    store: Shared,
    clock: ClockOffset,
    model: &ScriptedProvider,
    files: Revoked,
) -> Runtime {
    let agent = |key: &str| Agent::builder(key).model(format!("scripted:{key}"));
    let child = |key: &str| {
        Subagent::new(key)
            .description("Inspect public text.")
            .context(SubagentContext::Conversation)
    };
    Runtime::builder()
        .store(store)
        .clock(clock)
        .worker(crate::support::test_worker())
        .file_store(files)
        .model_provider(model.clone())
        .agent(
            agent("lead")
                .collaboration(Collaboration::new().max_depth(2))
                .subagent(child("mail"))
                .subagent(child("chat"))
                .build()
                .unwrap(),
        )
        .agent(agent("mail").subagent(child("nested")).build().unwrap())
        .agent(agent("chat").build().unwrap())
        .agent(agent("nested").build().unwrap())
        .build()
        .await
        .unwrap()
}

fn sent(model: &ScriptedProvider, agent: &str, index: usize) -> Vec<FileRef> {
    model.requests_for(agent)[index]
        .parts
        .values()
        .flatten()
        .filter_map(ContentPart::as_file)
        .cloned()
        .collect()
}

async fn file_only_task_reconnects(store: Shared, clock: ClockOffset) {
    let input = file("photo", 1);
    let output = file("thumbnail", 3);
    let model = ScriptedProvider::new().script("lead", [Reply::file(output.clone())]);
    let revoked = Revoked::default();
    let rt = host(store.clone(), clock.clone(), &model, revoked.clone()).await;
    let thread = ThreadId::generate();
    let by = author();
    let question = Message::user("").id("origin").attachment(input.clone());
    let request =
        TaskRequest::for_message(&thread, "lead", &by, question.clone()).publish_result(true);
    revoked.admit.store(true, Ordering::SeqCst);
    assert!(rt.start_task(request.clone()).await.is_err());
    revoked.admit.store(false, Ordering::SeqCst);
    let task = rt.start_task(request.clone()).await.unwrap();
    let answer = task.wait().await.unwrap();
    assert_eq!(answer.status, TaskStatus::Completed);
    assert_eq!(answer.result.as_deref(), Some(""));
    assert_eq!(answer.attachments().collect::<Vec<_>>(), [&output]);
    assert_eq!(sent(&model, "lead", 0), [input]);
    rt.shutdown().await;

    let rt = host(store, clock, &model, revoked.clone()).await;
    revoked.admit.store(true, Ordering::SeqCst);
    assert!(rt.start_task(request.clone()).await.is_err());
    revoked.admit.store(false, Ordering::SeqCst);
    let replay = rt.start_task(request).await.unwrap();
    assert_eq!(replay.wait().await.unwrap(), answer);
    assert_eq!(
        replay.publish_result(&by).await.unwrap(),
        task.result_message_id()
    );
    let rows = rt
        .read_message_page(&thread, &by, MessageCursor::before(u64::MAX), 10)
        .await
        .unwrap()
        .messages;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].parts, question.parts);
    assert_eq!(rows[1].parts, answer.parts);
    assert_eq!(rows[1].metadata["replyTo"], "origin");
    assert!(
        rt.read_message_page(&thread, &Author::user("other"), MessageCursor::after(0), 2)
            .await
            .is_err()
    );
    let page = rt.read_output_page(&thread, None, 2).await.unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].text, "");
    assert_eq!(
        page.messages[0].attachments().collect::<Vec<_>>(),
        [&output]
    );
    assert_eq!(page.messages[0].id, replay.result_message_id());
    assert_eq!(model.requests().len(), 1);
    rt.shutdown().await;
    model.assert_done();
}

async fn manual_publication_rechecks_all_files(store: Shared, clock: ClockOffset) {
    let first = file("chart", 1);
    let second = file("key", 4);
    let model = ScriptedProvider::new().script(
        "lead",
        [Reply::text("Map ")
            .and_file(first.clone())
            .and_text(" legend ")
            .and_file(second.clone())],
    );
    let revoked = Revoked::default();
    revoked.publish.store(true, Ordering::SeqCst);
    let rt = host(store, clock, &model, revoked.clone()).await;
    let thread = ThreadId::generate();
    let by = author();
    let task = rt
        .start_task(
            TaskRequest::new(&thread, "lead", &by, "draw", "Draw the map.").publish_result(true),
        )
        .await
        .unwrap();
    let answer = task.wait().await.unwrap();
    assert_eq!(answer.status, TaskStatus::Completed);
    assert_eq!(answer.result.as_deref(), Some("Map  legend "));
    assert_eq!(
        answer.parts,
        [
            ContentPart::Text("Map ".into()),
            ContentPart::File(first),
            ContentPart::Text(" legend ".into()),
            ContentPart::File(second),
        ]
    );
    assert!(task.publish_result(&by).await.is_err());
    assert_eq!(rt.stored_messages(&thread).await.unwrap().len(), 0);
    revoked.publish.store(false, Ordering::SeqCst);
    assert!(task.publish_result(&Author::user("other")).await.is_err());
    let (a, b) = tokio::join!(task.publish_result(&by), task.publish_result(&by));
    assert_eq!(a.unwrap(), b.unwrap());
    let page = rt.read_output_page(&thread, None, 10).await.unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].parts, answer.parts);
    assert_eq!(model.requests().len(), 1);
    rt.shutdown().await;
    model.assert_done();
}

async fn steering_rechecks_the_same_private_root_input(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::text("draft").pause_after(0, pause.clone()),
            Reply::text("final"),
        ],
    );
    let rt = host(store, clock, &model, Revoked::default()).await;
    let thread = ThreadId::generate();
    let by = author();
    let input = file("drawing", 2);
    let task = rt
        .start_task(TaskRequest::for_message(
            &thread,
            "lead",
            &by,
            Message::user("Inspect").attachment(input.clone()),
        ))
        .await
        .unwrap();
    pause.entered().await;
    task.steer(&by, "legend", "Check the legend.")
        .await
        .unwrap();
    pause.release();
    let answer = task.wait().await.unwrap();
    assert_eq!(answer.status, TaskStatus::Completed);
    assert_eq!(sent(&model, "lead", 0), std::slice::from_ref(&input));
    assert_eq!(sent(&model, "lead", 1), [input]);
    rt.shutdown().await;
    model.assert_done();
}

async fn steering_keeps_only_the_final_attachment(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::file(file("draft", 1)).pause_after(0, pause.clone()),
            Reply::file(file("final", 1)),
        ],
    );
    let rt = host(store, clock, &model, Revoked::default()).await;
    let thread = ThreadId::generate();
    let by = author();
    let task = rt
        .start_task(TaskRequest::new(
            &thread,
            "lead",
            &by,
            "draw",
            "Draw the map.",
        ))
        .await
        .unwrap();
    pause.entered().await;
    task.steer(&by, "correct", "Change the legend.")
        .await
        .unwrap();
    pause.release();
    let answer = task.wait().await.unwrap();
    assert_eq!(answer.status, TaskStatus::Completed);
    assert!(answer.attachments().eq([&file("final", 1)]));
    let observation = task
        .input_observation(&by, stonetread::task::TaskInputKey::steer("correct"))
        .await
        .unwrap()
        .unwrap();
    assert!(observation.has_output);
    assert_eq!(rt.stored_messages(&thread).await.unwrap().len(), 0);
    let id = task.publish_result(&by).await.unwrap();
    let public = rt.public_message(&thread, id).await.unwrap().unwrap();
    assert_eq!(public.parts, answer.parts);
    assert_eq!(sent(&model, "lead", 1), Vec::<FileRef>::new());
    rt.shutdown().await;
    model.assert_done();
}

async fn only_selected_direct_children_get_files(store: Shared, clock: ClockOffset) {
    let first = file("a", 1);
    let second = file("b", 1);
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("mail"),
                spawn("chat"),
                wait("all"),
                Reply::text("Done"),
            ],
        )
        .script(
            "mail",
            [
                spawn("nested"),
                wait("all"),
                Reply::file(file("private", 1)),
            ],
        )
        .script("chat", [Reply::text("No files here")])
        .script("nested", [Reply::text("Text only")]);
    let rt = host(store.clone(), clock, &model, Revoked::default()).await;
    let thread = ThreadId::generate();
    let by = author();
    rt.append(
        &thread,
        [
            Message::user("Earlier text")
                .attachment(file("older", 1))
                .author(&by),
            Message::user("").attachment(file("old", 1)).author(&by),
        ],
    )
    .await
    .unwrap();
    let request = |a, b| {
        let question = Message::user("")
            .id("history-1")
            .author(&by)
            .with_parts(vec![
                ContentPart::File(a),
                ContentPart::Text("Compare".into()),
                ContentPart::File(b),
            ]);
        TaskRequest::for_message(&thread, "lead", &by, question).inherit_context(true)
    };
    let original = request(first.clone(), second.clone());
    for invalid in [
        vec![file("a", 2)],
        vec![file("old", 1)],
        vec![second.clone(), first.clone()],
    ] {
        assert!(
            rt.start_task(original.clone().delegate_attachments("mail", invalid))
                .await
                .is_err()
        );
    }
    let select = |q: TaskRequest| {
        q.delegate_attachments("mail", [second.clone()])
            .delegate_attachments("nested", [second.clone()])
    };
    let task = rt.start_task(select(original.clone())).await.unwrap();
    let answer = task.wait().await.unwrap();
    assert_eq!(answer.status, TaskStatus::Completed);
    assert!(answer.attachments().next().is_none());
    assert!(rt.start_task(original).await.is_err());
    for changed in [
        request(second.clone(), first.clone()),
        request(file("a", 2), second.clone()),
        request(
            FileRef {
                id: "replacement".into(),
                ..first.clone()
            },
            second.clone(),
        ),
    ] {
        assert!(rt.start_task(select(changed)).await.is_err());
    }
    assert_eq!(sent(&model, "lead", 0), [first, second.clone()]);
    assert!(model_input(&model, "lead", 0).contains("Earlier text"));
    assert_eq!(sent(&model, "mail", 0), [second]);
    for worker in ["chat", "nested"] {
        assert_eq!(sent(&model, worker, 0), Vec::<FileRef>::new());
    }
    assert!(model_input(&model, "chat", 0).contains("Compare"));
    // The first child received this as a team assignment, not a new user turn.
    assert!(!model_input(&model, "nested", 0).contains("Compare"));
    assert!(!model_input(&model, "lead", 3).contains("private.png"));
    let scope = ExecutionScope::standalone(&RunId::from(answer.instance_id));
    let rows = store.messages(&MessageQuery::new(&scope)).await.unwrap();
    let source = rows.iter().find(|m| m.id == "history-1").unwrap();
    assert_eq!(source.content, "Compare");
    assert_eq!(source.attachments().count(), 2);
    rt.shutdown().await;
    model.assert_done();
}

async fn revoked_delegation_never_runs_child(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new()
        .script("lead", [spawn("mail"), wait("all"), Reply::text("Stopped")]);
    let revoked = Revoked::default();
    revoked.delegate.store(true, Ordering::SeqCst);
    let rt = host(store, clock, &model, revoked).await;
    let thread = ThreadId::generate();
    let by = author();
    let question = Message::user("Inspect").attachment(file("map", 1));
    let task = rt
        .start_task(
            TaskRequest::for_message(&thread, "lead", &by, question)
                .delegate_attachments("mail", [file("map", 1)]),
        )
        .await
        .unwrap();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    let child = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.agent == "mail")
        .unwrap();
    assert_eq!(child.status, TaskStatus::Failed);
    assert_eq!(model.requests_for("mail").len(), 0);
    rt.shutdown().await;
    model.assert_done();
}

async fn followup_reuses_text_without_reusing_files(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script("lead", [spawn("mail"), wait("all")])
        .script(
            "mail",
            [
                Reply::text("First report")
                    .and_file(file("private", 1))
                    .pause_after(0, pause.clone()),
                Reply::text("Second report"),
            ],
        );
    let rt = host(store, clock, &model, Revoked::default()).await;
    let thread = ThreadId::generate();
    let by = author();
    let input = file("map", 1);
    let question = Message::user("Inspect").attachment(input.clone());
    let task = rt
        .start_task(
            TaskRequest::for_message(&thread, "lead", &by, question)
                .delegate_attachments("mail", [input.clone()]),
        )
        .await
        .unwrap();
    pause.entered().await;
    super::waiting(&task).await;
    let instance = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.agent == "mail")
        .unwrap()
        .instance_id;
    model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":instance, "task":"Revise."}),
        ),
    );
    model.queue_for("lead", wait("all"));
    model.queue_for("lead", Reply::text("Final."));
    pause.release();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    assert_eq!(sent(&model, "mail", 0), [input]);
    assert_eq!(sent(&model, "mail", 1), Vec::<FileRef>::new());
    assert!(model_input(&model, "mail", 1).contains("First report"));
    assert!(!model_input(&model, "lead", 2).contains("private.png"));
    rt.shutdown().await;
    model.assert_done();
}

async fn synchronous_background_is_text_only(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call("delegate_task", json!({"agent":"chat", "task":"Compare."})),
                Reply::text("Done"),
            ],
        )
        .script(
            "chat",
            [Reply::text("Checked.").and_file(file("private", 1))],
        );
    let rt = host(store, clock, &model, Revoked::default()).await;
    let thread = ThreadId::generate();
    let by = author();
    let input = file("map", 1);
    let question = Message::user("Question.")
        .author(&by)
        .attachment(input.clone());
    rt.run(
        RunRequest::new(&thread, "lead")
            .requested_by(&by)
            .message(question),
    )
    .await
    .unwrap()
    .wait()
    .await
    .unwrap();
    crate::support::wait_until("child report", || async {
        model.requests_for("lead").len() == 2
            && rt.thread_activity(&thread).await.unwrap().is_idle()
    })
    .await;
    assert_eq!(sent(&model, "lead", 0), [input]);
    assert_eq!(sent(&model, "chat", 0), Vec::<FileRef>::new());
    assert!(model_input(&model, "chat", 0).contains("Question."));
    assert!(model_input(&model, "lead", 1).contains("Checked."));
    assert!(
        sent(&model, "lead", 1)
            .iter()
            .all(|file| file.id != "private")
    );
    rt.shutdown().await;
    model.assert_done();
}

async fn handoff_runtime(
    store: Shared,
    clock: ClockOffset,
    model: &ScriptedProvider,
    files: &Revoked,
    reader: ThreadId,
) -> Runtime {
    Runtime::builder()
        .store(store)
        .clock(clock)
        .worker(crate::support::test_worker())
        .model_provider(model.clone())
        .file_store(files.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .background_agent("lead")
                .build()
                .unwrap(),
        )
        .background_task_policy(move |req| {
            let reader = reader.clone();
            async move {
                let id = req.origin.source.unwrap().message_id;
                let task = TaskRequest::new(
                    reader,
                    "lead",
                    &req.requested_by,
                    id.as_str(),
                    if id == "mismatch" {
                        "different"
                    } else {
                        "look"
                    },
                )
                .inherit_attachments(id != "plain");
                Ok(Some(BackgroundDecision::start(task)))
            }
        })
        .build()
        .await
        .unwrap()
}

async fn host_handoff_uses_only_the_launching_input(store: Shared, clock: ClockOffset) {
    use stonetread::task::BackgroundDecision;
    let by = author();
    let desk = ThreadId::generate();
    let destination = ThreadId::generate();
    let reader = destination.clone();
    let input = file("chosen", 2);
    let model = ScriptedProvider::new().script(
        "lead",
        [Reply::text("with file"), Reply::text("without file")],
    );
    let files = Revoked::default();
    let rt = handoff_runtime(store, clock, &model, &files, reader).await;
    assert!(
        rt.start_task(
            TaskRequest::new(&destination, "lead", &by, "host", "look").inherit_attachments(true)
        )
        .await
        .is_err()
    );
    for (id, selected) in [
        ("ok", true),
        ("plain", false),
        ("mismatch", false),
        ("denied", false),
    ] {
        files.delegate.store(id == "denied", Ordering::SeqCst);
        model.queue_for(
            "desk",
            Reply::call("start_task", json!({"instruction":"invented"})),
        );
        model.queue_for("desk", Reply::text("done"));
        let mut msg = Message::user("look").id(id).author(&by);
        if id != "plain" {
            msg.push_attachment(input.clone());
        }
        let run = rt
            .run(
                RunRequest::new(&desk, "desk")
                    .requested_by(&by)
                    .message(msg),
            )
            .await
            .unwrap();
        assert_eq!(run.wait().await.unwrap().text(), "done");
        let task = rt.task_for_request(&destination, id, &by).await.unwrap();
        if id == "mismatch" {
            assert!(task.is_none());
            continue;
        }
        let result = tokio::time::timeout(Duration::from_secs(12), task.unwrap().wait())
            .await
            .unwrap()
            .unwrap();
        if id == "denied" {
            assert_ne!(result.status, TaskStatus::Completed);
        } else {
            assert_eq!(result.status, TaskStatus::Completed);
            let expected = selected
                .then(|| input.clone())
                .into_iter()
                .collect::<Vec<_>>();
            assert_eq!(sent(&model, "lead", usize::from(!selected)), expected);
        }
    }
    assert_eq!(rt.stored_messages(&destination).await.unwrap(), []);
    rt.shutdown().await;
    model.assert_done();
}

on_both_stores!(
    host_handoff_uses_only_the_launching_input,
    steering_rechecks_the_same_private_root_input,
    file_only_task_reconnects,
    manual_publication_rechecks_all_files,
    steering_keeps_only_the_final_attachment,
    only_selected_direct_children_get_files,
    revoked_delegation_never_runs_child,
    followup_reuses_text_without_reusing_files,
    synchronous_background_is_text_only,
);

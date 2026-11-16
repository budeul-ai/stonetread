//! `Runtime::respond`: one agent answers one AG-UI request (brief `final-shortcut.md`, section
//! 6, tests 1 to 9). It is `receive`, then `run` when the request brought a new message of the
//! person, then `subscribe` to the end of the thread's work.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty`.

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use serde_json::{Value, json};
use stonetread::agui::{Event, StreamCheck};
use stonetread::store::RunRecord;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{Frame, ToolCallStatus, prelude::*};
use support::sse::{shown_text, type_of};
use support::{approval_tool, builder, request, runs, scripted_agent, wait_until, within};

fn user(id: &str, text: &str) -> Value {
    json!({ "id": id, "role": "user", "content": text })
}

fn noop() -> Tool {
    Tool::builder("noop")
        .description("Does nothing.")
        .input_schema(json!({ "type": "object" }))
        .function(|_cx, _arguments| async move { Ok::<_, ToolError>("ok") })
}

/// Every frame of a stream, to its end.
async fn all(mut frames: Subscription) -> Vec<Frame> {
    within("the stream to end", async {
        let mut out = Vec::new();
        while let Some(frame) = frames.next().await {
            out.push(frame.unwrap());
        }
        out
    })
    .await
}

fn shape(frames: &[Frame]) -> Vec<(Option<u64>, String)> {
    frames
        .iter()
        .map(|frame| (frame.seq, type_of(&frame.event)))
        .collect()
}

fn text(frames: &[Frame]) -> String {
    shown_text(frames.iter().map(|frame| &frame.event))
}

/// The stream is one a client accepts, and it ends between runs.
fn checked(frames: &[Frame]) {
    let mut check = StreamCheck::new(&[]);
    for frame in frames {
        check.observe(&frame.event).unwrap();
    }
    check.finish(false).unwrap();
}

/// What is stored of each message, without the generated ids.
type StoredShape = Vec<(u64, String, Option<String>, Option<String>, String, bool)>;

async fn stored(runtime: &Runtime, thread: &ThreadId) -> StoredShape {
    runtime
        .stored_messages(thread)
        .await
        .unwrap()
        .iter()
        .map(|m| {
            (
                m.seq,
                format!("{:?}", m.role),
                m.author.as_ref().map(|a| a.id().to_owned()),
                m.author
                    .as_ref()
                    .and_then(|a| a.display_name().map(str::to_owned)),
                m.content.clone(),
                m.visible,
            )
        })
        .collect()
}

/// What is stored of a run, without the generated ids: agent, status, requester, client tools.
type RunShape = (
    String,
    RunStatus,
    Option<String>,
    Option<Vec<stonetread::agui::Tool>>,
);

/// What is stored of each run, without the generated ids.
fn run_shapes(runs: Vec<RunRecord>) -> Vec<RunShape> {
    runs.into_iter()
        .map(|run| {
            (
                run.agent.to_string(),
                run.status,
                run.requested_by.map(|a| a.id().to_owned()),
                run.request.client_tools,
            )
        })
        .collect()
}

#[tokio::test]
async fn respond_gives_the_stored_state_and_the_stream_of_the_two_steps() -> stonetread::Result<()>
{
    let me = Author::user("1").name("민수");
    let thread = ThreadId::from("t-1");
    let body = request(&thread, json!([user("u1", "안녕")]), json!([]), json!([]));
    let script = || ScriptedProvider::new().then(Reply::text("안녕하세요, 민수 님.").in_pieces(3));

    // The two steps, written by hand.
    let (store_a, model_a) = (MemoryStore::new(), script());
    let a = builder(&store_a, &model_a)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let received = a.receive(&thread, &body, &me).await?;
    if !received.messages.is_empty() {
        a.run(
            RunRequest::new(&thread, "assistant")
                .client_tools(received.client_tools)
                .requested_by(me.clone()),
        )
        .await?;
    }
    let two = all(a
        .subscribe(&thread, Subscribe::after(0).until_idle())
        .await?)
    .await;

    // The one call.
    let (store_b, model_b) = (MemoryStore::new(), script());
    let b = builder(&store_b, &model_b)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let one = all(b.respond(&thread, "assistant", &body, &me, Some(0)).await?).await;

    // With `Some(0)` there is no catch-up, so the lists do not depend on timing.
    assert_eq!(shape(&two), shape(&one));
    assert_eq!(text(&two), text(&one));
    assert_eq!(text(&one), "안녕하세요, 민수 님.");
    assert_eq!(one[0].seq, Some(1));
    assert!(matches!(one[0].event, Event::RunStarted(_)));
    checked(&one);
    assert_eq!(stored(&a, &thread).await, stored(&b, &thread).await);
    let (runs_a, runs_b) = (
        run_shapes(runs(&store_a, &thread).await),
        run_shapes(runs(&store_b, &thread).await),
    );
    assert_eq!(runs_a, runs_b);
    assert_eq!(runs_b.len(), 1);
    a.shutdown().await;
    b.shutdown().await;
    model_a.assert_done();
    model_b.assert_done();
    Ok(())
}

/// An approval answered in `resume`, with no new message: the run `receive` queued carries the
/// step on, and `respond` starts no run of its own.
#[tokio::test]
async fn respond_carries_on_the_answers_of_resume_and_starts_no_run() -> stonetread::Result<()> {
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .then(Reply::call("send", json!({})))
        .then_text("보냈습니다");
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .build()
        .await?;
    let asking = request(
        &thread,
        json!([user("u1", "보내 줘")]),
        json!([]),
        json!([]),
    );
    all(runtime
        .respond(&thread, "assistant", &asking, &me, Some(0))
        .await?)
    .await;
    let asks = runtime.snapshot(&thread).await?.pending_questions;
    assert_eq!(asks.len(), 1);
    let position = runtime.last_event_seq(&thread).await?;

    let answer = request(
        &thread,
        json!([user("u1", "보내 줘")]),
        json!([{ "interruptId": asks[0].id.as_str(), "status": "resolved", "payload": { "approved": true } }]),
        json!([]),
    );
    let resumed = all(runtime
        .respond(&thread, "assistant", &answer, &me, Some(position))
        .await?)
    .await;
    assert_eq!(text(&resumed), "보냈습니다");
    assert!(
        resumed
            .iter()
            .any(|frame| matches!(&frame.event, Event::ToolCallResult(_)))
    );
    assert!(
        resumed
            .iter()
            .all(|frame| frame.seq.is_none_or(|seq| seq > position))
    );
    assert_eq!(
        runs(&store, &thread).await.len(),
        2,
        "the asking run and its carrier"
    );
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_answer_that_is_not_allowed_stores_nothing_and_starts_no_run() -> stonetread::Result<()>
{
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let store = MemoryStore::new();
    let model = ScriptedProvider::new().then(Reply::call("send", json!({})));
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .build()
        .await?;
    let asking = request(
        &thread,
        json!([user("u1", "보내 줘")]),
        json!([]),
        json!([]),
    );
    all(runtime
        .respond(&thread, "assistant", &asking, &me, Some(0))
        .await?)
    .await;
    let asks = runtime.snapshot(&thread).await?.pending_questions;
    let position = runtime.last_event_seq(&thread).await?;

    // Someone who did not ask answers, and writes a new message too.
    let by_another = request(
        &thread,
        json!([user("u1", "보내 줘"), user("u-x", "내가 승인한다")]),
        json!([{ "interruptId": asks[0].id.as_str(), "status": "resolved", "payload": { "approved": true } }]),
        json!([]),
    );
    let refused = runtime
        .respond(
            &thread,
            "assistant",
            &by_another,
            &Author::user("2"),
            Some(position),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(runtime.last_event_seq(&thread).await?, position);
    assert_eq!(runs(&store, &thread).await.len(), 1);
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

/// The run takes the tools the screen offers; the client tool's result, with no new message,
/// is carried on by the run `receive` queued.
#[tokio::test]
async fn respond_gives_the_run_the_tools_the_screen_offers() -> stonetread::Result<()> {
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let tools = json!([{ "name": "pick_date", "description": "Picks a date.", "parameters": { "type": "object" } }]);
    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .then(Reply::call("pick_date", json!({})))
        .then_text("화요일로 했습니다");
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let asking = request(
        &thread,
        json!([user("u1", "날짜 골라 줘")]),
        json!([]),
        tools.clone(),
    );
    let first = all(runtime
        .respond(&thread, "assistant", &asking, &me, Some(0))
        .await?)
    .await;
    checked(&first);
    assert!(model.requests()[0].tool_names().contains(&"pick_date"));
    let calls = support::calls(&store, &thread).await;
    assert_eq!(calls.len(), 1, "the call is open, waiting for the screen");
    let call = calls[0].tool_call_id.clone();
    let position = runtime.last_event_seq(&thread).await?;

    let result = request(
        &thread,
        json!([
            user("u1", "날짜 골라 줘"),
            { "id": "res-1", "role": "tool", "toolCallId": call.as_str(), "content": "화요일" },
        ]),
        json!([]),
        tools,
    );
    let second = all(runtime
        .respond(&thread, "assistant", &result, &me, Some(position))
        .await?)
    .await;
    assert_eq!(text(&second), "화요일로 했습니다");
    assert_eq!(runs(&store, &thread).await.len(), 2);
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

/// A second request of the same person while the run is in progress: its run is queued, then
/// merged into the running run, which reads the new message at its next step.
#[tokio::test]
async fn a_request_while_a_run_is_in_progress_is_merged_and_the_stream_covers_both()
-> stonetread::Result<()> {
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let pause = Pause::new();
    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .then(Reply::call("noop", json!({})).pause_after(0, pause.clone()))
        .then_text("둘 다 했습니다");
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![noop()]))
        .build()
        .await?;
    let first = runtime
        .respond(
            &thread,
            "assistant",
            &request(&thread, json!([user("u1", "하나")]), json!([]), json!([])),
            &me,
            None,
        )
        .await?;
    within("the model", pause.entered()).await;

    let second = runtime
        .respond(
            &thread,
            "assistant",
            &request(
                &thread,
                json!([user("u1", "하나"), user("u2", "둘")]),
                json!([]),
                json!([]),
            ),
            &me,
            None,
        )
        .await?;
    let statuses =
        |runs: Vec<RunRecord>| -> Vec<RunStatus> { runs.iter().map(|run| run.status).collect() };
    assert_eq!(
        statuses(runs(&store, &thread).await),
        [RunStatus::Running, RunStatus::Queued]
    );
    pause.release();

    let second = all(second).await;
    checked(&second);
    assert!(matches!(
        second.last().map(|frame| &frame.event),
        Some(Event::RunFinished(_))
    ));
    checked(&all(first).await);
    assert_eq!(
        statuses(runs(&store, &thread).await),
        [RunStatus::Succeeded, RunStatus::Merged]
    );
    assert_eq!(model.requests().len(), 2);
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("둘"))
    );
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_unknown_agent_fails_the_run_not_the_call() -> stonetread::Result<()> {
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let body = request(&thread, json!([user("u1", "안녕")]), json!([]), json!([]));
    let store = MemoryStore::new();
    let model = ScriptedProvider::new();
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;

    let frames = all(runtime
        .respond(&thread, "nobody", &body, &me, Some(0))
        .await?)
    .await;
    let error = frames
        .iter()
        .find(|frame| matches!(frame.event, Event::RunError(_)))
        .expect("a RUN_ERROR");
    assert_eq!(
        serde_json::to_value(&error.event).unwrap()["code"],
        "AGENT_NOT_FOUND"
    );
    assert_eq!(runtime.stored_messages(&thread).await?.len(), 1);
    assert_eq!(runs(&store, &thread).await[0].status, RunStatus::Failed);
    assert!(model.requests().is_empty(), "the model was not called");
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_malformed_agent_key_is_invalid_id_and_stores_nothing() -> stonetread::Result<()> {
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let body = request(&thread, json!([user("u1", "안녕")]), json!([]), json!([]));
    let store = MemoryStore::new();
    let runtime = builder(&store, &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;

    let error = runtime
        .respond(&thread, "no body", &body, &me, None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidId);
    assert!(runtime.stored_messages(&thread).await?.is_empty());
    assert_eq!(runtime.last_event_seq(&thread).await?, 0);
    assert!(runs(&store, &thread).await.is_empty());
    runtime.shutdown().await;
    Ok(())
}

/// The same request twice: the second brings nothing new, starts no run, stores nothing, and
/// still gets a stream, from a `join` and from the position the client holds.
#[tokio::test]
async fn a_request_with_nothing_new_starts_no_run_and_still_gets_a_stream() -> stonetread::Result<()>
{
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let body = request(&thread, json!([user("u1", "안녕")]), json!([]), json!([]));
    let store = MemoryStore::new();
    let model = ScriptedProvider::new().then_text("안녕하세요");
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    all(runtime
        .respond(&thread, "assistant", &body, &me, None)
        .await?)
    .await;
    let before = runtime.last_event_seq(&thread).await?;

    let joined = all(runtime
        .respond(&thread, "assistant", &body, &me, None)
        .await?)
    .await;
    assert!(!joined.is_empty());
    checked(&joined);
    assert!(matches!(
        joined.last().map(|frame| &frame.event),
        Some(Event::RunFinished(_))
    ));
    let after = all(runtime
        .respond(&thread, "assistant", &body, &me, Some(before))
        .await?)
    .await;
    assert!(!after.is_empty());
    checked(&after);
    assert!(matches!(after[0].event, Event::RunStarted(_)));

    assert_eq!(runs(&store, &thread).await.len(), 1);
    assert_eq!(runtime.last_event_seq(&thread).await?, before);
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn respond_after_shutdown_is_shut_down_and_stores_nothing() -> stonetread::Result<()> {
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let body = request(&thread, json!([user("u1", "안녕")]), json!([]), json!([]));
    let runtime = builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    runtime.shutdown().await;
    let error = runtime
        .respond(&thread, "assistant", &body, &me, None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ShutDown);
    assert!(runtime.stored_messages(&thread).await?.is_empty());
    Ok(())
}

/// A request with a new message and an answer in `resume` at once: the answer is carried on,
/// the approved call runs once, the new message is answered, and one stream covers it all.
#[tokio::test]
async fn a_request_with_a_new_message_and_an_answer_does_both() -> stonetread::Result<()> {
    let me = Author::user("1");
    let thread = ThreadId::from("t-1");
    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .then(Reply::call("send", json!({})))
        .then_text("보냈고, 제목도 바꿨습니다");
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .build()
        .await?;
    let asking = request(
        &thread,
        json!([user("u1", "보내 줘")]),
        json!([]),
        json!([]),
    );
    all(runtime
        .respond(&thread, "assistant", &asking, &me, Some(0))
        .await?)
    .await;
    let asks = runtime.snapshot(&thread).await?.pending_questions;
    assert_eq!(asks.len(), 1);
    let position = runtime.last_event_seq(&thread).await?;
    // What the client holds at `position`: the conversation as a snapshot gives it.
    let snapshot = serde_json::to_value(runtime.snapshot(&thread).await?).unwrap();
    let held: Vec<stonetread::agui::Message> =
        serde_json::from_value(snapshot["messages"].clone()).unwrap();

    let both = request(
        &thread,
        json!([user("u1", "보내 줘"), user("u2", "제목도 바꿔 줘")]),
        json!([{ "interruptId": asks[0].id.as_str(), "status": "resolved", "payload": { "approved": true } }]),
        json!([]),
    );
    let frames = all(runtime
        .respond(&thread, "assistant", &both, &me, Some(position))
        .await?)
    .await;
    let mut check = StreamCheck::new(&held);
    for frame in &frames {
        check.observe(&frame.event).unwrap();
    }
    check.finish(false).unwrap();
    assert!(
        frames
            .iter()
            .all(|frame| frame.seq.is_none_or(|seq| seq > position))
    );
    assert!(matches!(
        frames.last().map(|frame| &frame.event),
        Some(Event::RunFinished(_))
    ));
    assert_eq!(text(&frames), "보냈고, 제목도 바꿨습니다");

    // The approved call ran once, and the run that carried it read the new message too: the
    // run `respond` asked for was queued and merged into the carrier (the same agent and
    // person), as a message sent while a run is in progress is.
    let calls = support::calls(&store, &thread).await;
    assert_eq!(
        calls.iter().map(|call| call.status).collect::<Vec<_>>(),
        [ToolCallStatus::Succeeded]
    );
    assert_eq!(
        runs(&store, &thread)
            .await
            .iter()
            .map(|run| run.status)
            .collect::<Vec<_>>(),
        [
            RunStatus::Interrupted,
            RunStatus::Succeeded,
            RunStatus::Merged
        ]
    );
    assert_eq!(model.requests().len(), 2);
    let read = support::request_text(&model, 1);
    assert!(
        read.contains("done") && read.contains("제목도 바꿔 줘"),
        "{read}"
    );
    runtime.shutdown().await;
    Ok(())
}

/// While `shutdown()` is still running (the test above covers after it returned): the request is
/// stored and its run queued, not started here, and the stream is refused with `SHUT_DOWN`.
/// Another process, or this one after a restart, answers the message.
#[tokio::test]
async fn respond_while_shutting_down_stores_queues_and_is_shut_down() -> stonetread::Result<()> {
    let me = Author::user("1");
    let held = Pause::new();
    let store = MemoryStore::new();
    let model = ScriptedProvider::new().then(Reply::text("하던 일").pause_after(0, held.clone()));
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    // A run in progress holds the shutdown open.
    let working = runtime
        .run(
            RunRequest::new(&ThreadId::generate(), "assistant")
                .message(Message::user("하나").author(&me)),
        )
        .await?;
    within("the model", held.entered()).await;
    let stopping = {
        let runtime = runtime.clone();
        tokio::spawn(async move { runtime.shutdown().await })
    };
    let probe = ThreadId::generate();
    wait_until("the shutdown to begin", || async {
        runtime.subscribe(&probe, Subscribe::join()).await.is_err()
    })
    .await;

    let thread = ThreadId::from("t-1");
    let body = request(&thread, json!([user("u1", "안녕")]), json!([]), json!([]));
    let error = runtime
        .respond(&thread, "assistant", &body, &me, None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ShutDown);
    let texts: Vec<String> = runtime
        .stored_messages(&thread)
        .await?
        .iter()
        .map(|m| m.text().to_owned())
        .collect();
    assert_eq!(texts, ["안녕"]);
    let statuses = || async {
        runs(&store, &thread)
            .await
            .iter()
            .map(|run| run.status)
            .collect::<Vec<_>>()
    };
    assert_eq!(statuses().await, [RunStatus::Queued]);

    held.release();
    within("the shutdown", stopping).await.unwrap();
    assert_eq!(working.wait().await?.text(), "하던 일");
    assert_eq!(statuses().await, [RunStatus::Queued], "not started here");
    assert_eq!(model.requests().len(), 1, "the model was asked once");
    model.assert_done();
    Ok(())
}

//! Logs shared by the subscription, news and replay tests.

use serde_json::json;
use stonetread_core::{Message, NewQuestion, QuestionKind, RunEvent, RunStatus, RunsOn};

use super::{Log, Running, approval, call, calling, object, reasoning, text};

/// Write a delete call and leave the run interrupted on its approval.
pub async fn request_delete(log: &Log, mut run: Running, message_id: &str, question: NewQuestion) {
    let call_id = question.tool_call_id.as_ref().unwrap().as_str();
    let (message, new) = calling(message_id, "", call_id, "delete_file", "{}", RunsOn::Server);
    log.step(
        &mut run,
        vec![message],
        vec![new],
        &call(call_id, "delete_file", message_id, &["{}"]),
    )
    .await;
    log.finish(run, RunStatus::Interrupted, vec![question])
        .await;
}

/// Use distinct message IDs when multiple approvals are pending at once.
pub async fn waits(log: &Log, run_id: &str, agent: &str, call_id: &str) {
    let run = log.start(run_id, agent).await;
    request_delete(
        log,
        run,
        &format!("m-{call_id}"),
        approval(call_id, "delete_file"),
    )
    .await;
}

/// A client tool call ready for the run to finish and wait for the client.
pub async fn start_client_call(log: &Log) -> (Running, NewQuestion) {
    log.person("u1", "pick a date", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    let (message, new) = calling("m1", "", "c5", "pick_date", "{}", RunsOn::Client);
    log.step(
        &mut run,
        vec![message],
        vec![new],
        &call("c5", "pick_date", "m1", &["{}"]),
    )
    .await;
    let question = NewQuestion {
        question_id: "c5".into(),
        kind: QuestionKind::ClientTool,
        gates_call: false,
        ..approval("c5", "pick_date")
    };
    (run, question)
}

pub async fn client_call(log: &Log) {
    let (run, question) = start_client_call(log).await;
    log.finish(run, RunStatus::Succeeded, vec![question]).await;
}

/// Run r1 of `planner` posts card q2; `finish` says whether r1 ends.
pub async fn card(log: &Log, finish: bool) -> Option<Running> {
    log.person("u1", "plan my week", "user:1").await;
    let mut run = log.start("r1", "planner").await;
    log.post_card(&mut run, "q2", "Which day?", &["Mon", "Tue"])
        .await;
    if finish {
        log.finish(run, RunStatus::Succeeded, vec![]).await;
        None
    } else {
        Some(run)
    }
}

/// J2's log: an earlier run r0 left the state {n: 0} and the activity plan-0; r1 wrote step 1
/// (reasoning, an answer with a call, its result); a person spoke mid-run; step 2's reasoning
/// and answer ended on the wire, its call is half way through, the step is not written; an
/// activity was created and patched, plan-0 was patched, the state changed twice.
pub async fn closed_but_not_stored(log: &Log) -> Running {
    log.person("u0", "plan", "user:1").await;
    let mut r0 = log.start("r0", "assistant").await;
    let plan0 = object(json!({ "steps": 5 }));
    log.emit(
        &mut r0,
        &[
            RunEvent::Activity {
                message: "plan-0".into(),
                kind: "plan".into(),
                content: plan0.clone(),
            },
            RunEvent::State {
                state: json!({ "n": 0 }),
                previous: None,
            },
        ],
    )
    .await;
    log.step(
        &mut r0,
        vec![Message::activity("plan", plan0.clone()).id("plan-0")],
        vec![],
        &[],
    )
    .await;
    log.finish_with(r0, RunStatus::Succeeded, vec![], |mut finish| {
        finish.state = Some(json!({ "n": 0 }));
        finish.activities = vec![("plan-0".into(), plan0.clone())];
        finish
    })
    .await;

    log.person("u1", "find x", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    let mut step1 = reasoning("th1", &["think"]);
    step1.extend(text("m6", &["Searching."]));
    step1.extend(call("c6", "search", "m6", &[r#"{"q":"x"}"#]));
    log.emit(&mut run, &step1).await;
    let (m6, c6) = calling(
        "m6",
        "Searching.",
        "c6",
        "search",
        r#"{"q":"x"}"#,
        RunsOn::Server,
    );
    log.step(
        &mut run,
        vec![Message::reasoning("think").id("th1"), m6],
        vec![c6],
        &[],
    )
    .await;
    log.result(&mut run, "c6", "res-6", "3 results").await;
    log.emit(
        &mut run,
        &[RunEvent::State {
            state: json!({ "n": 1 }),
            previous: Some(json!({ "n": 0 })),
        }],
    )
    .await;
    log.person("u9", "and tomorrow?", "user:2").await;
    let mut step2 = vec![
        RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: object(json!({ "steps": 1 })),
        },
        RunEvent::ActivityPatch {
            message: "plan-1".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "replace", "path": "/steps", "value": 2 })],
        },
        RunEvent::State {
            state: json!({ "n": 2 }),
            previous: Some(json!({ "n": 1 })),
        },
        RunEvent::ActivityPatch {
            message: "plan-0".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "replace", "path": "/steps", "value": 6 })],
        },
    ];
    step2.extend(reasoning("th2", &["now search again"]));
    step2.extend(text("m7", &["Let me look again."]));
    step2.extend([
        RunEvent::ToolCallStarted {
            call: "c7".into(),
            name: "search".into(),
            parent: Some("m7".into()),
        },
        RunEvent::ToolCallArgs {
            call: "c7".into(),
            delta: r#"{"q":"#.into(),
        },
    ]);
    log.emit(&mut run, &step2).await;
    run
}

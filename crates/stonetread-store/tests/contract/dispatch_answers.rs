//! A posted question and a blocking question in one dispatch step.
use stonetread_core::{
    Answer, DispatchPlan, DispatchStatus, NewQuestion, RunRecord, RunStatus, ThreadInput,
    ToolCallStatus,
};

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, answer_message, answering, approval, ask_user, ending_on,
    finish, input, none, posted, queued, queued_runs, quiet, result, run, said, start, thread,
};

async fn post(h: &Harness, blocking: Option<NewQuestion>) -> RunRecord {
    post_in(h, blocking, DispatchPlan::start(AGENT)).await
}

async fn post_in(h: &Harness, blocking: Option<NewQuestion>, plan: DispatchPlan) -> RunRecord {
    let first = h
        .store
        .record_dispatch(&"t".into(), said("m", "start").author(KIM), plan, &quiet)
        .await
        .unwrap()
        .queued
        .unwrap();
    let mut writer = start(h, "t", first.run_id.as_str()).await;
    let mut calls = vec!["ask"];
    if blocking.is_some() {
        calls.push("block");
    }
    writer.call(&*h.store, "step", &calls).await;
    let mut question = posted("ask", 1);
    question.result = Some(result(
        "ask",
        &[ToolCallStatus::Pending],
        ToolCallStatus::Succeeded,
    ));
    writer.post(&*h.store, question).await;
    let end = blocking.map_or_else(|| finish(RunStatus::Succeeded), |q| ending_on(vec![q]));
    writer.finish(&*h.store, end).await.run
}

fn reply() -> ThreadInput {
    let mut input = input("t", KIM);
    input
        .messages
        .push(answer_message("reply", "ask:q1", "yes"));
    input
}

async fn send(h: &Harness, input: ThreadInput) -> RunRecord {
    let mut continued = h.store.record_input(input, &quiet).await.unwrap().continued;
    assert_eq!(continued.len(), 1);
    continued.remove(0)
}

async fn status(h: &Harness) -> DispatchStatus {
    h.store
        .dispatch_snapshot(&"t".into(), &"m".into())
        .await
        .unwrap()
        .status
}

/// C1/C3: the first reply reserves the carrier but cannot start it before approval.
pub async fn reader_waits_for_approval_and_leaves_the_ordinary_queue_alone(h: &Harness) {
    let first = post(h, Some(approval("block"))).await;
    let ordinary = queued(h, "t", "other", AGENT, Some(KIM)).await;
    let reader = send(h, reply()).await;
    assert_eq!(reader.request.dispatch_id, first.request.dispatch_id);
    assert_eq!(reader.continues, Some(first.run_id));
    assert_eq!(status(h).await, DispatchStatus::WaitingInput);
    none(&h.store.startable_runs(4).await.unwrap());
    let carrier = send(h, answering("t", KIM, vec![Answer::approve("block")])).await;
    assert_eq!(carrier.run_id, reader.run_id);
    assert_eq!(run(h, "t", "other").await, ordinary);
    assert_eq!(queued_runs(h, "t").await.len(), 2);
}

/// C3: a reply after approval reuses the already ready carrier.
pub async fn approval_before_reply_keeps_one_carrier(h: &Harness) {
    post(h, Some(approval("block"))).await;
    let carrier = send(h, answering("t", KIM, vec![Answer::approve("block")])).await;
    assert_eq!(send(h, reply()).await, carrier);
    assert_eq!(queued_runs(h, "t").await, [carrier]);
}

/// C1/C3: both answers in the same transaction yield a single handle.
pub async fn approval_with_reply_keeps_one_carrier(h: &Harness) {
    post(h, Some(approval("block"))).await;
    let mut both = reply();
    both.answers.push(Answer::approve("block"));
    let carrier = send(h, both).await;
    assert_eq!(carrier.request.dispatch_id, Some("m".into()));
    assert_eq!(queued_runs(h, "t").await, [carrier]);
}

/// X2: a non-gating expiry releases the carrier already owed for an unread reply.
pub async fn expiry_releases_the_reserved_reader(h: &Harness) {
    let mut blocking = ask_user("block");
    blocking.expires_in = Some(CLIENT_TOOL_TIMEOUT);
    post(h, Some(blocking)).await;
    let reader = send(h, reply()).await;
    h.advance(CLIENT_TOOL_TIMEOUT + std::time::Duration::from_secs(1));
    h.store
        .expire_question(&thread("t"), &"block".into(), CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.store.startable_runs(4).await.unwrap(), [reader.run_ref()]);
    start(h, "t", reader.run_id.as_str()).await;
    assert_eq!(status(h).await, DispatchStatus::Running);
}

/// C3: a completed plan stays terminal when the answer arrives late.
pub async fn late_reply_stays_outside_the_finished_dispatch(h: &Harness) {
    let first = post(h, None).await;
    let reader = send(h, reply()).await;
    assert!(reader.request.dispatch_id.is_none());
    assert_eq!(reader.continues, Some(first.run_id));
    assert_eq!(status(h).await, DispatchStatus::Succeeded);
}

/// C3: when the first question is answered after another interruption, its reader must
/// continue the run that owns the current approval.
pub async fn earlier_question_joins_the_current_waiter(h: &Harness) {
    post(h, Some(approval("block"))).await;
    let second = send(h, answering("t", KIM, vec![Answer::approve("block")])).await;
    let mut writer = start(h, "t", second.run_id.as_str()).await;
    writer.call(&*h.store, "step-2", &["next"]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("next")]))
        .await;

    let reader = send(h, reply()).await;
    assert_eq!(reader.continues, Some(second.run_id));
    none(&h.store.startable_runs(4).await.unwrap());
    let third = send(h, answering("t", KIM, vec![Answer::approve("next")])).await;
    assert_eq!(third.run_id, reader.run_id);
    assert_eq!(queued_runs(h, "t").await, [third]);
}

/// C3: both the first and an intermediate run can have outstanding replies once
/// a third interruption is resolved and its carrier is ready.
pub async fn earlier_questions_join_a_ready_carrier_across_interruptions(h: &Harness) {
    post(h, Some(approval("block"))).await;
    let second = send(h, answering("t", KIM, vec![Answer::approve("block")])).await;
    let mut writer = start(h, "t", second.run_id.as_str()).await;
    writer.call(&*h.store, "step-2", &["ask2", "second"]).await;
    writer.post(&*h.store, posted("ask2", 1)).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("second")]))
        .await;
    let third = send(h, answering("t", KIM, vec![Answer::approve("second")])).await;
    let mut writer = start(h, "t", third.run_id.as_str()).await;
    writer.call(&*h.store, "step-3", &["third"]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("third")]))
        .await;
    let fourth = send(h, answering("t", KIM, vec![Answer::approve("third")])).await;

    assert_eq!(send(h, reply()).await, fourth);
    let mut later = input("t", KIM);
    later
        .messages
        .push(answer_message("reply2", "ask2:q1", "yes"));
    assert_eq!(send(h, later).await, fourth);
    assert_eq!(queued_runs(h, "t").await, [fourth]);
}

/// C3: a repeat of an agent starts a new step with its own chain of carriers.
pub async fn previous_step_reply_stays_separate_when_the_agent_repeats(h: &Harness) {
    let plan = DispatchPlan::start(AGENT).then_on_success(AGENT);
    let first = post_in(h, None, plan).await;
    let second = queued_runs(h, "t").await.remove(0);
    let mut writer = start(h, "t", second.run_id.as_str()).await;
    writer.call(&*h.store, "step-2", &["later"]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("later")]))
        .await;
    let carrier = send(h, answering("t", KIM, vec![Answer::approve("later")])).await;
    let reader = send(h, reply()).await;
    assert!(reader.request.dispatch_id.is_none());
    assert_eq!(reader.continues, Some(first.run_id));
    assert_eq!(carrier.continues, Some(second.run_id));
    assert_eq!(queued_runs(h, "t").await.len(), 2);
}

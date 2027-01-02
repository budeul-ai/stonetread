//! P1, B1 to B3, S1 to S7, Q1, M1 to M3, F1 to F5: the writes of a running run.

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    AllowedBy, Answer, ErrorCode, Fenced, Message, ModelCallFinish, ModelCallPurpose,
    ModelCallStart, NewCompaction, NewGrant, QuestionKind, QuestionStatus, RunFinish, RunStatus,
    RunTotals, RunsOn, ThreadId, ToolCallStart, ToolCallStarted, ToolCallStatus, ToolCallUpdate,
    Usage,
};
use time::Duration as TimeDelta;

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEE, OBSERVER_HOLD, OTHER_AGENT, Recorder, Writer, agent,
    answer_message, answering, approval, by_approval, by_gate, call_of, calls_query, client_tool,
    draft, ended_on, ending_on, events, finish, input, messages, new_run, none, posted,
    posted_and_finished, question_of, questions, queued, quiet, result, retry, run, running, said,
    snapshot, start, step_with_calls, thread,
};

use ToolCallStatus::{
    AwaitingApproval, AwaitingClient, Denied, Pending, Running, Succeeded, Unknown,
};

/// A run of `AGENT` for `KIM` in t-1 that has read the request's message and made `call-1`.
async fn with_call(h: &Harness) -> Writer {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages.push(said("m-1", "메일 보내 줘"));
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = start(h, "t-1", "r-1").await;
    writer.prepare(&*h.store, Vec::new()).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    writer
}

/// P1: `prepare_run` stores the snapshot and the model, and the first boundary is the
/// thread's last message, hidden messages included.
pub async fn p1_prepare_run_stores_the_snapshot_model_and_first_boundary(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages = vec![said("m-1", "하나"), said("m-2", "둘")];
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = start(h, "t-1", "r-1").await;
    let prepared = writer.prepare(&*h.store, vec![said("h-1", "맥락")]).await;

    assert_eq!(prepared.input_through_seq, 3);
    assert_eq!(prepared.hidden_stored, ["h-1"]);
    let record = run(h, "t-1", "r-1").await;
    assert_eq!(record.model.as_deref(), Some("qwen3.7-plus"));
    assert_eq!(record.agent_snapshot, Some(snapshot(AGENT)));
    assert_eq!(record.input_through_seq, 3);
}

/// P1, K4: hidden messages are not shown, are read by the run's agent only, and are stored
/// once for that agent. Check group 6 (hidden messages per agent).
pub async fn p1_hidden_messages_are_hidden_and_for_the_runs_agent_only(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.prepare(&*h.store, vec![said("h-1", "맥락")]).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let mut again = running(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    let prepared = again.prepare(&*h.store, vec![said("h-1", "다시")]).await;

    none(&prepared.hidden_stored);
    let kept = messages(h, "t-1").await;
    assert_eq!(kept.len(), 1);
    assert!(!kept[0].visible);
    assert_eq!(kept[0].for_agent, Some(agent(AGENT)));
    assert_eq!(kept[0].content, "맥락");
    assert_eq!(kept[0].run_id, Some("r-1".into()));
}

/// P1: a run reads, at its start, the answers its agent got that no run read, for questions
/// asked by a run of the same requester.
pub async fn p1_prepare_run_reads_the_agents_unread_answers(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    let mut sent = input("t-1", KIM);
    sent.messages
        .push(answer_message("m-a", "call-1:q1", "스테이징부터"));
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();
    let reader = outcome.continued[0].run_id.clone();
    let mut writer = start(h, "t-1", reader.as_str()).await;
    let prepared = writer.prepare(&*h.store, Vec::new()).await;

    assert_eq!(prepared.answers_read, ["call-1:q1"]);
    assert_eq!(
        question_of(h, "t-1", "call-1:q1").await.read_by,
        Some(reader)
    );
}

/// P1: an answer to a question asked for another requester is not read.
pub async fn p1_answers_asked_for_another_requester_are_not_read(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    let mut sent = input("t-1", KIM);
    sent.messages
        .push(answer_message("m-a", "call-1:q1", "스테이징부터"));
    h.store.record_input(sent, &quiet).await.unwrap();
    let mut writer = start(h, "t-1", "r-2").await;
    let prepared = writer.prepare(&*h.store, Vec::new()).await;

    none(&prepared.answers_read);
    assert_eq!(question_of(h, "t-1", "call-1:q1").await.read_by, None);
}

/// Another agent's run (r-1 of `researcher`, for KIM) posted a question that does not wait and
/// finished.
async fn another_agents_question(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", OTHER_AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-r-1", &["call-1"]).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
}

/// KIM answers that question.
async fn answer_it(h: &Harness) {
    let mut sent = input("t-1", KIM);
    sent.messages
        .push(answer_message("m-a", "call-1:q1", "스테이징부터"));
    h.store.record_input(sent, &quiet).await.unwrap();
}

/// P1: another agent's answers are not read, even with the same requester.
pub async fn p1_another_agents_answers_are_not_read(h: &Harness) {
    another_agents_question(h).await;
    answer_it(h).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    let mut writer = start(h, "t-1", "r-2").await;
    let prepared = writer.prepare(&*h.store, Vec::new()).await;

    none(&prepared.answers_read);
    assert_eq!(question_of(h, "t-1", "call-1:q1").await.read_by, None);
}

/// B2: another agent's answer is no input for this run's step.
pub async fn b2_another_agents_answer_is_no_input(h: &Harness) {
    another_agents_question(h).await;
    let mut writer = running(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    writer.prepare(&*h.store, Vec::new()).await;
    let boundary = run(h, "t-1", "r-2").await.input_through_seq;
    answer_it(h).await;
    let step = writer.begin_step(&*h.store, 1, true).await;

    none(&step.answers_read);
    assert_eq!(run(h, "t-1", "r-2").await.input_through_seq, boundary);
    assert_eq!(question_of(h, "t-1", "call-1:q1").await.read_by, None);
}

/// F3: a finishing run queues no reader for another agent's answer.
pub async fn f3_a_finish_queues_no_reader_for_another_agents_answer(h: &Harness) {
    another_agents_question(h).await;
    let mut writer = running(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    answer_it(h).await;
    let finished = writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;

    none(&finished.queued);
}

/// B1: every step stores its model call, with the run's boundary as it is after the call.
/// Check group 15 (model call's boundary).
pub async fn b1_every_step_stores_its_model_call_with_the_boundary_after_the_call(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages.push(said("m-1", "하나"));
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = start(h, "t-1", "r-1").await;
    writer.prepare(&*h.store, Vec::new()).await;
    let first = writer.begin_step(&*h.store, 1, true).await;
    let mut more = new_run("t-1", "r-2", AGENT, Some(KIM));
    more.messages.push(said("m-2", "둘"));
    h.store.request_run(more, &quiet).await.unwrap();
    let second = writer.begin_step(&*h.store, 2, true).await;

    let calls = h.store.model_calls(&writer.run).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].id, first.model_call_id);
    assert_eq!(calls[1].id, second.model_call_id);
    assert_eq!((calls[0].step, calls[0].input_through_seq), (1, Some(1)));
    assert_eq!((calls[1].step, calls[1].input_through_seq), (2, Some(2)));
    assert_eq!(calls[0].purpose, ModelCallPurpose::Step);
    assert_eq!(calls[0].attempt, 1);
    assert_eq!(calls[0].provider, "qwen");
    assert!(!calls[0].usage_estimated);
}

/// B2: without input for this run the boundary stays, though the thread has new messages.
pub async fn b2_without_input_the_boundary_stays(h: &Harness) {
    let mut writer = with_call(h).await;
    let mut other = new_run("t-1", "r-2", OTHER_AGENT, Some(LEE));
    other.messages.push(said("m-2", "다른 사람의 말"));
    h.store.request_run(other, &quiet).await.unwrap();
    let step = writer.begin_step(&*h.store, 2, true).await;

    assert_eq!(step.input_through_seq, 1);
    assert!(step.merged.is_empty() && step.answers_read.is_empty());
    assert_eq!(run(h, "t-1", "r-1").await.input_through_seq, 1);
}

/// B2: an answer to a question the run posted is read at its next step: the boundary rises
/// and the answer is marked read. Check group 12 (a question that does not wait).
pub async fn b2_an_answer_to_a_posted_question_is_read_at_the_next_step(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    let mut sent = input("t-1", KIM);
    sent.messages
        .push(answer_message("m-a", "call-1:q1", "스테이징부터"));
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();
    assert_eq!(outcome.continued.len(), 1);
    assert_eq!(outcome.continued[0].run_id, writer.run.run_id);
    let step = writer.begin_step(&*h.store, 2, false).await;

    let last = h
        .store
        .thread(&thread("t-1"))
        .await
        .unwrap()
        .unwrap()
        .last_message_seq;
    assert_eq!(step.input_through_seq, last);
    assert_eq!(step.answers_read, ["call-1:q1"]);
    assert_eq!(
        question_of(h, "t-1", "call-1:q1").await.read_by,
        Some("r-1".into())
    );
}

/// B2: a queued run of the same agent and requester is merged into the running run at the
/// start of a step. Check group 13 (merged run).
pub async fn b2_a_queued_run_of_the_same_requester_is_merged(h: &Harness) {
    let mut first = new_run("t-1", "r-1", AGENT, Some(KIM));
    first.messages.push(said("m-1", "첫 글").author(KIM));
    h.store.request_run(first, &quiet).await.unwrap();
    let mut writer = start(h, "t-1", "r-1").await;
    writer.prepare(&*h.store, Vec::new()).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    assert!(run(h, "t-1", "r-1").await.request.source.is_some());
    let mut more = new_run("t-1", "r-2", AGENT, Some(KIM));
    more.messages.push(said("m-2", "하나 더"));
    h.store.request_run(more, &quiet).await.unwrap();
    let step = writer.begin_step(&*h.store, 2, true).await;

    assert!(run(h, "t-1", "r-1").await.request.source.is_none());
    assert_eq!(step.merged, ["r-2"]);
    let merged = run(h, "t-1", "r-2").await;
    assert_eq!(merged.status, RunStatus::Merged);
    assert_eq!(merged.merged_into, Some("r-1".into()));
    assert!(merged.finished_at.is_some());
    let last = h
        .store
        .thread(&thread("t-1"))
        .await
        .unwrap()
        .unwrap()
        .last_message_seq;
    assert_eq!(step.input_through_seq, last);
}

/// B2: matching instance bindings can merge, but a later turn cannot
/// inherit the active run's delegate when it didn't select that delegate.
pub async fn b2_merge_checks_the_running_and_queued_bindings(h: &Harness) {
    for (scope, same) in [("matching", true), ("removed", false)] {
        let mut first = new_run(scope, "r-1", AGENT, Some(KIM));
        if same {
            first.request.agent_instance = Some("my-assistant".into());
        }
        first
            .request
            .delegate_instances
            .insert(OTHER_AGENT.into(), "my-researcher".into());
        let mut next = new_run(scope, "r-2", AGENT, Some(KIM));
        if same {
            next.request = first.request.clone();
        }
        first.messages.push(said("m-1", "first").author(KIM));
        next.messages.push(said("m-2", "next").author(KIM));
        h.store.request_run(first, &quiet).await.unwrap();
        let mut writer = start(h, scope, "r-1").await;
        writer.prepare(&*h.store, Vec::new()).await;
        h.store.request_run(next, &quiet).await.unwrap();
        let step = writer.begin_step(&*h.store, 1, true).await;
        let active = run(h, scope, "r-1").await;
        let queued = run(h, scope, "r-2").await;
        if same {
            assert_eq!(step.merged, ["r-2"]);
            assert_eq!(queued.status, RunStatus::Merged);
            assert_eq!(active.input_through_seq, 2);
            assert!(active.request.source.is_none());
        } else {
            none(&step.merged);
            assert_eq!(queued.status, RunStatus::Queued);
            assert_eq!(active.input_through_seq, 1);
            assert!(active.request.source.is_some());
        }
    }
}

/// B2: runs that were to start after the merged run now start after the running one.
pub async fn b2_runs_that_waited_for_the_merged_run_wait_for_the_running_one(h: &Harness) {
    let mut writer = with_call(h).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    let mut follows = new_run("t-1", "w-1", OTHER_AGENT, Some(KIM));
    follows.starts_after = Some("r-2".into());
    h.store.request_run(follows, &quiet).await.unwrap();
    writer.begin_step(&*h.store, 2, true).await;

    assert_eq!(run(h, "t-1", "w-1").await.starts_after, Some("r-1".into()));
}

/// B2: without `merge_queued` nothing is merged.
pub async fn b2_nothing_is_merged_unless_asked(h: &Harness) {
    let mut writer = with_call(h).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    let step = writer.begin_step(&*h.store, 2, false).await;

    none(&step.merged);
    assert_eq!(step.input_through_seq, 1);
    assert_eq!(run(h, "t-1", "r-2").await.status, RunStatus::Queued);
}

/// B2: a queued run with `starts_after` is not merged.
pub async fn b2_a_queued_run_with_starts_after_is_not_merged(h: &Harness) {
    let mut writer = with_call(h).await;
    queued(h, "t-1", "x-1", OTHER_AGENT, Some(KIM)).await;
    let mut ordered = new_run("t-1", "r-2", AGENT, Some(KIM));
    ordered.starts_after = Some("x-1".into());
    h.store.request_run(ordered, &quiet).await.unwrap();
    let step = writer.begin_step(&*h.store, 2, true).await;

    none(&step.merged);
    assert_eq!(run(h, "t-1", "r-2").await.status, RunStatus::Queued);
}

/// B2: a queued run with picked skills is not merged.
pub async fn b2_a_queued_run_with_picked_skills_is_not_merged(h: &Harness) {
    let mut writer = with_call(h).await;
    let mut picked = new_run("t-1", "r-2", AGENT, Some(KIM));
    picked.request.skills = vec!["deploy".into()];
    h.store.request_run(picked, &quiet).await.unwrap();
    let step = writer.begin_step(&*h.store, 2, true).await;

    none(&step.merged);
    assert_eq!(run(h, "t-1", "r-2").await.status, RunStatus::Queued);
}

/// B3: a queued run of another requester, or of another agent, is never merged. Check group
/// 13 (merged run).
pub async fn b3_a_queued_run_of_another_requester_or_agent_is_never_merged(h: &Harness) {
    let mut writer = with_call(h).await;
    queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    queued(h, "t-1", "r-3", OTHER_AGENT, Some(KIM)).await;
    let step = writer.begin_step(&*h.store, 2, true).await;

    none(&step.merged);
    assert_eq!(run(h, "t-1", "r-2").await.status, RunStatus::Queued);
    assert_eq!(run(h, "t-1", "r-3").await.status, RunStatus::Queued);
}

/// B3: after a merge the same person can queue again. Check group 13 (merged run).
pub async fn b3_after_a_merge_the_same_person_can_queue_again(h: &Harness) {
    let mut writer = with_call(h).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    writer.begin_step(&*h.store, 2, true).await;
    let again = h
        .store
        .request_run(new_run("t-1", "r-3", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert_eq!(again.how, stonetread_core::RequestOutcome::Queued);
}

/// S1: `write_step` stores the messages with the run's id, the calls (`pending`, in order,
/// keys as given), the events and the model call's usage.
pub async fn s1_write_step_stores_messages_calls_events_and_usage(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let model_call_id = writer.begin_step(&*h.store, 1, false).await.model_call_id;
    let usage = Usage::new(21, 5);
    let mut step = step_with_calls("a-1", &["call-1", "call-2"], RunsOn::Server);
    step.messages
        .insert(0, Message::reasoning("생각").id("think-1"));
    step.events.push(draft("TOOL_CALL_END"));
    step.model_call = Some(ModelCallFinish {
        id: model_call_id,
        usage,
        usage_estimated: false,
        detail: Some(json!({ "finish": "tool_calls" })),
    });
    let written = writer.write_step(&*h.store, step).await;

    assert_eq!(written.message_seqs, vec![1, 2]);
    let range = written.events.unwrap();
    assert_eq!((range.first_seq, range.last_seq), (2, 3));
    let kept = messages(h, "t-1").await;
    assert!(
        kept.iter()
            .all(|message| message.run_id == Some("r-1".into()))
    );
    let ids: Vec<&str> = kept[1]
        .tool_calls
        .iter()
        .map(|call| call.id.as_str())
        .collect();
    assert_eq!(ids, vec!["call-1", "call-2"]);
    let calls = h
        .store
        .tool_calls(&stonetread_core::ToolCallQuery::new("t-1"))
        .await
        .unwrap();
    let rows: Vec<(&str, u16, u64, ToolCallStatus)> = calls
        .iter()
        .map(|call| {
            (
                call.tool_call_id.as_str(),
                call.ordinal,
                call.message_seq,
                call.status,
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![("call-1", 0, 2, Pending), ("call-2", 1, 2, Pending)]
    );
    assert!(calls.iter().all(|call| call.run_id == "r-1"));
    let model_calls = h.store.model_calls(&writer.run).await.unwrap();
    assert_eq!(model_calls[0].usage, usage);
    assert!(model_calls[0].finished_at.is_some());
}

/// S1: a step that cannot be written stores nothing of itself.
pub async fn s1_a_step_that_fails_stores_nothing(h: &Harness) {
    let mut writer = with_call(h).await;
    let messages_before = messages(h, "t-1").await.len();
    let events_before = events(h, "t-1").await.len();
    let mut step = step_with_calls("a-2", &["call-1"], RunsOn::Server);
    step.events.push(draft("TOOL_CALL_END"));
    let refused = h
        .store
        .write_step(&writer.run, writer.fence, step)
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(messages(h, "t-1").await.len(), messages_before);
    assert_eq!(events(h, "t-1").await.len(), events_before);
    assert_eq!(run(h, "t-1", "r-1").await.write_seq, writer.fence.write_seq);
    writer.flush(&*h.store, vec![draft("CUSTOM")]).await;
}

/// S2: a pending call starts when the gates let it through, and the start is recorded.
pub async fn s2_a_pending_call_starts_when_a_gate_let_it_through(h: &Harness) {
    let mut writer = with_call(h).await;
    let started = writer.start_calls(&*h.store, vec![by_gate("call-1")]).await;

    assert_eq!(started, vec![ToolCallStarted::Started]);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, Running);
    assert_eq!(call.allowed_by, Some(AllowedBy::Gate));
    assert!(call.started_at.is_some());
}

/// S2, A3: an approved call moves to running once, recording how it was allowed and on which
/// account. Check group 18 (answer, grant and call status together).
pub async fn s2_an_approved_call_starts_once(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let answered = h
        .store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    let carrier = answered.continued[0].run_id.clone();
    let mut writer = start(h, "t-1", carrier.as_str()).await;
    let first = ToolCallStart {
        account: Some("jiyoung@example.com".into()),
        ..by_approval("call-1")
    };
    let started = writer.start_calls(&*h.store, vec![first.clone()]).await;
    let again = writer.start_calls(&*h.store, vec![first]).await;

    assert_eq!(started, vec![ToolCallStarted::Started]);
    assert_eq!(again, vec![ToolCallStarted::WrongStatus(Running)]);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.allowed_by, Some(AllowedBy::Approval));
    assert_eq!(call.account.as_deref(), Some("jiyoung@example.com"));
}

/// S2: a call in a status it cannot start from is left alone.
pub async fn s2_a_call_in_another_status_is_left_alone(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.call(&*h.store, "a-2", &["call-2"]).await;
    writer
        .update_calls(&*h.store, vec![result("call-2", &[Pending], Succeeded)])
        .await;
    let started = writer
        .start_calls(&*h.store, vec![by_approval("call-1"), by_gate("call-2")])
        .await;

    assert_eq!(
        started,
        vec![
            ToolCallStarted::WrongStatus(Pending),
            ToolCallStarted::WrongStatus(Succeeded)
        ]
    );
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Pending);
    assert_eq!(call_of(h, "t-1", "call-1").await.allowed_by, None);
}

fn by_grant(call: &str, grant: stonetread_core::GrantId) -> ToolCallStart {
    ToolCallStart {
        allowed_by: AllowedBy::Grant,
        grant_id: Some(grant),
        ..by_gate(call)
    }
}

/// A live grant ID cannot authorize dispatch against a different owner or destination.
pub async fn s3_rechecks_the_entire_destination(h: &Harness) {
    use stonetread_core::{ToolConnection, ToolTarget};
    let mut writer = with_call(h).await;
    let target = ToolTarget::new("doors", "east").unwrap();
    let owner = stonetread_core::Author::new(KIM);
    let conn = ToolConnection::new("key-1", owner.clone()).unwrap();
    let grant = h
        .store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(KIM)
                .target(&target)
                .with_connection(&conn),
        )
        .await
        .unwrap();
    let expected = ToolCallStart {
        account: Some(conn.id().to_owned()),
        account_owner: Some(owner),
        target: Some(target),
        ..by_grant("call-1", grant.id)
    };
    let wrong = vec![
        ToolCallStart {
            account: None,
            ..expected.clone()
        },
        ToolCallStart {
            account_owner: None,
            ..expected.clone()
        },
        ToolCallStart {
            target: None,
            ..expected.clone()
        },
        ToolCallStart {
            target: Some(ToolTarget::new("doors", "west").unwrap()),
            ..expected.clone()
        },
    ];
    for call in wrong {
        assert_eq!(
            writer.start_calls(&*h.store, vec![call]).await,
            [ToolCallStarted::GrantGone]
        );
    }
    assert_eq!(
        writer.start_calls(&*h.store, vec![expected]).await,
        [ToolCallStarted::Started]
    );
}

/// S3: a call let through by a live remembered approval starts and records it; nobody is
/// asked. Check group 22 (a call let through by a grant).
pub async fn s3_a_call_let_through_by_a_live_grant_starts_and_records_it(h: &Harness) {
    let mut writer = with_call(h).await;
    let grant = h
        .store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(KIM),
        )
        .await
        .unwrap();
    let started = writer
        .start_calls(&*h.store, vec![by_grant("call-1", grant.id)])
        .await;

    assert_eq!(started, vec![ToolCallStarted::Started]);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.allowed_by, Some(AllowedBy::Grant));
    assert_eq!(call.grant_id, Some(grant.id));
    none(&questions(h, "t-1").await);
}

/// S3: a revoked or expired remembered approval lets nothing through. Check group 22 (a call
/// let through by a grant).
pub async fn s3_a_revoked_or_expired_grant_is_gone(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.call(&*h.store, "a-2", &["call-2"]).await;
    let revoked = h
        .store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(KIM),
        )
        .await
        .unwrap();
    assert!(h.store.revoke_grant(revoked.id, &KIM.into()).await.unwrap());
    let expiring = h
        .store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .any_requester()
                .every_thread()
                .granted_by(KIM)
                .expires_in(Duration::from_secs(1)),
        )
        .await
        .unwrap();
    h.advance(Duration::from_secs(2));
    let started = writer
        .start_calls(
            &*h.store,
            vec![
                by_grant("call-1", revoked.id),
                by_grant("call-2", expiring.id),
            ],
        )
        .await;

    assert_eq!(
        started,
        vec![ToolCallStarted::GrantGone, ToolCallStarted::GrantGone]
    );
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Pending);
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Pending);
}

/// S4: a call whose result is unknown is run again once; the second time is `RetryUsed`.
/// Check group 26 (unknown result, one retry).
pub async fn s4_a_call_is_run_again_once(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.start_calls(&*h.store, vec![by_gate("call-1")]).await;
    let lost = |status| ToolCallUpdate {
        result: None,
        ..result("call-1", &[Running], status)
    };
    writer.update_calls(&*h.store, vec![lost(Unknown)]).await;
    let again = ToolCallStart {
        retry: true,
        ..by_gate("call-1")
    };
    let first = writer.start_calls(&*h.store, vec![again.clone()]).await;
    assert_eq!(first, vec![ToolCallStarted::Started]);
    assert_eq!(call_of(h, "t-1", "call-1").await.retries, 1);
    writer.update_calls(&*h.store, vec![lost(Unknown)]).await;
    let second = writer.start_calls(&*h.store, vec![again]).await;

    assert_eq!(second, vec![ToolCallStarted::RetryUsed]);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!((call.status, call.retries), (Unknown, 1));
}

/// S4: a retry start clears the call's error (this attempt gives its own); a refused retry
/// start (`RetryUsed`, `GrantGone`, a wrong status) leaves the error as it was.
pub async fn s4_a_retry_start_clears_the_calls_error(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.call(&*h.store, "a-2", &["call-2", "call-3"]).await;
    writer
        .start_calls(&*h.store, vec![by_gate("call-1"), by_gate("call-2")])
        .await;
    let lost = |call: &str, why: &str| ToolCallUpdate {
        result: None,
        error: Some(why.to_owned()),
        ..result(call, &[Running], Unknown)
    };
    writer
        .update_calls(
            &*h.store,
            vec![lost("call-1", "응답이 없었다"), lost("call-2", "끊겼다")],
        )
        .await;
    let error_of = async |call: &str| call_of(h, "t-1", call).await.error;
    let again = |call: &str| ToolCallStart {
        retry: true,
        ..by_gate(call)
    };

    assert_eq!(
        writer.start_calls(&*h.store, vec![again("call-1")]).await,
        vec![ToolCallStarted::Started]
    );
    assert_eq!(error_of("call-1").await, None);
    writer
        .update_calls(&*h.store, vec![lost("call-1", "또 응답이 없었다")])
        .await;
    assert_eq!(
        writer.start_calls(&*h.store, vec![again("call-1")]).await,
        vec![ToolCallStarted::RetryUsed]
    );
    assert_eq!(
        error_of("call-1").await.as_deref(),
        Some("또 응답이 없었다")
    );

    let revoked = h
        .store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(KIM),
        )
        .await
        .unwrap();
    assert!(h.store.revoke_grant(revoked.id, &KIM.into()).await.unwrap());
    let by_a_revoked_grant = ToolCallStart {
        retry: true,
        ..by_grant("call-2", revoked.id)
    };
    assert_eq!(
        writer
            .start_calls(&*h.store, vec![by_a_revoked_grant])
            .await,
        vec![ToolCallStarted::GrantGone]
    );
    assert_eq!(error_of("call-2").await.as_deref(), Some("끊겼다"));

    let failed = ToolCallUpdate {
        error: Some("실패".into()),
        ..result("call-3", &[Pending], ToolCallStatus::Failed)
    };
    writer.update_calls(&*h.store, vec![failed]).await;
    assert_eq!(
        writer.start_calls(&*h.store, vec![again("call-3")]).await,
        vec![ToolCallStarted::WrongStatus(ToolCallStatus::Failed)]
    );
    assert_eq!(error_of("call-3").await.as_deref(), Some("실패"));
}

/// S5: a call changes only from a status it was expected to be in.
pub async fn s5_a_call_changes_only_from_an_expected_status(h: &Harness) {
    let mut writer = with_call(h).await;
    let changed = writer
        .update_calls(
            &*h.store,
            vec![
                result("call-1", &[Running], Succeeded),
                result("call-1", &[Pending], Succeeded),
            ],
        )
        .await;

    assert_eq!(changed, vec![false, true]);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, Succeeded);
    assert!(call.finished_at.is_some());
}

/// S5: a result is stored as a tool message only if the call has none yet.
pub async fn s5_a_result_is_stored_once(h: &Harness) {
    let mut writer = with_call(h).await;
    writer
        .update_calls(&*h.store, vec![result("call-1", &[Pending], Succeeded)])
        .await;
    let first = call_of(h, "t-1", "call-1").await.result_seq.unwrap();
    let mut second = result("call-1", &[Succeeded], Succeeded);
    second.result = Some(Message::tool("call-1", "또").id("result-again"));
    assert_eq!(
        writer.update_calls(&*h.store, vec![second]).await,
        vec![true]
    );

    assert_eq!(call_of(h, "t-1", "call-1").await.result_seq, Some(first));
    let tool_messages: Vec<_> = messages(h, "t-1")
        .await
        .into_iter()
        .filter(|message| message.role == stonetread_core::Role::Tool)
        .collect();
    assert_eq!(tool_messages.len(), 1);
    assert_eq!(tool_messages[0].seq, first);
    assert_eq!(tool_messages[0].tool_call_id, Some("call-1".into()));
}

/// S5: how a call came to run, on its result's tool message (`allowed_by`, `approved_by`),
/// reads back as written, from `messages()` and from `conversation()`; a result without them
/// reads back with both `None`.
pub async fn s5_a_results_allowed_by_and_approved_by_read_back(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.call(&*h.store, "a-2", &["call-2"]).await;
    let approver = stonetread_core::Author::new("user:1").name("민수");
    let mut by_approval = result("call-1", &[Pending], Succeeded);
    by_approval.result = Some(
        Message::tool("call-1", "보냈다")
            .id("result-call-1")
            .allowed_by(AllowedBy::Approval)
            .approved_by(approver.clone()),
    );
    let plain = result("call-2", &[Pending], Succeeded);
    writer
        .update_calls(&*h.store, vec![by_approval, plain])
        .await;

    // `Author`'s `==` compares ids only: the display name is compared on its own.
    let read = |messages: Vec<stonetread_core::StoredMessage>| {
        let of = |id: &str| {
            messages
                .iter()
                .find(|message| message.id == id)
                .map(|message| {
                    (
                        message.allowed_by,
                        message.approved_by.as_ref().map(|author| {
                            (
                                author.id().to_owned(),
                                author.display_name().map(str::to_owned),
                            )
                        }),
                    )
                })
        };
        (of("result-call-1"), of("result-call-2"))
    };
    let expected = (
        Some((
            Some(AllowedBy::Approval),
            Some((approver.id().to_owned(), Some("민수".to_owned()))),
        )),
        Some((None, None)),
    );
    assert_eq!(read(messages(h, "t-1").await), expected);
    let conversation = h.store.conversation(&thread("t-1")).await.unwrap();
    assert_eq!(read(conversation.messages), expected);
}

/// S5: a result whose message id the thread already has, for a call without a result, is
/// `INVALID_ARGUMENT` (unlike K4), and nothing is written: a call never becomes final without
/// its result.
pub async fn s5_a_result_with_an_id_the_thread_has_is_refused(h: &Harness) {
    let writer = with_call(h).await;
    let mut taken = result("call-1", &[Pending], Succeeded);
    taken.result = Some(Message::tool("call-1", "끝").id("m-1"));
    let refused = h
        .store
        .update_tool_calls(
            &writer.run,
            writer.fence,
            vec![taken],
            vec![draft("CUSTOM")],
        )
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!((call.status, call.result_seq), (Pending, None));
    assert_eq!(run(h, "t-1", "r-1").await.write_seq, writer.fence.write_seq);
    assert!(
        events(h, "t-1")
            .await
            .iter()
            .all(|event| event.event_type != "CUSTOM")
    );
}

/// S5: a call a gate refused is `denied`, with the reason, and nobody was asked. Check group
/// 17 (a call a gate refused).
pub async fn s5_a_call_a_gate_refused_is_denied_without_a_question(h: &Harness) {
    let mut writer = with_call(h).await;
    let denied = ToolCallUpdate {
        error: Some("메일을 보낼 권한이 없다".into()),
        ..result("call-1", &[Pending], Denied)
    };
    writer.update_calls(&*h.store, vec![denied]).await;

    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, Denied);
    assert_eq!(call.error.as_deref(), Some("메일을 보낼 권한이 없다"));
    none(&questions(h, "t-1").await);
}

/// S5: a call of an earlier run of the thread can be updated.
pub async fn s5_a_call_of_an_earlier_run_can_be_updated(h: &Harness) {
    let mut first = with_call(h).await;
    first.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let mut later = running(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    let changed = later
        .update_calls(&*h.store, vec![result("call-1", &[Pending], Succeeded)])
        .await;
    assert_eq!(changed, vec![true]);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Succeeded);
}

/// S6: the account is written by the first write that carries it and never changed after.
pub async fn s6_the_account_is_written_once(h: &Harness) {
    let mut writer = with_call(h).await;
    let gated = ToolCallUpdate {
        account: Some("jiyoung@example.com".into()),
        result: None,
        ..result("call-1", &[Pending], Pending)
    };
    writer.update_calls(&*h.store, vec![gated]).await;
    let other = ToolCallStart {
        account: Some("team@example.com".into()),
        ..by_gate("call-1")
    };
    writer.start_calls(&*h.store, vec![other]).await;
    let later = ToolCallUpdate {
        account: Some("team@example.com".into()),
        ..result("call-1", &[Running], Succeeded)
    };
    assert_eq!(writer.update_calls(&*h.store, vec![later]).await, [true]);
    assert_eq!(
        call_of(h, "t-1", "call-1").await.account.as_deref(),
        Some("jiyoung@example.com")
    );
}

/// S7: `allowed_by` of an update is written when the call has none and never changed after.
pub async fn s7_allowed_by_is_written_once(h: &Harness) {
    let mut writer = with_call(h).await;
    let gated = ToolCallUpdate {
        allowed_by: Some(AllowedBy::Gate),
        result: None,
        ..result("call-1", &[Pending], AwaitingClient)
    };
    writer.update_calls(&*h.store, vec![gated]).await;
    let other = ToolCallUpdate {
        allowed_by: Some(AllowedBy::Approval),
        ..result("call-1", &[AwaitingClient], Succeeded)
    };
    writer.update_calls(&*h.store, vec![other]).await;
    assert_eq!(
        call_of(h, "t-1", "call-1").await.allowed_by,
        Some(AllowedBy::Gate)
    );
}

/// Q1: `post_question` stores the question (pending, not blocking), its card and the events.
/// Check group 12 (a question that does not wait).
pub async fn q1_post_question_stores_the_question_its_card_and_events(h: &Harness) {
    let mut writer = with_call(h).await;
    let events_before = events(h, "t-1").await.len();
    let posted_id = writer.post(&*h.store, posted("call-1", 1)).await;

    assert_eq!(posted_id.id, "call-1:q1");
    let question = question_of(h, "t-1", "call-1:q1").await;
    assert_eq!(question.status, QuestionStatus::Pending);
    assert!(!question.blocking);
    assert_eq!(question.kind, QuestionKind::Input);
    assert_eq!(question.run_id, "r-1");
    assert_eq!(question.agent, agent(AGENT));
    assert_eq!(question.tool_call_id, Some("call-1".into()));
    let card = messages(h, "t-1")
        .await
        .into_iter()
        .find(|message| message.id == "card-call-1:q1")
        .unwrap();
    assert_eq!(card.activity.as_ref().unwrap().kind, "stonetread.question");
    assert_eq!(card.run_id, Some("r-1".into()));
    let log = events(h, "t-1").await;
    assert_eq!(log.len(), events_before + 1);
    assert_eq!(log.last().unwrap().run_id, Some("r-1".into()));
}

/// Q1: posting a question id that exists does not write the question or the card again; the
/// rest still applies.
pub async fn q1_asking_again_with_the_same_id_writes_the_question_once(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    let events_before = events(h, "t-1").await.len();
    writer.post(&*h.store, posted("call-1", 1)).await;

    assert_eq!(questions(h, "t-1").await.len(), 1);
    let cards = messages(h, "t-1")
        .await
        .into_iter()
        .filter(|message| message.id == "card-call-1:q1")
        .count();
    assert_eq!(cards, 1);
    assert_eq!(events(h, "t-1").await.len(), events_before + 1);
}

/// Q1: with `result`, the "asked" tool result is written in the same transaction.
pub async fn q1_the_asked_result_is_written_with_the_question(h: &Harness) {
    let mut writer = with_call(h).await;
    let mut asked = posted("call-1", 1);
    asked.result = Some(result("call-1", &[Pending], Succeeded));
    writer.post(&*h.store, asked).await;

    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, Succeeded);
    assert!(call.result_seq.is_some());
    assert_eq!(questions(h, "t-1").await.len(), 1);
}

fn compaction(agent: &str, through_seq: u64, summary: &str) -> NewCompaction {
    NewCompaction {
        agent: agent.into(),
        through_seq,
        summary: summary.into(),
        detail: json!({ "strategy": "summary" }),
        model_call: None,
    }
}

async fn save(h: &Harness, writer: &mut Writer, saved: NewCompaction) {
    let out = h
        .store
        .save_compaction(&writer.run, writer.fence, saved)
        .await
        .unwrap();
    assert_eq!(out, Fenced::Applied(()));
    writer.fence = writer.fence.next();
}

/// M1: one summary per thread, agent and range; the same three again changes nothing. Check
/// group 10 (compaction per agent).
pub async fn m1_one_summary_per_thread_agent_and_range(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    save(h, &mut writer, compaction(AGENT, 10, "처음")).await;
    save(h, &mut writer, compaction(AGENT, 10, "다시")).await;
    let kept = h
        .store
        .latest_compaction(&thread("t-1"), &agent(AGENT))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((kept.through_seq, kept.summary.as_str()), (10, "처음"));
    assert_eq!(kept.run_id, Some("r-1".into()));
    save(h, &mut writer, compaction(AGENT, 20, "더")).await;
    let latest = h
        .store
        .latest_compaction(&thread("t-1"), &agent(AGENT))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.through_seq, 20);
}

/// M1: two agents may each have a summary of the same range. Check group 10 (compaction per
/// agent).
pub async fn m1_two_agents_may_summarize_the_same_range(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    save(h, &mut writer, compaction(AGENT, 10, "assistant가 본 요약")).await;
    save(
        h,
        &mut writer,
        compaction(OTHER_AGENT, 10, "researcher가 본 요약"),
    )
    .await;
    for (key, summary) in [
        (AGENT, "assistant가 본 요약"),
        (OTHER_AGENT, "researcher가 본 요약"),
    ] {
        let kept = h
            .store
            .latest_compaction(&thread("t-1"), &agent(key))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.summary, summary);
    }
}

/// M2: `start_model_call` stores a row for a request that is not a step's: the run's attempt,
/// the purpose, step, provider and model, and no boundary and no end yet.
pub async fn m2_start_model_call_stores_a_row_without_a_boundary(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let before = h.store.now().await.unwrap();
    let start = ModelCallStart {
        purpose: ModelCallPurpose::Compaction,
        ..super::build::model_call(3)
    };
    let id = h
        .store
        .start_model_call(&writer.run, writer.fence, start)
        .await
        .unwrap()
        .applied()
        .unwrap();
    writer.fence = writer.fence.next();

    let rows = h.store.model_calls(&writer.run).await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.id, id);
    assert_eq!(
        (row.attempt, row.step, row.purpose),
        (1, 3, ModelCallPurpose::Compaction)
    );
    assert_eq!(
        (row.provider.as_str(), row.model.as_str()),
        ("qwen", "qwen3.7-plus")
    );
    assert_eq!(row.input_through_seq, None);
    assert_eq!(row.finished_at, None);
    assert!(row.created_at >= before);
}

/// M3: `finish_model_call` writes the usage on the run's own row; `save_compaction` finishes
/// its row the same way, with the summary.
pub async fn m3_finishing_a_model_call_writes_its_usage(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut other = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    let start = |purpose| ModelCallStart {
        purpose,
        ..super::build::model_call(1)
    };
    let mut started = Vec::new();
    for purpose in [
        ModelCallPurpose::RunSummary,
        ModelCallPurpose::Compaction,
        ModelCallPurpose::RunSummary,
    ] {
        let id = h
            .store
            .start_model_call(&writer.run, writer.fence, start(purpose))
            .await
            .unwrap()
            .applied()
            .unwrap();
        writer.fence = writer.fence.next();
        started.push(id);
    }
    let usage = Usage::new(300, 40);
    let finish_of = |id| ModelCallFinish {
        id,
        usage,
        usage_estimated: true,
        detail: Some(json!({ "finish": "stop" })),
    };
    let finished = h
        .store
        .finish_model_call(&writer.run, writer.fence, finish_of(started[0]))
        .await
        .unwrap();
    writer.fence = writer.fence.next();
    assert_eq!(finished, Fenced::Applied(()));
    let saved = NewCompaction {
        model_call: Some(finish_of(started[1])),
        ..compaction(AGENT, 5, "요약")
    };
    save(h, &mut writer, saved).await;
    // Another run naming the writer's third row: applied, and the row is left alone.
    let not_its_own = h
        .store
        .finish_model_call(&other.run, other.fence, finish_of(started[2]))
        .await
        .unwrap();
    other.fence = other.fence.next();
    assert_eq!(not_its_own, Fenced::Applied(()));

    let rows = h.store.model_calls(&writer.run).await.unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows[..2] {
        assert_eq!(row.usage, usage);
        assert!(row.usage_estimated);
        assert!(row.finished_at.is_some());
    }
    assert_eq!(rows[2].id, started[2]);
    assert_eq!(rows[2].finished_at, None);
    assert_eq!(rows[2].usage, Usage::default());
    none(&h.store.model_calls(&other.run).await.unwrap());
}

/// M1, M3: a summary saved again with its model call does not write the summary again, and
/// still finishes that model call's row.
pub async fn m1_a_summary_saved_again_still_finishes_its_model_call(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    save(h, &mut writer, compaction(AGENT, 10, "처음")).await;
    let start = ModelCallStart {
        purpose: ModelCallPurpose::Compaction,
        ..super::build::model_call(1)
    };
    let id = h
        .store
        .start_model_call(&writer.run, writer.fence, start)
        .await
        .unwrap()
        .applied()
        .unwrap();
    writer.fence = writer.fence.next();
    let usage = Usage::new(300, 40);
    let again = NewCompaction {
        model_call: Some(ModelCallFinish {
            id,
            usage,
            usage_estimated: false,
            detail: None,
        }),
        ..compaction(AGENT, 10, "다시")
    };
    save(h, &mut writer, again).await;

    let kept = h
        .store
        .latest_compaction(&thread("t-1"), &agent(AGENT))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.summary, "처음");
    let rows = h.store.model_calls(&writer.run).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].usage, usage);
    assert!(rows[0].finished_at.is_some());
}

/// F1: a failed run keeps its error, code and message.
pub async fn f1_a_failed_runs_error_is_kept(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let done = RunFinish {
        error: Some(stonetread_core::Error::new(
            ErrorCode::ModelFailed,
            "provider down",
        )),
        ..finish(RunStatus::Failed)
    };
    writer.finish(&*h.store, done).await;

    let kept = run(h, "t-1", "r-1").await;
    assert_eq!(kept.status, RunStatus::Failed);
    let error = kept.error.unwrap();
    assert_eq!(
        (error.code(), error.message()),
        (ErrorCode::ModelFailed, "provider down")
    );
}

/// F1: finishing writes everything at once and frees the thread. Check group 8 (finishing).
pub async fn f1_finish_writes_everything_and_frees_the_thread(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    let model_call_id = writer.begin_step(&*h.store, 2, false).await.model_call_id;
    let mut card_content = serde_json::Map::new();
    card_content.insert("status".into(), json!("expired"));
    let mut cut = Message::assistant("쓰다 만").id("a-2");
    cut.incomplete = true;
    let usage = Usage::new(21, 5);
    let done = stonetread_core::RunFinish {
        events: vec![draft("TEXT_MESSAGE_END")],
        messages: vec![cut],
        tool_call_updates: vec![result("call-1", &[Pending], Succeeded)],
        summary: Some(("1+1=3이야".into(), "알겠습니다".into())),
        totals: RunTotals { steps: 2, usage },
        model_call: Some(ModelCallFinish {
            id: model_call_id,
            usage,
            usage_estimated: true,
            detail: None,
        }),
        state: Some(json!({ "step": 2 })),
        activities: vec![("card-call-1:q1".into(), card_content.clone())],
        observers: vec!["feed".into(), "memory".into()],
        ..finish(RunStatus::Succeeded)
    };
    let finished = writer.finish(&*h.store, done).await;

    let record = run(h, "t-1", "r-1").await;
    assert_eq!(finished.run, record);
    assert_eq!(record.status, RunStatus::Succeeded);
    assert!(record.finished_at.is_some());
    assert_eq!(
        (record.lease_owner.as_deref(), record.lease_until),
        (None, None)
    );
    assert_eq!(record.summary.as_ref().unwrap().response, "알겠습니다");
    assert_eq!(record.totals, Some(RunTotals { steps: 2, usage }));
    let log = events(h, "t-1").await;
    let last = log.last().unwrap();
    assert_eq!(last.event_type, "RUN_FINISHED");
    assert_eq!(log[log.len() - 2].event_type, "TEXT_MESSAGE_END");
    assert_eq!(record.last_event_seq, Some(last.seq));
    assert_eq!(finished.events.first_seq, record.first_event_seq.unwrap());
    assert_eq!(finished.events.last_seq, last.seq);
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(head.running_run, None);
    assert_eq!(head.state, Some(json!({ "step": 2 })));
    let kept = messages(h, "t-1").await;
    assert!(
        kept.iter()
            .any(|message| message.id == "a-2" && message.incomplete)
    );
    let card = kept
        .iter()
        .find(|message| message.id == "card-call-1:q1")
        .unwrap();
    assert_eq!(card.activity.as_ref().unwrap().content, card_content);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Succeeded);
    assert!(h.store.model_calls(&writer.run).await.unwrap()[0].usage_estimated);
    assert_eq!(h.store.undelivered_observers().await.unwrap(), 2);
    none(&h.store.due_observers(10).await.unwrap());
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));
    let mut due: Vec<String> = h
        .store
        .due_observers(10)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.observer)
        .collect();
    due.sort();
    assert_eq!(due, vec!["feed".to_owned(), "memory".to_owned()]);
}

/// F1: the terminal plan sees the run still in progress and the interrupts it ends on, and
/// its events are the run's last.
pub async fn f1_the_terminal_plan_sees_the_runs_new_interrupts(h: &Harness) {
    let writer = with_call(h).await;
    let recorder = Recorder::default();
    let plan = recorder.terminal();
    let out = h
        .store
        .finish_run(
            &writer.run,
            writer.fence,
            ending_on(vec![approval("call-1")]),
            &plan,
        )
        .await
        .unwrap();

    assert!(out.is_applied());
    let moment = recorder.moment();
    assert_eq!(moment.finished_status, Some(RunStatus::Interrupted));
    assert_eq!(moment.running_run, Some("r-1".into()));
    let ids: Vec<&str> = moment
        .open_interrupts
        .iter()
        .map(|q| q.id.as_str())
        .collect();
    assert_eq!(ids, vec!["call-1"]);
    none(&moment.news);
    assert_eq!(
        events(h, "t-1").await.last().unwrap().run_id,
        Some("r-1".into())
    );
}

/// F1: an `Interrupted` finish of a run whose stop was asked for is written as `Cancelled`:
/// its questions are not stored, the calls they name that wait (`pending`, `unknown`) are
/// cancelled, no error or summary is written, and the rest is written as given. The plan's
/// `finished_status` and `RunFinished::run` show `Cancelled`.
pub async fn f1_an_interrupted_finish_of_a_run_asked_to_stop_is_written_cancelled(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.call(&*h.store, "a-2", &["call-2", "call-3"]).await;
    writer.start_calls(&*h.store, vec![by_gate("call-3")]).await;
    let lost = ToolCallUpdate {
        result: None,
        ..result(
            "call-3",
            &[ToolCallStatus::Running],
            ToolCallStatus::Unknown,
        )
    };
    writer.update_calls(&*h.store, vec![lost]).await;
    h.store
        .cancel(
            stonetread_core::CancelTarget::Run(writer.run.clone()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    let recorder = Recorder::default();
    let plan = recorder.terminal();
    let asked = RunFinish {
        events: vec![draft("TEXT_MESSAGE_END")],
        messages: vec![Message::assistant("확인해 주세요").id("a-3")],
        error: Some(stonetread_core::Error::store("not written")),
        summary: Some(("물음".into(), "답".into())),
        ..ending_on(vec![approval("call-1"), retry("call-3")])
    };
    assert_eq!(asked.status, RunStatus::Interrupted);
    let out = h
        .store
        .finish_run(&writer.run, writer.fence, asked, &plan)
        .await
        .unwrap();

    let Fenced::Applied(finished) = out else {
        panic!("not applied: {out:?}");
    };
    assert_eq!(finished.run.status, RunStatus::Cancelled);
    assert_eq!(
        recorder.moment().finished_status,
        Some(RunStatus::Cancelled)
    );
    none(&recorder.moment().open_interrupts);
    let stored = run(h, "t-1", "r-1").await;
    assert_eq!(stored.status, RunStatus::Cancelled);
    assert_eq!(stored.error, None);
    assert_eq!(stored.summary, None);
    assert!(stored.finished_at.is_some());
    none(&questions(h, "t-1").await);
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(
        call_of(h, "t-1", "call-2").await.status,
        ToolCallStatus::Pending
    );
    assert_eq!(
        call_of(h, "t-1", "call-3").await.status,
        ToolCallStatus::Cancelled
    );
    assert!(messages(h, "t-1").await.iter().any(|m| m.id == "a-3"));
    assert!(
        events(h, "t-1")
            .await
            .iter()
            .any(|e| e.event_type == "TEXT_MESSAGE_END")
    );
}

/// F1: any other finish of a run asked to stop is written as given: `Succeeded` keeps its
/// summary, `Failed` its error; and an `Interrupted` finish of a run nobody stopped keeps its
/// questions.
pub async fn f1_any_other_finish_of_a_run_asked_to_stop_is_written_as_given(h: &Harness) {
    for (scope, status) in [("t-1", RunStatus::Succeeded), ("t-2", RunStatus::Failed)] {
        let writer = running(h, scope, "r-1", AGENT, Some(KIM)).await;
        h.store
            .cancel(
                stonetread_core::CancelTarget::Run(writer.run.clone()),
                CLIENT_TOOL_TIMEOUT,
                &quiet,
            )
            .await
            .unwrap();
        let recorder = Recorder::default();
        let plan = recorder.terminal();
        let done = RunFinish {
            error: (status == RunStatus::Failed).then(|| stonetread_core::Error::store("boom")),
            summary: (status == RunStatus::Succeeded).then(|| ("물음".into(), "답".into())),
            ..finish(status)
        };
        let out = h
            .store
            .finish_run(&writer.run, writer.fence, done, &plan)
            .await
            .unwrap();
        assert!(out.is_applied(), "{scope}");
        assert_eq!(recorder.moment().finished_status, Some(status));
        let stored = run(h, scope, "r-1").await;
        assert_eq!(stored.status, status);
        assert_eq!(stored.summary.is_some(), status == RunStatus::Succeeded);
        assert_eq!(stored.error.is_some(), status == RunStatus::Failed);
    }
    ended_on(h, "t-3", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    assert_eq!(run(h, "t-3", "r-1").await.status, RunStatus::Interrupted);
    assert_eq!(questions(h, "t-3").await.len(), 1);
}

/// F1, F2: a finish that cannot be written writes nothing: a second question with the same
/// id refuses the whole finish.
pub async fn f1_a_finish_that_fails_writes_nothing(h: &Harness) {
    let mut writer = with_call(h).await;
    let before = run(h, "t-1", "r-1").await;
    let events_before = events(h, "t-1").await.len();
    let twice = stonetread_core::RunFinish {
        events: vec![draft("TEXT_MESSAGE_END")],
        observers: vec!["feed".into()],
        ..ending_on(vec![approval("call-1"), approval("call-1")])
    };
    let refused = h
        .store
        .finish_run(
            &writer.run,
            writer.fence,
            twice,
            &super::build::run_finished,
        )
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(run(h, "t-1", "r-1").await, before);
    assert_eq!(events(h, "t-1").await.len(), events_before);
    none(&questions(h, "t-1").await);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Pending);
    assert_eq!(h.store.undelivered_observers().await.unwrap(), 0);
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(head.running_run, Some("r-1".into()));
    writer.flush(&*h.store, vec![draft("CUSTOM")]).await;
}

/// F2: a new blocking question with a call moves the call to wait: for the client, or for a
/// person (an approval, or "run it again?" for a call whose result is unknown). Check group 26
/// (unknown result, one retry).
pub async fn f2_a_blocking_question_moves_its_call_to_wait(h: &Harness) {
    let mut writer = with_call(h).await;
    writer
        .write_step(
            &*h.store,
            step_with_calls("a-2", &["call-2"], RunsOn::Client),
        )
        .await;
    writer.call(&*h.store, "a-3", &["call-3"]).await;
    writer.start_calls(&*h.store, vec![by_gate("call-3")]).await;
    let lost = ToolCallUpdate {
        result: None,
        ..result("call-3", &[Running], Unknown)
    };
    writer.update_calls(&*h.store, vec![lost]).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![
                approval("call-1"),
                client_tool("call-2"),
                retry("call-3"),
            ]),
        )
        .await;

    assert_eq!(call_of(h, "t-1", "call-1").await.status, AwaitingApproval);
    assert_eq!(call_of(h, "t-1", "call-2").await.status, AwaitingClient);
    assert_eq!(call_of(h, "t-1", "call-3").await.status, AwaitingApproval);
    let retry_question = question_of(h, "t-1", "call-3:retry").await;
    assert_eq!(retry_question.kind, QuestionKind::Retry);
    assert!(retry_question.blocking && retry_question.gates_call);
}

/// F2: a call gets at most one "run it again?": a second question with the same id fails the
/// finish that asks it. Check group 26 (unknown result, one retry).
pub async fn f2_a_second_question_with_the_same_id_fails_the_finish(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.start_calls(&*h.store, vec![by_gate("call-1")]).await;
    let lost = ToolCallUpdate {
        result: None,
        ..result("call-1", &[Running], Unknown)
    };
    writer.update_calls(&*h.store, vec![lost.clone()]).await;
    writer
        .finish(&*h.store, ending_on(vec![retry("call-1")]))
        .await;
    let answered = h
        .store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("call-1:retry")]),
            &quiet,
        )
        .await
        .unwrap();
    let carrier = answered.continued[0].run_id.clone();
    let mut again = start(h, "t-1", carrier.as_str()).await;
    let retried = ToolCallStart {
        retry: true,
        ..by_approval("call-1")
    };
    assert_eq!(
        again.start_calls(&*h.store, vec![retried]).await,
        vec![ToolCallStarted::Started]
    );
    again.update_calls(&*h.store, vec![lost]).await;
    let refused = h
        .store
        .finish_run(
            &again.run,
            again.fence,
            ending_on(vec![retry("call-1")]),
            &super::build::run_finished,
        )
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(questions(h, "t-1").await.len(), 1);
}

/// F3: an answer of this agent that no run read gets the run that reads it when the run
/// finishes.
pub async fn f3_an_unread_answer_gets_a_run_that_reads_it(h: &Harness) {
    let mut writer = with_call(h).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    let mut sent = input("t-1", KIM);
    sent.messages
        .push(answer_message("m-a", "call-1:q1", "스테이징부터"));
    h.store.record_input(sent, &quiet).await.unwrap();
    let finished = writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;

    assert_eq!(finished.queued.len(), 1);
    let reader = &finished.queued[0];
    assert_eq!(reader.status, RunStatus::Queued);
    assert_eq!(reader.continues, Some("r-1".into()));
    assert_eq!(
        reader
            .requested_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
    assert_eq!(run(h, "t-1", reader.run_id.as_str()).await, *reader);
}

/// F4: no outbox row is written for a merged run; the run that merged it gets its rows.
pub async fn f4_a_merged_run_gets_no_outbox_rows(h: &Harness) {
    let mut writer = with_call(h).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    writer.begin_step(&*h.store, 2, true).await;
    let done = stonetread_core::RunFinish {
        observers: vec!["feed".into()],
        ..finish(RunStatus::Succeeded)
    };
    writer.finish(&*h.store, done).await;
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));

    let due = h.store.due_observers(10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].run, writer.run);
}

/// F5: a client tool question gets its clock when no interrupt is pending in the thread.
pub async fn f5_a_client_tool_question_gets_its_clock_when_no_interrupt_is_pending(h: &Harness) {
    let before = h.store.now().await.unwrap();
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let after = h.store.now().await.unwrap();
    let expires_at = question_of(h, "t-1", "call-1").await.expires_at.unwrap();
    let timeout = TimeDelta::try_from(CLIENT_TOOL_TIMEOUT).unwrap();
    assert!(before + timeout <= expires_at && expires_at <= after + timeout);
}

/// F5: a transaction that makes an interrupt stops the clock of the thread's pending client
/// tool questions, and one made while an interrupt is pending has none.
pub async fn f5_a_new_interrupt_stops_the_client_tool_clock(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut other = running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    other.call(&*h.store, "a-2", &["call-2"]).await;
    other
        .write_step(
            &*h.store,
            step_with_calls("a-3", &["call-4"], RunsOn::Client),
        )
        .await;
    other
        .finish(
            &*h.store,
            ending_on(vec![approval("call-2"), client_tool("call-4")]),
        )
        .await;

    assert_eq!(question_of(h, "t-1", "call-1").await.expires_at, None);
    assert_eq!(question_of(h, "t-1", "call-4").await.expires_at, None);
}

/// S1: tool calls without an assistant message to belong to are `INVALID_ARGUMENT`, and
/// nothing is written.
pub async fn s1_tool_calls_without_their_assistant_message_are_invalid(h: &Harness) {
    let writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut step = step_with_calls("a-1", &["call-1"], RunsOn::Server);
    step.messages = vec![Message::reasoning("생각").id("think-1")];
    let refused = h
        .store
        .write_step(&writer.run, writer.fence, step)
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    none(&messages(h, "t-1").await);
    none(
        &h.store
            .tool_calls(&stonetread_core::ToolCallQuery::new("t-1"))
            .await
            .unwrap(),
    );
    assert_eq!(run(h, "t-1", "r-1").await.write_seq, writer.fence.write_seq);
}

/// S1: tool calls on an assistant message already stored (K4) are `INVALID_ARGUMENT`, and
/// nothing of the step is written.
pub async fn s1_tool_calls_on_an_assistant_message_already_stored_are_invalid(h: &Harness) {
    let mut writer = with_call(h).await;
    let messages_before = messages(h, "t-1").await.len();
    let events_before = events(h, "t-1").await.len();
    let mut step = step_with_calls("a-1", &["call-2"], RunsOn::Server);
    step.messages.insert(0, said("u-2", "하나 더"));
    let refused = h
        .store
        .write_step(&writer.run, writer.fence, step)
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(messages(h, "t-1").await.len(), messages_before);
    assert_eq!(events(h, "t-1").await.len(), events_before);
    assert_eq!(
        h.store
            .tool_calls(&calls_query("t-1", &["call-2"]))
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(run(h, "t-1", "r-1").await.write_seq, writer.fence.write_seq);
    // A step on that message without calls is K4's skip.
    writer
        .write_step(&*h.store, step_with_calls("a-1", &[], RunsOn::Server))
        .await;
}

/// S2: a call that is not in the thread fails the whole write with `TOOL_CALL_NOT_FOUND`, and
/// nothing changes.
pub async fn s2_an_unknown_call_fails_the_whole_start(h: &Harness) {
    let writer = with_call(h).await;
    let refused = h
        .store
        .start_tool_calls(
            &writer.run,
            writer.fence,
            vec![by_gate("call-1"), by_gate("call-404")],
        )
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::ToolCallNotFound);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Pending);
    assert_eq!(run(h, "t-1", "r-1").await.write_seq, writer.fence.write_seq);
}

/// Q1: a posted question is stored as not blocking, whatever the caller set.
pub async fn q1_a_posted_question_never_blocks(h: &Harness) {
    let mut writer = with_call(h).await;
    let mut asked = posted("call-1", 1);
    asked.question.blocking = true;
    writer.post(&*h.store, asked).await;

    assert!(!question_of(h, "t-1", "call-1:q1").await.blocking);
    queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    super::build::start(h, "t-1", "r-2").await;
}

/// F1: a finish with a status a run cannot end in (`queued`, `running`, `merged`) is
/// `INVALID_ARGUMENT`, and nothing is written.
pub async fn f1_a_finish_must_end_the_run(h: &Harness) {
    let writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    for status in [RunStatus::Queued, RunStatus::Running, RunStatus::Merged] {
        let refused = h
            .store
            .finish_run(
                &writer.run,
                writer.fence,
                finish(status),
                &super::build::run_finished,
            )
            .await
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{status:?}");
    }
    let record = run(h, "t-1", "r-1").await;
    assert_eq!(
        (record.status, record.write_seq),
        (RunStatus::Running, writer.fence.write_seq)
    );
}

pub async fn public_message_ids_keep_their_source_and_run(h: &Harness) {
    let mut writer = running(h, "owners", "writing", AGENT, Some(KIM)).await;
    let mut first = input("owners", KIM);
    first.messages.push(said("person", "keep"));
    h.store.record_input(first, &quiet).await.unwrap();
    let denied = h
        .store
        .write_step(
            &writer.run,
            writer.fence,
            step_with_calls("person", &[], RunsOn::Server),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code(), ErrorCode::InvalidArgument);
    assert_eq!(messages(h, "owners").await.len(), 1);
    let mut reserved = input("owners", KIM);
    reserved.messages.push(said("st-msg-first", "reserved"));
    assert_eq!(
        h.store
            .record_input(reserved, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    writer
        .write_step(
            &*h.store,
            step_with_calls("st-msg-first", &[], RunsOn::Server),
        )
        .await;
    let mut again = input("owners", KIM);
    again.messages.push(said("st-msg-first", "other source"));
    assert_eq!(
        h.store
            .record_input(again, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(messages(h, "owners").await.len(), 2);
}

//! File identity at admission, and the journal a second worker recovers.

use super::Harness;
use super::build::{
    AGENT, KIM, LEASE, OTHER_AGENT, POD_2, Recorder, answering, approval, by_gate, call_of, draft,
    ending_on, events, finish, input, messages, new_run, none, quiet, result, run, running, said,
    start, thread,
};
use stonetread_core::{
    Answer, ContentPart, DispatchPlan, ErrorCode, ExecutionScope, Fenced, FileRef, Message,
    MessageQuery, NewRun, RequestOutcome, ResponseSubmission, RunStatus, StepWrite, ToolCallStatus,
};

fn file(id: &str, revision: u32) -> FileRef {
    FileRef::new(id, revision, "관측.pdf", "application/pdf", 128).unwrap()
}

fn mixed() -> Message {
    said("m", "").author(KIM).with_parts(vec![
        ContentPart::Text("compare ".into()),
        ContentPart::File(file("a", 2)),
        ContentPart::Text("and ".into()),
        ContentPart::File(file("b", 1)),
    ])
}

fn request(id: &str, message: Message) -> NewRun {
    let mut request = new_run("room", id, AGENT, Some(KIM));
    request.messages.push(message);
    request
}

/// R2, R3, R4. A queued run can lose its unique source but never its file selection.
pub async fn each_run_id_keeps_its_ordered_files_after_absorption(h: &Harness) {
    let first = request("first", mixed());
    let other = request("other", said("n", "").author(KIM).attachment(file("c", 1)));
    let recorder = Recorder::default();
    let plan = recorder.news();
    h.store.request_run(first.clone(), &plan).await.unwrap();
    let absorbed = h.second.request_run(other.clone(), &plan).await.unwrap();
    assert_eq!(absorbed.how, RequestOutcome::Absorbed);
    assert_eq!(absorbed.run.request.file_inputs, [1, 2]);
    assert_eq!(run(h, "room", "other").await.request.file_inputs, [2]);
    let before = events(h, "room").await;
    for original in [first, other] {
        let same = h.second.request_run(original.clone(), &plan).await.unwrap();
        assert_eq!(same.how, RequestOutcome::Existing);
        none(&same.stored);
        let mut reordered = mixed();
        reordered.parts.swap(1, 3);
        for changed in [
            reordered,
            said("m", "compare and "),
            said("n", "").author(KIM).attachment(file("c", 2)),
            said("n", "").author(KIM).attachment(file("new-object", 1)),
        ] {
            let mut retry = original.clone();
            retry.messages = vec![changed];
            let error = h.second.request_run(retry, &plan).await.unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidArgument);
        }
    }
    assert_eq!(events(h, "room").await, before);
    let stored = messages(h, "room").await;
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].message, mixed());
    assert_eq!(stored[1].content, "");
}

pub async fn standalone_retries_keep_the_original_delivery_and_version(h: &Harness) {
    let mut original = request("solo", mixed());
    original.scope = ExecutionScope::standalone(&original.run_id);
    let admitted = h.store.request_run(original.clone(), &quiet).await.unwrap();
    assert_eq!(admitted.run.request.file_inputs, [1]);
    original.messages = vec![mixed().id("redelivery")];
    let retry = h
        .second
        .request_run(original.clone(), &quiet)
        .await
        .unwrap();
    assert_eq!(retry.how, RequestOutcome::Existing);
    original.messages[0].parts[1] = ContentPart::File(file("a", 3));
    let error = h.second.request_run(original, &quiet).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    let query = MessageQuery::new(&admitted.run.scope);
    assert_eq!(h.second.messages(&query).await.unwrap(), admitted.stored);
}

/// The AG-UI client posts its entire history. Only newly inserted user rows
/// can select files, even when the client retries under a different wire ID.
pub async fn history_echoes_cannot_reselect_or_replace_files(h: &Harness) {
    let post = |history: Vec<Message>| {
        let mut sent = input("room", KIM).client_tools([]);
        sent.submission = Some(ResponseSubmission {
            user_ids: history.iter().map(|m| m.id.clone()).collect(),
            ..ResponseSubmission::default()
        });
        sent.messages = history;
        sent
    };
    let second = said("n", "").attachment(file("c", 1));
    let original = post(vec![mixed(), second.clone()]);
    let first = h
        .store
        .record_response(original.clone(), AGENT.into(), "wire".into(), &quiet)
        .await
        .unwrap();
    assert_eq!(first.response_run.unwrap().request.file_inputs, [1, 2]);
    for key in ["wire", "alias"] {
        let replay = h
            .second
            .record_response(original.clone(), AGENT.into(), key.into(), &quiet)
            .await
            .unwrap();
        assert_eq!(replay.request_runs, first.request_runs);
        assert!(replay.response_run.is_none());
        let reversed = post(vec![second.clone(), mixed()]);
        let error = h
            .second
            .record_response(reversed, AGENT.into(), key.into(), &quiet)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
    }
    let mut changed = mixed();
    changed.parts.swap(1, 3);
    let fresh = said("new", "").attachment(file("new", 1));
    for prior in [changed, said("m", "compare and ")] {
        let invalid = post(vec![fresh.clone(), prior]);
        let error = h
            .second
            .record_response(invalid, AGENT.into(), "new".into(), &quiet)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert_eq!(messages(h, "room").await.len(), 2);
    }
    start(h, "room", "wire")
        .await
        .finish(&*h.store, finish(RunStatus::Succeeded))
        .await;
    let corrected = post(vec![mixed(), second, fresh]);
    let next = h
        .second
        .record_response(corrected, AGENT.into(), "new".into(), &quiet)
        .await
        .unwrap();
    assert_eq!(next.response_run.unwrap().request.file_inputs, [3]);
}

/// B2, C1. The running worker must not absorb a file selected for the next
/// turn. Approval can turn the queued request into the interrupted run's carrier.
pub async fn file_turns_wait_for_their_own_worker_and_resume_once(h: &Harness) {
    h.store
        .request_run(request("r", mixed()), &quiet)
        .await
        .unwrap();
    let mut writer = start(h, "room", "r").await;
    writer.prepare(&*h.store, vec![]).await;
    let next = request("q", said("next", "").attachment(file("c", 1)));
    h.second.request_run(next, &quiet).await.unwrap();
    let step = writer.begin_step(&*h.store, 1, true).await;
    none(&step.merged);
    assert_eq!(step.input_through_seq, 1);
    assert_eq!(run(h, "room", "q").await.request.file_inputs, [2]);
    writer.call(&*h.store, "tool", &["x", "y"]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("x"), approval("y")]))
        .await;
    for call in ["x", "y"] {
        let answer = answering("room", KIM, vec![Answer::approve(call)]);
        let accepted = h.second.record_input(answer, &quiet).await.unwrap();
        assert_eq!(accepted.continued[0].run_id, "q");
        assert_eq!(accepted.continued[0].request.file_inputs, [1, 2]);
    }
    let resumed = start(h, "room", "q").await;
    h.advance(LEASE + std::time::Duration::from_secs(1));
    let taken = h
        .second
        .take_over(&resumed.run, POD_2, LEASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(taken.request.file_inputs, [1, 2]);
}

/// S1, S5, W2. Read a committed result from another worker after losing
/// each write reply. The model input and the delivery candidate stay separate.
pub async fn model_and_tool_files_commit_once_with_their_events(h: &Harness) {
    use ToolCallStatus::{Running, Succeeded};
    let mut writer = running(h, "room", "r", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "assistant", &["export"]).await;
    writer.start_calls(&*h.store, vec![by_gate("export")]).await;
    let mut tool = Message::tool("export", "")
        .id("tool")
        .attachment(file("private", 1));
    tool.deliverables.push(file("public", 2));
    let mut update = result("export", &[Running], Succeeded);
    update.result = Some(tool.clone());
    let mut invalid = update.clone();
    invalid.result.as_mut().unwrap().tool_call_id = Some("other".into());
    let before = events(h, "room").await;
    let err = h
        .store
        .update_tool_calls(
            &writer.run,
            writer.fence,
            vec![invalid],
            vec![draft("CUSTOM")],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidArgument);
    assert_eq!(events(h, "room").await, before);
    assert!(call_of(h, "room", "export").await.result_seq.is_none());
    for (store, expected) in [
        (&h.store, Fenced::Applied(vec![true])),
        (&h.second, Fenced::AlreadyApplied),
    ] {
        let written = store
            .update_tool_calls(
                &writer.run,
                writer.fence,
                vec![update.clone()],
                vec![draft("CUSTOM")],
            )
            .await
            .unwrap();
        assert_eq!(written, expected);
    }
    let output = Message::assistant("")
        .id("image")
        .attachment(FileRef::new("plot", 3, "추이.png", "image/png", 30).unwrap());
    let step = StepWrite {
        messages: vec![output.clone()],
        events: vec![draft("CUSTOM")],
        tool_calls: vec![],
        model_call: None,
    };
    let fence = writer.fence.next();
    assert!(matches!(
        h.store
            .write_step(&writer.run, fence, step.clone())
            .await
            .unwrap(),
        Fenced::Applied(_)
    ));
    assert!(matches!(
        h.second.write_step(&writer.run, fence, step).await.unwrap(),
        Fenced::AlreadyApplied
    ));
    h.advance(LEASE + std::time::Duration::from_secs(1));
    let taken = h
        .second
        .take_over(&writer.run, POD_2, LEASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(taken.fence().attempt, writer.fence.attempt + 1);
    let replay = h.second.messages(&MessageQuery::new("room")).await.unwrap();
    assert_eq!(replay.len(), 3);
    assert_eq!(replay[1].message, tool);
    assert_eq!(replay[2].message, output);
    assert_eq!(
        call_of(h, "room", "export").await.result_seq,
        Some(replay[1].seq)
    );
    assert_eq!(events(h, "room").await.len(), before.len() + 2);
}

pub async fn invalid_input_cannot_seed_a_file_selection(h: &Harness) {
    let mut mismatch = mixed();
    mismatch.content.clear();
    let mut unsafe_ref = file("valid", 1);
    unsafe_ref.id = "https://invalid.test/?signature=PRIVATE".into();
    let mut forged = Message::tool("x", "");
    forged.deliverables.push(file("forged", 1));
    let mut sequence = request("spoof", said("m", "plain"));
    sequence.request.file_inputs = vec![1];
    for invalid in [
        sequence,
        request("spoof", forged),
        request("spoof", mismatch),
        request("spoof", mixed().question_id("reply")),
        request("spoof", said("m", "").attachment(unsafe_ref)),
    ] {
        let error = h.store.request_run(invalid, &quiet).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(!error.message().contains("PRIVATE"));
    }
    let duplicate = input("room", KIM).messages([said("m", "old"), mixed()]);
    assert_eq!(
        h.store
            .record_input(duplicate, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert!(h.second.thread(&thread("room")).await.unwrap().is_none());
}

pub async fn dispatch_steps_share_the_pinned_input(h: &Harness) {
    let room = "room".into();
    let plan = DispatchPlan::start(AGENT).then_on_success(OTHER_AGENT);
    let admitted = h
        .store
        .record_dispatch(&room, mixed(), plan.clone(), &quiet)
        .await
        .unwrap();
    let first = admitted.queued.unwrap();
    assert_eq!(first.request.file_inputs, [1]);
    assert!(
        h.second
            .record_dispatch(&room, mixed(), plan.clone(), &quiet)
            .await
            .unwrap()
            .replayed
    );
    let mut changed = mixed();
    changed.parts.swap(1, 3);
    let error = h
        .second
        .record_dispatch(&room, changed, plan, &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    start(h, "room", first.run_id.as_str())
        .await
        .finish(&*h.store, finish(RunStatus::Succeeded))
        .await;
    let queued = super::build::queued_runs(h, "room").await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].agent, OTHER_AGENT);
    assert_eq!(queued[0].request.file_inputs, [1]);
    assert_eq!(messages(h, "room").await.len(), 1);
}

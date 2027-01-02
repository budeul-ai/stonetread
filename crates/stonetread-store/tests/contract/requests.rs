//! R1 to R6: `request_run`.

use serde_json::json;
use stonetread_core::{Answer, ErrorCode, RequestOutcome, RunId, RunStatus, ThreadNews};

use super::Harness;
use super::build::{
    AGENT, KIM, LEE, OTHER_AGENT, Recorder, answering, approval, ended_on, events, finish,
    messages, new_run, none, queued, queued_runs, quiet, run, running, said, thread,
};

/// R1: a new request stores its messages and a queued run.
pub async fn r1_a_request_stores_its_messages_and_a_queued_run(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.requested_by = Some(stonetread_core::Author::new(KIM).name("Kim"));
    request.request.requested_by_name = Some("Kim".into());
    request.request.output_speed = Some(
        stonetread_core::OutputSpeed::chars_per_sec(10)
            .max_lag(std::time::Duration::from_micros(1500)),
    );
    let mut snapshot = super::build::snapshot(AGENT);
    snapshot.push_builtin_read(stonetread_core::ToolSpec::builder("screen").build());
    request.request.client_tools = Some(snapshot.tools);
    request.messages = vec![said("m-1", "안녕"), said("m-2", "회의는 몇 시지?")];
    let accepted = h.store.request_run(request.clone(), &quiet).await.unwrap();
    let replay = h.second.request_run(request, &quiet).await.unwrap();
    assert_eq!(replay.how, RequestOutcome::Existing);
    assert_eq!(accepted.run, replay.run);

    assert_eq!(accepted.how, RequestOutcome::Queued);
    assert_eq!(accepted.run.status, RunStatus::Queued);
    assert_eq!(
        accepted
            .run
            .requested_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
    assert_eq!(
        accepted.run.requested_by.as_ref().unwrap().display_name(),
        None
    );
    assert_eq!(
        accepted.run.request.requested_by_name.as_deref(),
        Some("Kim")
    );
    assert_eq!(accepted.run.attempt, 0);
    assert_eq!(accepted.run.lease_owner, None);
    let seqs: Vec<u64> = accepted.stored.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![1, 2]);
    assert_eq!(accepted.last_message_seq, 2);
    let kept = messages(h, "t-1").await;
    assert_eq!(kept.len(), 2);
    assert!(kept.iter().all(|message| message.run_id.is_none()));
    assert_eq!(run(h, "t-1", "r-1").await, accepted.run);
}

/// R2: asking again with a run id the thread has returns that run and stores nothing.
pub async fn r2_asking_again_with_an_existing_run_id_returns_that_run_and_stores_nothing(
    h: &Harness,
) {
    let mut first = new_run("t-1", "r-1", AGENT, Some(KIM));
    first.messages.push(said("m-1", "안녕").author(KIM));
    h.store.request_run(first, &quiet).await.unwrap();
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut again = new_run("t-1", "r-1", AGENT, Some(KIM));
    again.messages.push(said("m-2", "또"));
    let accepted = h.store.request_run(again, &plan).await.unwrap();

    let input = accepted.run.request.source.as_ref().expect("caller input");
    assert_eq!((input.message_id.as_str(), input.seq), ("m-1", 1));
    assert_eq!(accepted.how, RequestOutcome::Existing);
    assert_eq!(accepted.run.run_id, RunId::from("r-1"));
    none(&accepted.stored);
    assert_eq!(accepted.last_message_seq, 1);
    assert_eq!(messages(h, "t-1").await.len(), 1);
    none(&recorder.moments());
    assert_eq!(queued_runs(h, "t-1").await.len(), 1);
}

/// R3: a second request for the same thread, agent and requester is absorbed by the queued
/// run, and its messages are stored. Check group 3 (one queued run per thread, agent,
/// requester).
pub async fn r3_a_second_request_of_the_same_agent_and_requester_is_absorbed(h: &Harness) {
    let mut first = new_run("t-1", "r-1", AGENT, Some(KIM));
    first.messages.push(said("m-0", "첫 요청").author(KIM));
    let queued = h.store.request_run(first, &quiet).await.unwrap();
    assert!(queued.run.request.source.is_some());
    let mut second = new_run("t-1", "r-2", AGENT, Some(KIM));
    second.run_id_given = false;
    second.messages.push(said("m-1", "하나 더").author(KIM));
    let accepted = h.store.request_run(second, &quiet).await.unwrap();

    assert!(accepted.run.request.source.is_none());
    assert_eq!(accepted.how, RequestOutcome::Absorbed);
    assert_eq!(accepted.run.run_id, RunId::from("r-1"));
    assert_eq!(accepted.stored.len(), 1);
    let waiting = queued_runs(h, "t-1").await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].run_id, RunId::from("r-1"));
}

/// R3: the absorbed request's picked skills are added to the queued run's, without
/// duplicates.
pub async fn r3_absorbed_skills_are_added_without_duplicates(h: &Harness) {
    let mut first = new_run("t-1", "r-1", AGENT, Some(KIM));
    first.request.skills = vec!["deploy".into(), "review".into()];
    h.store.request_run(first, &quiet).await.unwrap();
    let mut second = new_run("t-1", "r-2", AGENT, Some(KIM));
    second.request.skills = vec!["review".into(), "release".into()];
    h.store.request_run(second, &quiet).await.unwrap();

    assert_eq!(
        run(h, "t-1", "r-1").await.request.skills,
        vec![
            "deploy".to_owned(),
            "review".to_owned(),
            "release".to_owned()
        ]
    );
}

/// R3: an absorbed request whose client tools are given replaces the queued run's, an empty
/// list included (the latest screen's offer wins); one that gives none leaves them.
pub async fn r3_absorbed_client_tools_replace_the_queued_runs_only_when_given(h: &Harness) {
    let tool = |name: &str| {
        stonetread_core::ToolSpec::builder(name)
            .description("a client tool")
            .parameters(json!({}))
            .build()
    };
    let absorb = async |run_id: &str, tools: Option<Vec<stonetread_core::ToolSpec>>| {
        let mut request = new_run("t-1", run_id, AGENT, Some(KIM));
        request.request.client_tools = tools;
        let accepted = h.store.request_run(request, &quiet).await.unwrap();
        assert_eq!(accepted.how, RequestOutcome::Absorbed, "{run_id}");
        assert_eq!(accepted.run, run(h, "t-1", "r-1").await);
        accepted.run.request.client_tools
    };
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;

    assert_eq!(absorb("r-2", None).await, None);
    assert_eq!(
        absorb("r-3", Some(vec![tool("camera")])).await,
        Some(vec![tool("camera")])
    );
    assert_eq!(absorb("r-4", None).await, Some(vec![tool("camera")]));
    assert_eq!(
        absorb("r-5", Some(vec![tool("location"), tool("files")])).await,
        Some(vec![tool("location"), tool("files")])
    );
    assert_eq!(absorb("r-6", Some(Vec::new())).await, Some(Vec::new()));
    assert_eq!(absorb("r-7", None).await, Some(Vec::new()));
}

/// R3: the absorbed request's `starts_after` replaces the queued run's.
pub async fn r3_an_absorbed_starts_after_replaces_the_queued_runs(h: &Harness) {
    queued(h, "t-1", "x-1", OTHER_AGENT, Some(KIM)).await;
    queued(h, "t-1", "x-2", OTHER_AGENT, Some(LEE)).await;
    let mut first = new_run("t-1", "r-1", AGENT, Some(KIM));
    first.starts_after = Some("x-1".into());
    h.store.request_run(first, &quiet).await.unwrap();
    let mut second = new_run("t-1", "r-2", AGENT, Some(KIM));
    second.starts_after = Some("x-2".into());
    let accepted = h.store.request_run(second, &quiet).await.unwrap();

    assert_eq!(accepted.run, run(h, "t-1", "r-1").await);
    assert_eq!(accepted.run.starts_after, Some("x-2".into()));
}

/// R3: an absorbed request without `starts_after` leaves the queued run's as it was.
pub async fn r3_an_absorbed_request_without_starts_after_keeps_the_queued_runs(h: &Harness) {
    queued(h, "t-1", "x-1", OTHER_AGENT, Some(KIM)).await;
    let mut first = new_run("t-1", "r-1", AGENT, Some(KIM));
    first.starts_after = Some("x-1".into());
    h.store.request_run(first, &quiet).await.unwrap();
    h.store
        .request_run(new_run("t-1", "r-2", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();

    assert_eq!(run(h, "t-1", "r-1").await.starts_after, Some("x-1".into()));
}

/// R3: when the queued run carries a stopped step on, the absorbed `starts_after` is dropped
/// (O5).
pub async fn r3_an_absorbed_starts_after_is_dropped_when_the_queued_run_carries_a_step_on(
    h: &Harness,
) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let outcome = h
        .store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    let carrier = outcome.continued[0].run_id.clone();
    queued(h, "t-1", "x-1", OTHER_AGENT, Some(KIM)).await;
    let mut later = new_run("t-1", "r-3", AGENT, Some(KIM));
    later.starts_after = Some("x-1".into());
    let accepted = h.store.request_run(later, &quiet).await.unwrap();

    assert_eq!(accepted.how, RequestOutcome::Absorbed);
    assert_eq!(accepted.run.run_id, carrier);
    let carrying = run(h, "t-1", carrier.as_str()).await;
    assert_eq!(carrying.continues, Some("r-1".into()));
    assert_eq!(carrying.starts_after, None);
}

/// R3: requests by different people queue separately. Check group 3 (one queued run per
/// thread, agent, requester).
pub async fn r3_requests_by_different_people_queue_separately(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let accepted = h
        .store
        .request_run(new_run("t-1", "r-2", AGENT, Some(LEE)), &quiet)
        .await
        .unwrap();
    assert_eq!(accepted.how, RequestOutcome::Queued);
    let other_agent = h
        .store
        .request_run(new_run("t-1", "r-3", OTHER_AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert_eq!(other_agent.how, RequestOutcome::Queued);
    assert_eq!(queued_runs(h, "t-1").await.len(), 3);
}

/// R3: "nobody" is a requester like any other: two requests nobody made are one queued run,
/// and a request someone made queues apart from them. Check group 3 (one queued run per
/// thread, agent, requester).
pub async fn r3_nobody_is_a_requester_like_any_other(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, None).await;
    let again = h
        .store
        .request_run(new_run("t-1", "r-2", AGENT, None), &quiet)
        .await
        .unwrap();
    assert_eq!(again.how, RequestOutcome::Absorbed);
    assert_eq!(again.run.run_id, RunId::from("r-1"));
    let someone = h
        .store
        .request_run(new_run("t-1", "r-3", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert_eq!(someone.how, RequestOutcome::Queued);
    assert_eq!(queued_runs(h, "t-1").await.len(), 2);
}

/// R4: an absorbed request with the application's run id leaves a `merged` row with that id,
/// pointing at the queued run; asking again with it returns that row (R2).
pub async fn r4_an_absorbed_request_with_a_given_run_id_leaves_a_merged_row(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.store
        .request_run(new_run("t-1", "r-2", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();

    let merged = run(h, "t-1", "r-2").await;
    assert_eq!(merged.status, RunStatus::Merged);
    assert_eq!(merged.merged_into, Some("r-1".into()));
    assert!(merged.finished_at.is_some());
    let again = h
        .store
        .request_run(new_run("t-1", "r-2", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert_eq!(again.how, RequestOutcome::Existing);
    assert_eq!(again.run, merged);
}

/// R4: an absorbed request whose run id the engine generated leaves no row.
pub async fn r4_an_absorbed_request_without_a_given_run_id_leaves_no_row(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut generated = new_run("t-1", "r-gen", AGENT, Some(KIM));
    generated.run_id_given = false;
    h.store.request_run(generated, &quiet).await.unwrap();

    assert_eq!(
        h.store
            .run(&super::build::run_ref("t-1", "r-gen"))
            .await
            .unwrap(),
        None
    );
}

/// R5: `starts_after` naming a run that is not in the thread is `RUN_NOT_FOUND`, and nothing
/// is stored, not even a new thread.
pub async fn r5_starts_after_an_unknown_run_is_run_not_found_and_stores_nothing(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages.push(said("m-1", "안녕"));
    request.starts_after = Some("nope".into());
    let refused = h.store.request_run(request, &quiet).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::RunNotFound);
    assert_eq!(h.store.thread(&thread("t-1")).await.unwrap(), None);
    assert_eq!(
        h.store
            .conversation(&thread("t-1"))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadNotFound
    );
    // Another process can create the same key after the rollback. The first process
    // must read that committed row, including the messages stored by the other process.
    let mut retry = new_run("t-1", "r-1", AGENT, Some(KIM));
    retry.messages.push(said("m-new", "다시 시작"));
    h.second.request_run(retry, &quiet).await.unwrap();
    let read = h.store.conversation(&thread("t-1")).await.unwrap();
    assert_eq!(read.messages.len(), 1);
    assert_eq!(read.messages[0].id, "m-new");

    queued(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    let mut request = new_run("t-2", "r-2", AGENT, Some(LEE));
    request.messages.push(said("m-1", "안녕"));
    request.starts_after = Some("nope".into());
    let refused = h.store.request_run(request, &quiet).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::RunNotFound);
    none(&messages(h, "t-2").await);
    assert_eq!(super::build::runs(h, "t-2").await.len(), 1);
}

/// R6: the messages newly stored, the visible ones only, are told through the plan in one
/// `Messages` entry.
pub async fn r6_stored_messages_are_told_through_the_plan(h: &Harness) {
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut hidden = said("m-2", "숨은 말");
    hidden.visible = false;
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages = vec![said("m-1", "안녕"), hidden];
    h.store.request_run(request, &plan).await.unwrap();

    let moment = recorder.moment();
    assert_eq!(moment.scope, thread("t-1"));
    assert_eq!(moment.running_run, None);
    assert_eq!(moment.finished_status, None);
    let [ThreadNews::Messages { messages: told }] = moment.news.as_slice() else {
        panic!("one Messages entry, got {:?}", moment.news);
    };
    let ids: Vec<&str> = told.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["m-1"]);
}

/// R6: the plan is not called when nothing visible was stored.
pub async fn r6_the_plan_is_not_called_when_nothing_visible_was_stored(h: &Harness) {
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut hidden = said("m-1", "숨은 말");
    hidden.visible = false;
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages = vec![hidden];
    h.store.request_run(request, &plan).await.unwrap();
    h.store
        .request_run(new_run("t-1", "r-2", OTHER_AGENT, Some(KIM)), &plan)
        .await
        .unwrap();

    none(&recorder.moments());
    none(&events(h, "t-1").await);
}

/// R6, A10, W5: news is written inside the run in progress, as the thread row says under its
/// lock, without touching that run's `write_seq`; after the run ends it wraps. Check group 24
/// (the thread row says which run runs).
pub async fn r6_news_goes_inside_the_run_in_progress_and_wraps_otherwise(h: &Harness) {
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut during = new_run("t-1", "r-2", OTHER_AGENT, Some(LEE));
    during.messages.push(said("m-1", "내일 회의 몇 시지?"));
    h.store.request_run(during, &plan).await.unwrap();
    assert_eq!(run(h, "t-1", "r-1").await.write_seq, writer.fence.write_seq);
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let mut after = new_run("t-1", "r-3", OTHER_AGENT, Some(KIM));
    after.messages.push(said("m-2", "그다음"));
    h.store.request_run(after, &plan).await.unwrap();

    let moments = recorder.moments();
    assert_eq!(moments[0].running_run, Some("r-1".into()));
    assert_eq!(moments[1].running_run, None);
    let log: Vec<(String, Option<RunId>)> = events(h, "t-1")
        .await
        .into_iter()
        .map(|event| (event.event_type, event.run_id))
        .collect();
    let r1 = Some(RunId::from("r-1"));
    assert_eq!(
        log,
        vec![
            ("RUN_STARTED".to_owned(), r1.clone()),
            ("CUSTOM".to_owned(), r1.clone()),
            ("RUN_FINISHED".to_owned(), r1),
            ("RUN_STARTED".to_owned(), None),
            ("RUN_FINISHED".to_owned(), None),
        ]
    );
    let finished = run(h, "t-1", "r-1").await;
    assert_eq!(
        (finished.first_event_seq, finished.last_event_seq),
        (Some(1), Some(3))
    );
}

/// R3: an absorbed request's `starts_after` that names the absorbing run itself is dropped: a
/// run never waits for itself.
pub async fn r3_a_run_never_waits_for_itself(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut again = new_run("t-1", "r-2", AGENT, Some(KIM));
    again.starts_after = Some("r-1".into());
    let accepted = h.store.request_run(again, &quiet).await.unwrap();

    assert_eq!(accepted.how, RequestOutcome::Absorbed);
    assert_eq!(run(h, "t-1", "r-1").await.starts_after, None);
}

/// R5: a `starts_after` naming a `merged` run is stored as the run it merged into, followed to
/// its end.
pub async fn r5_starts_after_a_merged_run_waits_for_the_run_it_merged_into(h: &Harness) {
    let mut writer = running(h, "t-1", "r-0", AGENT, Some(KIM)).await;
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.store
        .request_run(new_run("t-1", "r-2", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert_eq!(run(h, "t-1", "r-2").await.merged_into, Some("r-1".into()));
    writer.begin_step(&*h.store, 1, true).await;
    assert_eq!(run(h, "t-1", "r-1").await.merged_into, Some("r-0".into()));
    let mut follows = new_run("t-1", "w-1", OTHER_AGENT, Some(KIM));
    follows.starts_after = Some("r-2".into());
    let accepted = h.store.request_run(follows, &quiet).await.unwrap();

    assert_eq!(accepted.run, run(h, "t-1", "w-1").await);
    assert_eq!(accepted.run.starts_after, Some("r-0".into()));
}

/// Rollback after input insertion, and replay on another worker after a successful commit.
pub async fn atomic_response_reservation(h: &Harness) {
    let input = |id: &str| {
        stonetread_core::ThreadInput::new("t-1")
            .by(KIM)
            .messages([said(id, id)])
            .client_tools([])
    };
    let recorder = Recorder::default();
    let plan = recorder.news();
    let first = h
        .store
        .record_response(input("m1"), AGENT.into(), "reserved".into(), &plan)
        .await
        .unwrap();
    assert_eq!(first.response_run.unwrap().status, RunStatus::Queued);
    let before = events(h, "t-1").await;
    // An injected candidate-id collision fails the reservation after the new message and its
    // events have been written inside the transaction.
    let err = h
        .store
        .record_response(input("m2"), AGENT.into(), "reserved".into(), &plan)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal);
    assert_eq!(messages(h, "t-1").await.len(), 1);
    assert_eq!(events(h, "t-1").await, before);
    let replay = h
        .second
        .record_response(input("m1"), AGENT.into(), "retry".into(), &plan)
        .await
        .unwrap();
    assert!(replay.response_run.is_none());
    assert_eq!(events(h, "t-1").await, before);
    let (a, b) = tokio::join!(
        h.store
            .record_response(input("m2"), AGENT.into(), "two".into(), &plan),
        h.second
            .record_response(input("m2"), OTHER_AGENT.into(), "three".into(), &plan)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.response_run.is_some(), b.response_run.is_some());
    assert_eq!(messages(h, "t-1").await.len(), 2);
}

/// The response options and the receipt belong to the same transaction as the input.
pub async fn configured_response_replays_and_rolls_back_on_conflict(h: &Harness) {
    use super::build::runs;
    use stonetread_core::{AguiRunOptions, OutputSpeed, ResponseSubmission, ThreadInput};

    let scope = "atomic-options";
    let speed = OutputSpeed::chars_per_sec(12);
    let options = AguiRunOptions::new()
        .skills(["brief", "formal", "brief"])
        .output_speed(speed);
    let post = |message: &str, options: AguiRunOptions| {
        let mut request = ThreadInput::new(scope)
            .by(KIM)
            .messages([said(message, "Please summarize")])
            .client_tools([])
            .response_options(options);
        request.submission = Some(ResponseSubmission {
            user_ids: vec![message.into()],
            ..ResponseSubmission::default()
        });
        request
    };
    let recorder = Recorder::default();
    let plan = recorder.news();
    // The missing predecessor is checked after staging the new message.
    let invalid = post("message", options.clone().starts_after("missing"));
    let err = h
        .store
        .record_response(invalid, AGENT.into(), "wire".into(), &plan)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::RunNotFound);
    none(&messages(h, scope).await);
    none(&events(h, scope).await);
    none(&runs(h, scope).await);

    // Both workers race to submit the corrected request, including the same wire ID.
    let request = post("message", options.clone());
    let (first, second) = tokio::join!(
        h.store
            .record_response(request.clone(), AGENT.into(), "wire".into(), &plan),
        h.second
            .record_response(request, AGENT.into(), "wire".into(), &plan),
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first.response_run.is_some(), second.response_run.is_some());
    assert_eq!(first.request_runs, ["wire"]);
    assert_eq!(second.request_runs, first.request_runs);
    let reserved = run(h, scope, "wire").await;
    assert_eq!(reserved.request.skills, ["brief", "formal"]);
    assert_eq!(reserved.request.output_speed, Some(speed));
    let before = events(h, scope).await;
    for (wire, message, changed) in [
        ("wire", "message", options.clone().skill("changed")),
        (
            "alias",
            "message",
            options.clone().output_speed(OutputSpeed::Unlimited),
        ),
        ("wire", "extra", options.clone()),
    ] {
        let err = h
            .second
            .record_response(post(message, changed), AGENT.into(), wire.into(), &plan)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
    }
    let retry = h
        .store
        .record_response(
            post("message", options),
            AGENT.into(),
            "alias".into(),
            &plan,
        )
        .await
        .unwrap();
    assert_eq!(retry.request_runs, first.request_runs);
    assert!(retry.response_run.is_none());
    assert_eq!(messages(h, scope).await.len(), 1);
    assert_eq!(events(h, scope).await, before);
    assert_eq!(runs(h, scope).await, [reserved]);
}

/// A failure reserving the ordinary reply must roll back even the grant and carrier for an approval.
pub async fn atomic_mixed_response_rolls_back_approval(h: &Harness) {
    use super::build::{approval_remembering, call_of, question_of, runs};
    use stonetread_core::{GrantQuery, Remember};
    ended_on(
        h,
        "mixed",
        "asking",
        Some(KIM),
        "call",
        approval_remembering("call", "mail.send", false),
    )
    .await;
    let input = answering(
        "mixed",
        KIM,
        vec![Answer::approve("call").remember(Remember::Thread)],
    )
    .client_tools([])
    .messages([said("ordinary", "also respond")]);
    let before = (
        messages(h, "mixed").await,
        events(h, "mixed").await,
        question_of(h, "mixed", "call").await,
        call_of(h, "mixed", "call").await,
    );
    let err = h
        .store
        .record_response(
            input.clone(),
            OTHER_AGENT.into(),
            "asking".into(),
            &Recorder::default().news(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal);
    assert_eq!(
        (
            messages(h, "mixed").await,
            events(h, "mixed").await,
            question_of(h, "mixed", "call").await,
            call_of(h, "mixed", "call").await
        ),
        before
    );
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
    assert_eq!(runs(h, "mixed").await.len(), 1);
    let accepted = h
        .second
        .record_response(input, OTHER_AGENT.into(), "fresh".into(), &quiet)
        .await
        .unwrap();
    assert_eq!(accepted.input.continued.len(), 1);
    assert_eq!(accepted.response_run.unwrap().agent, OTHER_AGENT);
    assert_eq!(h.store.grants(&GrantQuery::new()).await.unwrap().len(), 1);
}

/// Absorption is an all-or-nothing edit of the queue and its accompanying input.
pub async fn absorbed_dependency_must_leave_the_queue_acyclic(h: &Harness) {
    queued(h, "t-1", "a", AGENT, Some(KIM)).await;
    let mut dependent = new_run("t-1", "b", OTHER_AGENT, Some(KIM));
    dependent.starts_after = Some("a".into());
    h.store.request_run(dependent, &quiet).await.unwrap();
    let mut update = new_run("t-1", "c", AGENT, Some(KIM));
    update.starts_after = Some("b".into());
    update.messages.push(said("new", "atomic"));
    let error = h.second.request_run(update, &quiet).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    none(&messages(h, "t-1").await);
    assert_eq!(run(h, "t-1", "a").await.starts_after, None);
    assert_eq!(run(h, "t-1", "b").await.starts_after, Some("a".into()));
}

pub async fn tracked_question_message_retries_preserve_the_original_answer(h: &Harness) {
    use super::build::{answer_message, input, posted_and_finished};
    use stonetread_core::ResponseSubmission;
    posted_and_finished(h, "reply-proof", "r", Some(KIM), "ask").await;
    let submission = |text: &str| {
        let mut req = input("reply-proof", KIM).client_tools([]);
        req.messages.push(answer_message("reply", "ask:q1", text));
        req.submission = Some(ResponseSubmission {
            user_ids: vec!["reply".into()],
            question_replies: vec![("reply".into(), "ask:q1".into(), text.into())],
            ..ResponseSubmission::default()
        });
        req
    };
    let initial = h
        .store
        .record_response(submission("morning"), AGENT.into(), "first".into(), &quiet)
        .await
        .unwrap();
    assert_eq!(initial.input.answer_messages.len(), 1);
    for id in ["first", "again"] {
        let duplicate = h
            .second
            .record_response(submission("morning"), AGENT.into(), id.into(), &quiet)
            .await
            .unwrap();
        assert_eq!(duplicate.request_runs, initial.request_runs);
        let bad = h
            .second
            .record_response(submission("evening"), AGENT.into(), id.into(), &quiet)
            .await
            .unwrap_err();
        assert_eq!(bad.code(), ErrorCode::InvalidArgument);
    }
}

/// A new message does not excuse a changed answer or client result. Reject
/// the whole POST and leave both the request ID and message ID free to retry.
pub async fn mixed_response_verifies_settled_effects_before_committing(h: &Harness) {
    use super::build::{client_tool, input, runs};
    use stonetread_core::{ClientToolResult, ResponseSubmission};

    for (scope, question) in [("answer", approval("c")), ("tool", client_tool("c"))] {
        ended_on(h, scope, "ask", Some(KIM), "c", question).await;
        let post = |changed: bool, extra: bool| {
            let mut sent = input(scope, KIM).client_tools([]);
            let mut submission = ResponseSubmission::default();
            if extra {
                sent.messages.push(said("new", "also respond"));
                submission.user_ids.push("new".into());
            }
            if scope == "answer" {
                let answer = if changed {
                    Answer::reject("c")
                } else {
                    Answer::approve("c")
                };
                sent.answers.push(answer.clone());
                submission.answers.push(answer);
            } else {
                let value = if changed { "green" } else { "blue" };
                sent.tool_results
                    .push(ClientToolResult::new("c", value).message_id("result"));
                submission
                    .tools
                    .push(("c".into(), json!(["result", value])));
                submission.last_tool = Some("c".into());
            }
            sent.submission = Some(submission);
            sent
        };
        let plan = Recorder::default();
        let news = plan.news();
        let first = h
            .store
            .record_response(
                post(false, false),
                OTHER_AGENT.into(),
                "first".into(),
                &news,
            )
            .await
            .unwrap();
        assert_eq!(first.request_runs.len(), 1);
        let before = (
            messages(h, scope).await,
            events(h, scope).await,
            runs(h, scope).await,
        );
        let changed = h
            .second
            .record_response(post(true, true), OTHER_AGENT.into(), "mixed".into(), &news)
            .await
            .unwrap_err();
        assert_eq!(changed.code(), ErrorCode::InvalidArgument);
        assert_eq!(
            (
                messages(h, scope).await,
                events(h, scope).await,
                runs(h, scope).await
            ),
            before
        );
        let corrected = h
            .second
            .record_response(post(false, true), OTHER_AGENT.into(), "mixed".into(), &news)
            .await
            .unwrap();
        assert_eq!(corrected.request_runs, ["mixed"]);
        let replay = h
            .store
            .record_response(post(false, true), OTHER_AGENT.into(), "mixed".into(), &news)
            .await
            .unwrap();
        assert_eq!(replay.request_runs, corrected.request_runs);
        assert!(replay.response_run.is_none());
    }
}

/// A generated candidate colliding with an existing run must leave the source key free.
pub async fn a_candidate_run_collision_does_not_consume_the_external_key(h: &Harness) {
    queued(h, "external", "already-used", OTHER_AGENT, Some(LEE)).await;
    let admission = |candidate: &str| stonetread_core::ExternalMessageAdmission {
        scope: thread("external"),
        agent: AGENT.into(),
        requester: KIM.into(),
        source: "channel".into(),
        request_key: "message-1".into(),
        text: "hi".into(),
        candidate_run_id: candidate.into(),
    };
    assert!(
        h.store
            .accept_external_message(admission("already-used"), &quiet)
            .await
            .is_err()
    );
    none(&messages(h, "external").await);
    assert_eq!(super::build::runs(h, "external").await.len(), 1);

    let retried = h
        .second
        .accept_external_message(admission("committed"), &quiet)
        .await
        .unwrap();
    assert!(!retried.replayed);
    assert_eq!(retried.message_seq, 1);
    assert_eq!(retried.run.run_id, "committed");
    let replay = h
        .store
        .accept_external_message(admission("unused"), &quiet)
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.run.run_id, retried.run.run_id);
    assert_eq!(messages(h, "external").await.len(), 1);
}

//! Core's limits (`stonetread_core::limits`), the same in both stores: an id beyond the id rule
//! is `INVALID_ID`, any other value beyond its bound `INVALID_ARGUMENT`, before anything is
//! written; never `STORE_FAILED`, which a caller would retry forever.

use std::time::Duration;

use serde_json::{Value, json};
use stonetread_core::limits::{MAX_JSON_DEPTH, MAX_PAYLOAD_BYTES};
use stonetread_core::{
    ErrorCode, EventBatch, EventDraft, Message, ModelCallStart, RunFinish, RunPreparation,
    RunStatus, RunsOn, StepStart,
};

use super::Harness;
use super::build::{
    AGENT, KIM, LEASE, POD_2, draft, events, finish, input, messages, model_call, new_run, quiet,
    run, run_ref, running, said, snapshot, step_with_calls,
};

/// JSON nested `depth` deep.
fn nested(depth: usize) -> Value {
    let mut value = json!(1);
    for _ in 0..depth {
        value = json!([value]);
    }
    value
}

pub async fn metadata_depth_includes_the_final_message_wrapper(h: &Harness) {
    let mut accepted = new_run("depth", "accepted", AGENT, Some(KIM));
    accepted
        .messages
        .push(said("ok", "depth 100").metadata("v", nested(98)));
    h.store.request_run(accepted, &quiet).await.unwrap();
    let mut refused = new_run("depth", "refused", AGENT, Some(KIM));
    refused
        .messages
        .push(said("too-deep", "depth 101").metadata("v", nested(99)));
    assert_eq!(
        h.store
            .request_run(refused, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(messages(h, "depth").await.len(), 1);
}

/// The plan runs after message insertion. A bad second draft rolls back the entire input.
pub async fn limits_invalid_news_rolls_back_input(h: &Harness) {
    use stonetread_core::limits::MAX_EVENT_TYPE_LEN;

    let request = || input("t-1", KIM).messages([said("m-1", "hello")]);
    let refused = h
        .store
        .record_input(request(), &|_| {
            vec![draft("CUSTOM"), draft(&"E".repeat(MAX_EVENT_TYPE_LEN + 1))]
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert!(h.store.thread(&"t-1".into()).await.unwrap().is_none());

    let event_type = "E".repeat(MAX_EVENT_TYPE_LEN);
    h.store
        .record_input(request(), &|_| vec![draft(&event_type)])
        .await
        .unwrap();
    let stored = messages(h, "t-1").await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].seq, 1);
    let written = events(h, "t-1").await;
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].seq, 1);
    assert_eq!(written[0].event_type, event_type);
}

/// A refused terminal plan must leave the previous events and write fence unchanged.
pub async fn limits_invalid_terminal_payload_rolls_back_finish(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let before = run(h, "t-1", "r-1").await;
    let initial_events = events(h, "t-1").await;
    let done = RunFinish {
        events: vec![draft("CUSTOM")],
        messages: vec![Message::assistant("done").id("a-1")],
        ..finish(RunStatus::Succeeded)
    };
    let refused = h
        .store
        .finish_run(&writer.run, writer.fence, done, &|_| {
            vec![EventDraft::new("RUN_FINISHED", nested(MAX_JSON_DEPTH + 1))]
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(run(h, "t-1", "r-1").await, before);
    assert_eq!(events(h, "t-1").await, initial_events);
    super::build::none(&messages(h, "t-1").await);

    let ended = writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    assert_eq!(ended.events.last_seq, 2);
}

/// M-3: JSON nested deeper than 100 is `INVALID_ARGUMENT` in a flush and in a step, and 100
/// deep is stored.
pub async fn limits_json_nested_deeper_than_a_hundred_is_refused(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let event = |depth| EventDraft::new("STATE_SNAPSHOT", json!({ "snapshot": nested(depth) }));
    let before = events(h, "t-1").await.len();
    let refused = h
        .store
        .flush_events(vec![EventBatch {
            run: writer.run.clone(),
            fence: writer.fence,
            events: vec![event(MAX_JSON_DEPTH)],
        }])
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let mut step = step_with_calls("a-1", &[], RunsOn::Server);
    step.events = vec![event(MAX_JSON_DEPTH)];
    let refused = h
        .store
        .write_step(&writer.run, writer.fence, step)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(events(h, "t-1").await.len(), before);

    writer
        .flush(&*h.store, vec![event(MAX_JSON_DEPTH - 1)])
        .await;
}

/// M-4: ids beyond the id rule are `INVALID_ID`: too long, not ASCII, or with a space (which
/// would otherwise name the same thread as the id without it).
pub async fn limits_ids_out_of_the_rule_are_invalid_ids(h: &Harness) {
    h.store
        .request_run(new_run("t-3", "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    let long = "t".repeat(129);
    for (thread, requester) in [
        (long.as_str(), KIM),
        ("t-4", "사용자"),
        ("t-3 ", KIM),
        ("t 3", KIM),
    ] {
        let refused = h
            .store
            .request_run(new_run(thread, "r-2", AGENT, Some(requester)), &quiet)
            .await
            .unwrap_err();
        assert_eq!(
            refused.code(),
            ErrorCode::InvalidId,
            "{thread:?} {requester:?}"
        );
    }
    let refused = h.store.thread(&"t-3 ".into()).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidId);
    let in_threads = stonetread_core::RunSummaryQuery::new().threads(["t-3", "t-3 "]);
    let refused = h.store.run_summaries(&in_threads).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidId);
    assert_eq!(
        h.store
            .runs(&stonetread_core::RunQuery::new("t-3"))
            .await
            .unwrap()
            .len(),
        1
    );
}

/// M-5: names with a column of their own are refused beyond it, the run left as it was: a
/// model over 128, a provider over 64, a tool name over 128, an observer name over 64.
pub async fn limits_names_beyond_their_column_are_refused(h: &Harness) {
    let writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let before = run(h, "t-1", "r-1").await;
    let preparation = RunPreparation {
        model: "m".repeat(129),
        agent_snapshot: snapshot(AGENT),
        hidden_messages: Vec::new(),
    };
    let refused = h
        .store
        .prepare_run(&writer.run, writer.fence, preparation)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let step = StepStart {
        merge_queued: false,
        model_call: ModelCallStart {
            provider: "p".repeat(65),
            ..model_call(1)
        },
    };
    let refused = h
        .store
        .begin_step(&writer.run, writer.fence, step)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let mut calls = step_with_calls("a-1", &["call-1"], RunsOn::Toolset);
    calls.tool_calls[0].name = format!("{}__x", "n".repeat(127));
    let refused = h
        .store
        .write_step(&writer.run, writer.fence, calls)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let done = RunFinish {
        observers: vec!["o".repeat(65)],
        ..finish(RunStatus::Succeeded)
    };
    let refused = h
        .store
        .finish_run(&writer.run, writer.fence, done, &super::build::run_finished)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);

    assert_eq!(run(h, "t-1", "r-1").await, before);
}

/// M-6: a duration whose end the store could not hold is `INVALID_ARGUMENT`, not a lease that
/// never ends nor one that has already passed.
pub async fn limits_a_duration_beyond_a_thousand_years_is_refused(h: &Harness) {
    let writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.advance(LEASE + Duration::from_secs(1));
    let refused = h
        .store
        .take_over(&writer.run, POD_2, Duration::MAX)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let refused = h
        .store
        .renew_leases(
            super::build::POD_1,
            &[(writer.run.clone(), 1)],
            Duration::MAX,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);

    let taken = h
        .store
        .take_over(&run_ref("t-1", "r-1"), POD_2, LEASE)
        .await
        .unwrap();
    assert!(taken.is_some());
}

/// M-1: one payload is at most 16 MiB, in a flush and in a step alike: beyond it both refuse;
/// a large one under it goes through both.
pub async fn limits_a_payload_over_sixteen_mebibytes_is_refused_alike(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let over = "x".repeat(MAX_PAYLOAD_BYTES + 1);
    let refused = h
        .store
        .flush_events(vec![EventBatch {
            run: writer.run.clone(),
            fence: writer.fence,
            events: vec![EventDraft::new(
                "TEXT_MESSAGE_CONTENT",
                json!({ "delta": over }),
            )],
        }])
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let mut step = step_with_calls("a-1", &[], RunsOn::Server);
    step.messages = vec![Message::assistant(over.clone()).id("a-1")];
    let refused = h
        .store
        .write_step(&writer.run, writer.fence, step)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    none_written(h).await;

    // 4 MiB: through a step's message and a flush's event.
    let large = "가".repeat(4 * 1024 * 1024 / 3);
    let mut step = step_with_calls("a-1", &[], RunsOn::Server);
    step.messages = vec![said("u-1", &large)];
    writer.write_step(&*h.store, step).await;
    writer
        .flush(
            &*h.store,
            vec![EventDraft::new(
                "TEXT_MESSAGE_CONTENT",
                json!({ "delta": large }),
            )],
        )
        .await;
    let stored = messages(h, "t-1").await;
    assert_eq!(stored[0].content, large);
    let flushed = events(h, "t-1").await;
    assert_eq!(flushed.last().unwrap().payload["delta"], json!(large));
}

async fn none_written(h: &Harness) {
    super::build::none(&messages(h, "t-1").await);
    assert_eq!(events(h, "t-1").await.len(), 1);
}

/// M-10: a flush of no batch is `Ok([])` and writes nothing.
pub async fn limits_a_flush_of_no_batch_is_empty(h: &Harness) {
    super::build::none(&h.store.flush_events(Vec::new()).await.unwrap());
}

/// Each bound with a column, at the bound: stored and read back as given. Characters where
/// core counts characters (Korean, three bytes each), bytes where it counts bytes.
pub async fn limits_values_at_each_limit_are_stored(h: &Harness) {
    use stonetread_core::limits::{
        MAX_DURATION, MAX_ERROR_TEXT_LEN, MAX_EVENT_TYPE_LEN, MAX_LEASE_OWNER_LEN,
        MAX_MODEL_NAME_LEN, MAX_OBSERVER_NAME_LEN, MAX_PROVIDER_NAME_LEN, MAX_TOOL_NAME_LEN,
    };
    // A lease owner of 128 printable ASCII characters (a `worker_name`), for a lease of 1,000
    // years.
    h.store
        .request_run(new_run("t-1", "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    let owner = "w".repeat(MAX_LEASE_OWNER_LEN - 1) + "~";
    let start = stonetread_core::RunStartWrite {
        lease_owner: owner.clone(),
        lease_duration: MAX_DURATION,
        run_started: vec![super::build::draft("RUN_STARTED")],
    };
    let stonetread_core::StartOutcome::Started(record) = h
        .store
        .start_run(&run_ref("t-1", "r-1"), start)
        .await
        .unwrap()
    else {
        panic!("r-1 did not start");
    };
    assert_eq!(record.lease_owner.as_deref(), Some(owner.as_str()));
    let mut writer = super::build::Writer::of(&record);

    // A model and a provider at their bounds.
    let preparation = RunPreparation {
        model: "모".repeat(MAX_MODEL_NAME_LEN),
        agent_snapshot: snapshot(AGENT),
        hidden_messages: Vec::new(),
    };
    let prepared = h
        .store
        .prepare_run(&writer.run, writer.fence, preparation)
        .await
        .unwrap();
    assert!(prepared.is_applied());
    writer.fence = writer.fence.next();
    let step = StepStart {
        merge_queued: false,
        model_call: ModelCallStart {
            provider: "p".repeat(MAX_PROVIDER_NAME_LEN),
            model: "모".repeat(MAX_MODEL_NAME_LEN),
            ..model_call(1)
        },
    };
    writer.fence = {
        let started = h
            .store
            .begin_step(&writer.run, writer.fence, step)
            .await
            .unwrap();
        assert!(started.is_applied());
        writer.fence.next()
    };

    // A tool name of 128 characters, an event type of 48 bytes.
    let mut calls = step_with_calls("a-1", &["call-1"], RunsOn::Server);
    calls.tool_calls[0].name = "도".repeat(MAX_TOOL_NAME_LEN);
    calls.events = vec![EventDraft::new("E".repeat(MAX_EVENT_TYPE_LEN), json!({}))];
    writer.write_step(&*h.store, calls).await;
    let call = super::build::call_of(h, "t-1", "call-1").await;
    assert_eq!(call.name, "도".repeat(MAX_TOOL_NAME_LEN));
    assert_eq!(
        events(h, "t-1").await.last().unwrap().event_type,
        "E".repeat(MAX_EVENT_TYPE_LEN)
    );

    // An error text of 65,535 bytes and an observer name of 64 bytes, on the run's end.
    let done = RunFinish {
        error: Some(stonetread_core::Error::new(
            ErrorCode::ModelFailed,
            "e".repeat(MAX_ERROR_TEXT_LEN),
        )),
        observers: vec!["o".repeat(MAX_OBSERVER_NAME_LEN)],
        ..finish(RunStatus::Failed)
    };
    writer.finish(&*h.store, done).await;
    let ended = run(h, "t-1", "r-1").await;
    assert_eq!(ended.error.unwrap().message().len(), MAX_ERROR_TEXT_LEN);
}

/// An id of 128 bytes and an account of 255 characters, at their bounds: stored.
pub async fn limits_an_id_and_an_account_at_their_limit_are_stored(h: &Harness) {
    use stonetread_core::limits::{MAX_ACCOUNT_LEN, MAX_ID_LEN};
    // An id of 128 bytes.
    let long_id = "t".repeat(MAX_ID_LEN);
    h.store
        .request_run(new_run(&long_id, "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert!(
        h.store
            .thread(&long_id.as_str().into())
            .await
            .unwrap()
            .is_some()
    );

    // An account of 255 characters.
    let account = "계".repeat(MAX_ACCOUNT_LEN);
    let grant = h
        .store
        .put_grant(
            stonetread_core::NewGrant::new(AGENT, "mail.send")
                .account(account.clone())
                .requested_by(KIM)
                .every_thread()
                .granted_by(KIM),
        )
        .await
        .unwrap();
    assert_eq!(grant.account.as_deref(), Some(account.as_str()));
}

/// Each bound with a column, one beyond: `INVALID_ARGUMENT`, nothing written.
pub async fn limits_values_one_beyond_each_limit_are_refused(h: &Harness) {
    use stonetread_core::limits::{
        MAX_ACCOUNT_LEN, MAX_DURATION, MAX_ERROR_TEXT_LEN, MAX_EVENT_TYPE_LEN, MAX_LEASE_OWNER_LEN,
    };
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let refused = h
        .store
        .flush_events(vec![EventBatch {
            run: writer.run.clone(),
            fence: writer.fence,
            events: vec![EventDraft::new(
                "E".repeat(MAX_EVENT_TYPE_LEN + 1),
                json!({}),
            )],
        }])
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let refused = h
        .store
        .put_grant(
            stonetread_core::NewGrant::new(AGENT, "mail.send")
                .account("계".repeat(MAX_ACCOUNT_LEN + 1))
                .requested_by(KIM)
                .every_thread()
                .granted_by(KIM),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    h.advance(LEASE + Duration::from_secs(1));
    let refused = h
        .store
        .take_over(&writer.run, &"소".repeat(MAX_LEASE_OWNER_LEN + 1), LEASE)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let refused = h
        .store
        .take_over(&writer.run, POD_2, MAX_DURATION + Duration::from_secs(1))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let done = RunFinish {
        error: Some(stonetread_core::Error::new(
            ErrorCode::ModelFailed,
            "e".repeat(MAX_ERROR_TEXT_LEN + 1),
        )),
        ..finish(RunStatus::Failed)
    };
    let refused = h
        .store
        .finish_run(&writer.run, writer.fence, done, &super::build::run_finished)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);

    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Running);
    writer
        .flush(&*h.store, vec![super::build::draft("CUSTOM")])
        .await;
}

/// A payload of exactly 16 MiB - 1 bytes is stored, as a step's message and as an event.
pub async fn limits_a_payload_at_the_limit_is_stored(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let content = "x".repeat(MAX_PAYLOAD_BYTES);
    let mut step = step_with_calls("a-1", &[], RunsOn::Server);
    step.messages = vec![said("u-1", &content)];
    writer.write_step(&*h.store, step).await;
    // `{"d":"..."}` is 8 bytes around the text.
    let payload = json!({ "d": "y".repeat(MAX_PAYLOAD_BYTES - 8) });
    assert_eq!(payload.to_string().len(), MAX_PAYLOAD_BYTES);
    writer
        .flush(&*h.store, vec![EventDraft::new("CUSTOM", payload.clone())])
        .await;

    assert_eq!(messages(h, "t-1").await[0].content.len(), MAX_PAYLOAD_BYTES);
    assert_eq!(events(h, "t-1").await.last().unwrap().payload, payload);
}

/// A client tool is offered to the model, so its name follows the model's rule (1 to 64 of
/// `[A-Za-z0-9_-]`, the first a letter or `_`): `files.read`, or a name of 65, is
/// `INVALID_ARGUMENT`, and nothing is stored; in a run request and in an input's client tools.
pub async fn limits_a_client_tool_the_model_could_not_be_offered_is_refused(h: &Harness) {
    use stonetread_core::limits::MAX_MODEL_TOOL_NAME_LEN;
    for (i, name) in [
        "files.read".to_owned(),
        "t".repeat(MAX_MODEL_TOOL_NAME_LEN + 1),
    ]
    .into_iter()
    .enumerate()
    {
        let thread = format!("t-{i}");
        let mut request = new_run(&thread, "r-1", AGENT, Some(KIM));
        request.request.client_tools = Some(vec![
            stonetread_core::ToolSpec::builder(name.clone())
                .description("a client tool")
                .parameters(json!({}))
                .build(),
        ]);
        let refused = h.store.request_run(request, &quiet).await.unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{name}");
        assert!(
            h.store
                .thread(&thread.as_str().into())
                .await
                .unwrap()
                .is_none()
        );
    }
    let mut request = new_run("t-9", "r-1", AGENT, Some(KIM));
    request.request.client_tools = Some(vec![
        stonetread_core::ToolSpec::builder("t".repeat(MAX_MODEL_TOOL_NAME_LEN))
            .description("a client tool")
            .parameters(json!({}))
            .build(),
    ]);
    h.store.request_run(request, &quiet).await.unwrap();
    // The screen's client tools on an input become a queued run's (C1, C3): the same rule.
    let mut sent = super::build::input("t-8", KIM);
    sent.client_tools = Some(vec![
        stonetread_core::ToolSpec::builder("files.read")
            .description("a client tool")
            .parameters(json!({}))
            .build(),
    ]);
    let refused = h.store.record_input(sent, &quiet).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert!(h.store.thread(&"t-8".into()).await.unwrap().is_none());
}

/// A call the model wrote is stored whatever it named, within the column (128 characters):
/// `files.read` is no tool the model was offered, and the engine tells it so, but the step
/// that holds the call is still written.
pub async fn limits_a_model_call_to_a_name_no_tool_has_is_stored(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut step = step_with_calls("a-1", &["call-1"], RunsOn::Server);
    step.tool_calls[0].name = "files.read".into();
    writer.write_step(&*h.store, step).await;

    let call = super::build::call_of(h, "t-1", "call-1").await;
    assert_eq!(call.name, "files.read");
    let read = messages(h, "t-1").await;
    assert_eq!(read[0].tool_calls[0].name, "files.read");
}

/// A lease owner (a process's `worker_name`) is 1 to 128 bytes of printable ASCII without
/// spaces: an empty one, one with a space, a non-ASCII one and one of 129 bytes are
/// `INVALID_ARGUMENT` before any row is touched, when a run starts, is taken over or has its
/// lease renewed.
pub async fn limits_a_lease_owner_is_printable_ascii_without_spaces(h: &Harness) {
    use stonetread_core::limits::MAX_LEASE_OWNER_LEN;
    let refused_owners = [
        String::new(),
        "pod 1".to_owned(),
        "포드-1".to_owned(),
        "w".repeat(MAX_LEASE_OWNER_LEN + 1),
    ];
    h.store
        .request_run(new_run("t-1", "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    for owner in &refused_owners {
        let start = stonetread_core::RunStartWrite {
            lease_owner: owner.clone(),
            ..super::build::start_by(super::build::POD_1)
        };
        let refused = h
            .store
            .start_run(&run_ref("t-1", "r-1"), start)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{owner:?}");
    }
    let queued = super::build::run(h, "t-1", "r-1").await;
    assert_eq!(queued.status, RunStatus::Queued);
    assert_eq!((queued.attempt, queued.lease_owner), (0, None));
    super::build::none(&events(h, "t-1").await);

    let writer = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    let before = super::build::run(h, "t-2", "r-1").await;
    h.advance(LEASE + Duration::from_secs(1));
    for owner in &refused_owners {
        let refused = h
            .store
            .take_over(&writer.run, owner, LEASE)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{owner:?}");
        let refused = h
            .store
            .renew_leases(owner, &[(writer.run.clone(), writer.fence.attempt)], LEASE)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{owner:?}");
    }
    assert_eq!(super::build::run(h, "t-2", "r-1").await, before);
}

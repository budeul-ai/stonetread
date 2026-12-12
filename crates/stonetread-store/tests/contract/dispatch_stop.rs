//! Stops racing a client tool, a reserved continuation or a purge.
//! Each ordering is fixed by the transaction boundary, without sleeping.

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEASE, POD_1, POD_2, Writer, answering, approval, call_of,
    client_tool, ending_on, finish, input, none, questions, quiet, run_finished, said, start,
    start_by, step_with_calls, thread,
};
use std::time::Duration;
use stonetread_core::{
    Answer, Author, CancelTarget, ClientToolResult, DispatchPlan, DispatchStatus, Fenced,
    NotStartable, RunStatus, RunsOn, StartOutcome, ToolCallStatus, ToolSpec,
};

async fn launch(h: &Harness) -> Writer {
    let admitted = h
        .store
        .record_dispatch(
            &"t-1".into(),
            said("plan", "hello").author(Author::new(KIM)),
            DispatchPlan::start(AGENT).client_tools([ToolSpec::builder("send_mail")
                .description("Send mail")
                .build()]),
            &quiet,
        )
        .await
        .unwrap();
    let row = admitted.queued.unwrap();
    assert_eq!(h.store.startable_runs(1).await.unwrap(), [row.run_ref()]);
    assert!(
        h.store
            .thread_activity(&thread("t-1"))
            .await
            .unwrap()
            .startable
    );
    start(h, "t-1", row.run_id.as_str()).await
}

async fn cancelled(h: &Harness) {
    let plan = h
        .store
        .dispatch_snapshot(&"t-1".into(), &"plan".into())
        .await
        .unwrap();
    assert_eq!(plan.status, DispatchStatus::Cancelled);
    none(&h.store.startable_runs(1).await.unwrap());
    assert!(
        !h.store
            .thread_activity(&thread("t-1"))
            .await
            .unwrap()
            .startable
    );
}

async fn cancel_plan(h: &Harness) {
    h.store
        .cancel(
            CancelTarget::Dispatch(thread("t-1"), "plan".into()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
}

/// F1, O6, A6: neither owner can leave a client wait on an already cancelled plan.
pub async fn cancellation_before_client_tool_finish_survives_takeover(h: &Harness) {
    let mut writer = launch(h).await;
    writer
        .write_step(&*h.store, step_with_calls("m1", &["c1"], RunsOn::Client))
        .await;
    cancel_plan(h).await;
    h.advance(LEASE + Duration::from_secs(1));
    let taken = h
        .second
        .take_over(&writer.run, POD_2, LEASE)
        .await
        .unwrap()
        .unwrap();
    let late = || ending_on(vec![client_tool("c1")]);
    assert!(matches!(
        h.store
            .finish_run(&writer.run, writer.fence, late(), &run_finished)
            .await
            .unwrap(),
        Fenced::Lost
    ));
    let row = Writer::of(&taken).finish(&*h.second, late()).await.run;
    assert_eq!(row.status, RunStatus::Cancelled);
    none(&questions(h, "t-1").await);
    assert_eq!(
        call_of(h, "t-1", "c1").await.status,
        ToolCallStatus::Cancelled
    );
    let mut sent = input("t-1", KIM);
    sent.messages.push(said("next", "new input"));
    sent.tool_results.push(ClientToolResult::new("c1", "done"));
    let result = h.store.record_input(sent, &quiet).await.unwrap();
    assert_eq!(result.ignored_tool_results, ["c1"]);
    assert_eq!(result.messages[0].id, "next");
    cancelled(h).await;
}

/// X1: a partially answered continuation may have a queued carrier two hops away.
pub async fn stopping_first_run_cancels_partial_reply_reservation(h: &Harness) {
    let mut first = launch(h).await;
    first.call(&*h.store, "m1", &["c1"]).await;
    first
        .finish(&*h.store, ending_on(vec![approval("c1")]))
        .await;
    let approve = async |id: &str| {
        h.store
            .record_input(answering("t-1", KIM, vec![Answer::approve(id)]), &quiet)
            .await
            .unwrap()
            .continued
            .remove(0)
    };
    let row = approve("c1").await;
    assert_eq!(h.store.startable_runs(1).await.unwrap(), [row.run_ref()]);
    let mut second = start(h, "t-1", row.run_id.as_str()).await;
    second.call(&*h.store, "m2", &["c2", "c3"]).await;
    second
        .finish(&*h.store, ending_on(vec![approval("c2"), approval("c3")]))
        .await;
    let third = approve("c2").await;
    assert_eq!(third.continues, Some(second.run.run_id));
    none(&h.store.startable_runs(1).await.unwrap());
    let stopped = h
        .store
        .cancel(CancelTarget::Run(first.run), CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap();
    assert_eq!(stopped.cancelled, [third.run_ref()]);
    cancelled(h).await;
    assert_eq!(
        h.store
            .start_run(&third.run_ref(), start_by(POD_1))
            .await
            .unwrap(),
        StartOutcome::NotStartable(NotStartable::NotQueued)
    );
}

/// X2: expiry of a cancelled client question is a no-op, even for a prior sweep.
pub async fn cancellation_before_expiry_closes_the_client_wait(h: &Harness) {
    let mut writer = launch(h).await;
    writer
        .write_step(&*h.store, step_with_calls("m1", &["c1"], RunsOn::Client))
        .await;
    writer
        .finish(&*h.store, ending_on(vec![client_tool("c1")]))
        .await;
    h.advance(CLIENT_TOOL_TIMEOUT + Duration::from_secs(1));
    cancel_plan(h).await;
    assert!(
        h.second
            .expire_question(&thread("t-1"), &"c1".into(), CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap()
            .is_none()
    );
    cancelled(h).await;
}

/// D1: the plan must outlive its run if a writer finishes between purge batches.
pub async fn partial_purge_keeps_the_plan_until_the_run_is_gone(h: &Harness) {
    let mut w = launch(h).await;
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    assert!(h.store.purge_thread(&thread("t-1"), 2).await.unwrap());
    w.finish(&*h.store, finish(RunStatus::Cancelled)).await;
    while h.store.purge_thread(&thread("t-1"), 2).await.unwrap() {}
}

//! Group 4.17: the application's own compaction and run summary.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Agent, Compaction, CompactionOutput, ContextPolicy, ExecutionScope, Message, ModelSpec,
    SummaryOutput, SummaryPolicy,
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::policies::{Compacts, FakeCompaction, FakeSummary, Summarizes};
use support::tools::{counting, held, send_mail};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

fn with(compaction: Compaction, run_summary: SummaryPolicy) -> ContextPolicy {
    ContextPolicy::new()
        .compaction(compaction)
        .run_summary(run_summary)
}

fn at(through_seq: u64, summary: &str) -> Compacts {
    Compacts::At(CompactionOutput::new(through_seq, summary))
}

async fn thread_of(h: &Harness, t: &ExecutionScope, n: usize) {
    let messages: Vec<Message> = (1..=n).map(|i| said("minsu", &format!("m{i}"))).collect();
    h.a().engine.append(t, messages).await.unwrap();
}

async fn ran(h: &Harness, request: stonetread_core::RunRequest) -> stonetread_core::RunResult {
    h.a()
        .engine
        .run(request)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

fn custom_agent(compaction: Compaction, run_summary: SummaryPolicy) -> Agent {
    agent("a")
        .tool(counting("count").0)
        .context_policy(with(compaction, run_summary))
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_custom_compaction_that_compacts_is_stored_like_auto() {
    let trim = FakeCompaction::new([at(4, "S")]);
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(8_000))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(custom_agent(
            Compaction::custom("trim", trim.clone()),
            SummaryPolicy::cut(),
        )),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 8).await;
    ran(&h, ask(&t, "a")).await;
    let row = h
        .base
        .latest_compaction(&t, &"a".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.through_seq, row.summary.as_str()), (4, "S"));
    assert_eq!(row.detail["mode"], "custom");
    assert_eq!(row.detail["name"], "trim");
    let request = &model.requests()[0];
    assert_eq!(
        texts(request)[0],
        "The conversation before this point, summarized:\nS"
    );
    assert_eq!(texts(request).len(), 5);
    let types = h.event_types(&t).await;
    let steps = payloads(&h.events(&t).await, "STEP_STARTED");
    assert!(
        steps.iter().any(|step| step["name"] == "compaction"),
        "{types:?}"
    );
    let input = trim.inputs().remove(0);
    assert_eq!(input.messages.len(), 8);
    assert_eq!(
        (input.previous_summary, input.previous_through_seq),
        (None, 0)
    );
    assert!(input.estimated_tokens > 0);
    assert_eq!(input.context_window, 8_000);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_second_custom_compaction_is_given_the_first_summary() {
    let trim = FakeCompaction::new([at(4, "S"), at(6, "S2")]);
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(custom_agent(
            Compaction::custom("trim", trim.clone()),
            SummaryPolicy::cut(),
        )),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 8).await;
    ran(&h, ask(&t, "a")).await;
    let inputs = trim.inputs();
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[1].previous_summary.as_deref(), Some("S"));
    assert_eq!(inputs[1].previous_through_seq, 4);
    assert!(inputs[1].messages.iter().all(|stored| stored.seq > 4));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_custom_compaction_that_declines_changes_nothing() {
    let trim = FakeCompaction::new([]);
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(custom_agent(
            Compaction::custom("trim", trim.clone()),
            SummaryPolicy::cut(),
        )),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 3).await;
    ran(&h, ask(&t, "a")).await;
    assert_eq!(trim.inputs().len(), 2, "once per step");
    assert!(
        h.base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(texts(&model.requests()[0]).len(), 3);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_custom_compaction_that_fails_is_logged_and_skipped() {
    for plan in [
        Compacts::Fails,
        Compacts::Panics,
        Compacts::PanicsBeforeFuture,
    ] {
        let trim = FakeCompaction::new([plan]);
        let model = ScriptedProvider::new().then_text("done");
        let h = Harness::agents(
            1,
            Parts::new(&model).agent(custom_agent(
                Compaction::custom("trim", trim),
                SummaryPolicy::cut(),
            )),
        )
        .await;
        let t = thread("t");
        thread_of(&h, &t, 8).await;
        assert_eq!(
            ran(&h, ask(&t, "a")).await.outcome,
            stonetread_core::Outcome::Succeeded
        );
        assert!(
            h.base
                .latest_compaction(&t, &"a".into())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(model.remaining(), 0);
    }
}

#[tokio::test]
async fn a_custom_compaction_with_a_boundary_it_was_not_given_is_skipped() {
    let hold = support::Hold::new();
    let (work, _) = held("work", &hold);
    // An empty summary; inside the call and its result (the call at seq 4, its result at 6);
    // then, in the next run, a boundary not among its messages.
    let trim = FakeCompaction::new([at(3, "  "), at(5, "S"), at(99, "S")]);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("done")
        .then_text("again");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(work)
                .context_policy(with(
                    Compaction::custom("trim", trim.clone()),
                    SummaryPolicy::cut(),
                ))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 3).await;
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap();
    hold.entered().await;
    h.a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m5"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.release();
    assert_eq!(
        run.wait().await.unwrap().outcome,
        stonetread_core::Outcome::Succeeded
    );
    assert_eq!(
        ran(&h, ask(&t, "a")).await.outcome,
        stonetread_core::Outcome::Succeeded
    );
    assert_eq!(trim.inputs().len(), 3);
    assert!(
        h.base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(model.remaining(), 0);
}

fn brief(then: Summarizes) -> FakeSummary {
    FakeSummary::new(then)
}

#[tokio::test]
async fn a_custom_summary_writes_the_run_summary_as_given() {
    let summary = brief(Summarizes::With(SummaryOutput::new("R", "A")));
    let hold = support::Hold::new();
    let (work, _) = held("work", &hold);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("마지막 답");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(work)
                .context_policy(with(
                    Compaction::auto(),
                    SummaryPolicy::custom("brief", summary.clone()),
                ))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m1"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.entered().await;
    h.a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m2"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.release();
    run.wait().await.unwrap();
    let stored = h.run(&run.run_ref()).await.summary.unwrap();
    assert_eq!(
        (stored.request.as_str(), stored.response.as_str()),
        ("R", "A")
    );
    let input = summary.inputs().remove(0);
    let request: Vec<&str> = input
        .request
        .iter()
        .map(|stored| stored.message.content.as_str())
        .collect();
    assert_eq!(request, ["m1", "m2"]);
    assert_eq!(input.response, "마지막 답");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_custom_summary_that_returns_nothing_leaves_none() {
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(custom_agent(
            Compaction::auto(),
            SummaryPolicy::custom("brief", brief(Summarizes::Nothing)),
        )),
    )
    .await;
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "hi")))
        .await
        .unwrap();
    handle.wait().await.unwrap();
    assert!(h.run(&handle.run_ref()).await.summary.is_none());
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_custom_summary_that_panics_leaves_none_and_the_run_succeeds() {
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(custom_agent(
            Compaction::auto(),
            SummaryPolicy::custom("brief", brief(Summarizes::Panics)),
        )),
    )
    .await;
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "hi")))
        .await
        .unwrap();
    assert_eq!(
        handle.wait().await.unwrap().outcome,
        stonetread_core::Outcome::Succeeded
    );
    assert!(h.run(&handle.run_ref()).await.summary.is_none());
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_custom_summary_is_not_asked_for_a_run_that_did_not_succeed() {
    let summary = brief(Summarizes::Nothing);
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"}))
        .then(Reply::fails(model_down()));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(mail)
                .context_policy(with(
                    Compaction::auto(),
                    SummaryPolicy::custom("brief", summary.clone()),
                ))
                .build()
                .unwrap(),
        ),
    )
    .await;
    ran(&h, ask(&thread("t1"), "a").requested_by(person("minsu"))).await;
    ran(&h, ask(&thread("t2"), "a")).await;
    assert_empty(&summary.inputs());
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_custom_policy_is_kept_in_the_snapshot_as_its_name() {
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(custom_agent(
            Compaction::custom("trim", FakeCompaction::new([])),
            SummaryPolicy::custom("brief", brief(Summarizes::Nothing)),
        )),
    )
    .await;
    let t = thread("t");
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    handle.wait().await.unwrap();
    let snapshot = h.run(&handle.run_ref()).await.agent_snapshot.unwrap();
    let json = serde_json::to_value(&snapshot.context_policy).unwrap();
    assert_eq!(
        json["compaction"],
        json!({"mode": "custom", "name": "trim"})
    );
    assert_eq!(
        json["run_summary"],
        json!({"mode": "custom", "name": "brief"})
    );
    assert_eq!(model.remaining(), 0);
}

/// A runs with custom "trim" and "brief" and is killed in step 1; the resolver then gives
/// `then`; B takes over.
async fn taken_over_with(
    then: Agent,
    a_fakes: (FakeCompaction, FakeSummary),
) -> (
    Harness,
    ExecutionScope,
    ScriptedProvider,
    stonetread_engine::RunHandle,
) {
    taken_over_with_on(Backend::Memory, then, a_fakes)
        .await
        .unwrap()
}

async fn taken_over_with_on(
    backend: Backend,
    then: Agent,
    a_fakes: (FakeCompaction, FakeSummary),
) -> Option<(
    Harness,
    ExecutionScope,
    ScriptedProvider,
    stonetread_engine::RunHandle,
)> {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(50))
        .then(Reply::call("count", json!({})).pause_after(0, pause.clone()))
        .then_call("count", json!({}))
        .then_text("끝");
    let first = custom_agent(
        Compaction::custom("trim", a_fakes.0),
        SummaryPolicy::custom("brief", a_fakes.1),
    );
    let resolver = TestResolver::with(vec![first]);
    let h = Harness::agents_on(backend, 2, Parts::new(&model).resolver(resolver.clone())).await?;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "hi")))
        .await
        .unwrap();
    pause.entered().await;
    resolver.set(vec![then]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    pause.release();
    Some((h, t, model, run))
}

crate::both!(a_takeover_uses_the_same_named_policies_of_the_re_resolved_agent);
async fn a_takeover_uses_the_same_named_policies_of_the_re_resolved_agent(backend: Backend) {
    let (a1, a2) = (FakeCompaction::new([]), brief(Summarizes::Nothing));
    let (b1, b2) = (
        FakeCompaction::new([]),
        brief(Summarizes::With(SummaryOutput::new("B", "2"))),
    );
    let then = custom_agent(
        Compaction::custom("trim", b1.clone()),
        SummaryPolicy::custom("brief", b2.clone()),
    );
    let Some((h, _t, model, run)) =
        taken_over_with_on(backend, then, (a1.clone(), a2.clone())).await
    else {
        return;
    };
    assert_eq!(a1.inputs().len(), 1, "A's compaction only at A's step");
    assert_empty(&a2.inputs());
    assert_ne!(b1.inputs().len(), 0);
    assert_eq!(b2.inputs().len(), 1);
    assert_eq!(h.run(&run.run_ref()).await.summary.unwrap().request, "B");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_takeover_without_the_same_named_policies_skips_compaction_and_cuts_the_summary() {
    let other = brief(Summarizes::Nothing);
    let then = custom_agent(
        Compaction::auto(),
        SummaryPolicy::custom("other", other.clone()),
    );
    let (h, t, model, run) =
        taken_over_with(then, (FakeCompaction::new([]), brief(Summarizes::Nothing))).await;
    assert!(
        h.base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .is_none(),
        "no compaction past auto's trigger"
    );
    assert_empty(&other.inputs());
    let summary = h.run(&run.run_ref()).await.summary.unwrap();
    // Cut at `cut()`'s 400 characters: every person message the run read fits.
    assert!(summary.request.starts_with("m1\nm2") && summary.request.ends_with("\nhi"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_engines_custom_default_applies_to_an_agent_without_its_own() {
    let trim = FakeCompaction::new([]);
    let summary = brief(Summarizes::Nothing);
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").build().unwrap())
            .policy(with(
                Compaction::custom("trim", trim.clone()),
                SummaryPolicy::custom("brief", summary.clone()),
            )),
    )
    .await;
    let t = thread("t");
    ran(&h, ask(&t, "a").message(said("minsu", "hi"))).await;
    assert_eq!(trim.inputs().len(), 1);
    assert_eq!(summary.inputs().len(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn kept_user_message_and_run_summary_obey_the_agents_read_scope() {
    let trim = FakeCompaction::new([at(5, "summary")]);
    let model = ScriptedProvider::new().then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(custom_agent(
            Compaction::custom("trim", trim),
            SummaryPolicy::cut(),
        )),
    )
    .await;
    let t = thread("scope");
    h.a()
        .engine
        .append(
            &t,
            vec![
                said("user", "allowed"),
                said("user", "other agent").for_agent("b"),
                said("user", "display only").in_context(false),
                said("user", "incomplete user").incomplete(true),
                Message::assistant("previous answer").author("a"),
                said("user", "private context")
                    .for_agent("a")
                    .visible(false),
                said("user", "other agent after cut").for_agent("b"),
            ],
        )
        .await
        .unwrap();
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    handle.wait().await.unwrap();
    let sent = texts(&model.requests()[0]).join("\n");
    assert!(
        sent.contains("allowed") && sent.contains("private context"),
        "{sent}"
    );
    for excluded in ["other agent", "display only", "incomplete user"] {
        assert!(!sent.contains(excluded), "{sent}");
    }
    assert_eq!(
        h.run(&handle.run_ref()).await.summary.unwrap().request,
        "allowed"
    );
}

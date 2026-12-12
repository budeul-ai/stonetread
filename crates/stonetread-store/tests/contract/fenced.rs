//! W2, W3, W4 and W7 on every one of the 12 fenced methods, one table: a store that checks
//! the fence in a helper and bypasses it in one method fails here.

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    EventBatch, Fence, Fenced, Message, ModelCallFinish, ModelCallPurpose, ModelCallStart,
    NewCompaction, RunPreparation, RunRef, RunStatus, RunsOn, StepStart, SubagentPark,
    ToolCallStatus, ToolCallUpdate, Usage,
};

use super::Harness;
use super::build::{
    AGENT, KIM, LEASE, POD_2, Writer, agent, by_gate, draft, events, finish, messages, model_call,
    posted, purge_all, questions, quiet, result, run, run_finished, running, said, snapshot,
    step_with_calls, subagent, thread,
};

/// The fenced methods.
#[derive(Debug, Clone, Copy)]
enum Method {
    PrepareRun,
    BeginStep,
    WriteStep,
    StartToolCalls,
    UpdateToolCalls,
    PostQuestion,
    ParkSubagents,
    FlushEvents,
    SaveCompaction,
    StartModelCall,
    FinishModelCall,
    FinishRun,
}

const METHODS: [Method; 12] = [
    Method::PrepareRun,
    Method::BeginStep,
    Method::WriteStep,
    Method::StartToolCalls,
    Method::UpdateToolCalls,
    Method::PostQuestion,
    Method::ParkSubagents,
    Method::FlushEvents,
    Method::SaveCompaction,
    Method::StartModelCall,
    Method::FinishModelCall,
    Method::FinishRun,
];

/// A fenced answer without its value.
fn done<T>(written: stonetread_core::Result<Fenced<T>>) -> Fenced<()> {
    written.unwrap().map(|_| ())
}

fn preparation(n: u32) -> RunPreparation {
    RunPreparation {
        model: "qwen3.7-plus".into(),
        agent_snapshot: snapshot(AGENT),
        hidden_messages: vec![said(&format!("h-{n}"), "맥락")],
    }
}

fn call_result(n: u32) -> ToolCallUpdate {
    let mut update = result(
        "call-1",
        &[ToolCallStatus::Pending, ToolCallStatus::Running],
        ToolCallStatus::Succeeded,
    );
    update.result = Some(Message::tool("call-1", "끝").id(format!("result-{n}")));
    update
}

fn summary(n: u32) -> NewCompaction {
    NewCompaction {
        agent: AGENT.into(),
        through_seq: u64::from(n),
        summary: "요약".into(),
        detail: json!({}),
        model_call: None,
    }
}

/// A finish naming no row: applied, and nothing to finish (M3).
fn no_row() -> ModelCallFinish {
    ModelCallFinish {
        id: 0,
        usage: Usage::default(),
        usage_estimated: true,
        detail: None,
    }
}

/// Calls `method` with `fence`, with content that a matching fence would write: `n` keeps ids
/// apart. The answer without its value.
async fn write(h: &Harness, method: Method, run: &RunRef, fence: Fence, n: u32) -> Fenced<()> {
    let store = &*h.store;
    let step_call = format!("c-{n}");
    match method {
        Method::PrepareRun => done(store.prepare_run(run, fence, preparation(n)).await),
        Method::BeginStep => {
            let start = StepStart {
                merge_queued: false,
                model_call: model_call(n),
            };
            done(store.begin_step(run, fence, start).await)
        }
        Method::WriteStep => {
            let step = step_with_calls(&format!("a-{n}"), &[&step_call], RunsOn::Server);
            done(store.write_step(run, fence, step).await)
        }
        Method::StartToolCalls => done(
            store
                .start_tool_calls(run, fence, vec![by_gate("call-1")])
                .await,
        ),
        Method::UpdateToolCalls => {
            let events = vec![draft("CUSTOM")];
            done(
                store
                    .update_tool_calls(run, fence, vec![call_result(n)], events)
                    .await,
            )
        }
        Method::PostQuestion => done(store.post_question(run, fence, posted("call-1", n)).await),
        Method::ParkSubagents => {
            let park = SubagentPark {
                questions: vec![subagent("call-1")],
                events: vec![draft("SUBAGENT_STARTED")],
            };
            done(store.park_subagents(run, fence, park).await)
        }
        Method::FlushEvents => {
            let batch = EventBatch {
                run: run.clone(),
                fence,
                events: vec![draft("CUSTOM")],
            };
            store
                .flush_events(vec![batch])
                .await
                .unwrap()
                .remove(0)
                .map(|_| ())
        }
        Method::SaveCompaction => done(store.save_compaction(run, fence, summary(n)).await),
        Method::StartModelCall => {
            let call = ModelCallStart {
                purpose: ModelCallPurpose::Compaction,
                ..model_call(n)
            };
            done(store.start_model_call(run, fence, call).await)
        }
        Method::FinishModelCall => done(store.finish_model_call(run, fence, no_row()).await),
        Method::FinishRun => {
            let finish = finish(RunStatus::Succeeded);
            done(store.finish_run(run, fence, finish, &run_finished).await)
        }
    }
}

/// Everything of a thread a fenced write can add, and the run's `write_seq`.
#[derive(Debug, PartialEq)]
struct Written {
    messages: usize,
    calls: usize,
    questions: usize,
    events: usize,
    model_calls: usize,
    compaction: Option<u64>,
    write_seq: Option<u32>,
}

async fn written(h: &Harness, id: &str) -> Written {
    let runs = h
        .store
        .runs(&stonetread_core::RunQuery::new(id))
        .await
        .unwrap();
    let mut model_calls = 0;
    for record in &runs {
        model_calls += h.store.model_calls(&record.run_ref()).await.unwrap().len();
    }
    Written {
        messages: messages(h, id).await.len(),
        calls: h
            .store
            .tool_calls(&stonetread_core::ToolCallQuery::new(id))
            .await
            .unwrap()
            .len(),
        questions: questions(h, id).await.len(),
        events: events(h, id).await.len(),
        model_calls,
        compaction: h
            .store
            .latest_compaction(&thread(id), &agent(AGENT))
            .await
            .unwrap()
            .map(|kept| kept.through_seq),
        write_seq: runs.first().map(|record| record.write_seq),
    }
}

/// A running r-1 in thread `id` with a pending `call-1`.
async fn writer_in(h: &Harness, id: &str) -> Writer {
    let mut writer = running(h, id, "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-0", &["call-1"]).await;
    writer
}

/// W4 then W1 then W2, method by method: one ahead is `OutOfStep` and writes nothing; the
/// write applies; the same write again is `AlreadyApplied` and writes nothing.
pub async fn w2_w4_every_fenced_method_checks_the_fence(h: &Harness) {
    for (i, method) in METHODS.into_iter().enumerate() {
        let id = format!("w-{i}");
        let writer = writer_in(h, &id).await;
        let before = written(h, &id).await;
        let ahead = write(h, method, &writer.run, writer.fence.next(), 1).await;
        assert_eq!(ahead, Fenced::OutOfStep, "{method:?} one ahead");
        assert_eq!(written(h, &id).await, before, "{method:?} one ahead");

        let applied = write(h, method, &writer.run, writer.fence, 1).await;
        assert_eq!(applied, Fenced::Applied(()), "{method:?}");
        let after = written(h, &id).await;
        assert_eq!(
            after.write_seq,
            Some(writer.fence.write_seq + 1),
            "{method:?}"
        );

        let again = write(h, method, &writer.run, writer.fence, 2).await;
        assert_eq!(again, Fenced::AlreadyApplied, "{method:?} again");
        assert_eq!(written(h, &id).await, after, "{method:?} again");
    }
}

/// W3 and W7, method by method: after a takeover the old fence is `Lost`, and after the
/// thread's purge every fence is `Lost`; neither writes anything.
pub async fn w3_w7_every_fenced_method_loses_an_old_or_purged_fence(h: &Harness) {
    let mut taken = Vec::new();
    let mut purged = Vec::new();
    for i in 0..METHODS.len() {
        taken.push(writer_in(h, &format!("x-{i}")).await);
        purged.push(writer_in(h, &format!("y-{i}")).await);
    }
    h.advance(LEASE + Duration::from_secs(1));
    for (i, method) in METHODS.into_iter().enumerate() {
        let id = format!("x-{i}");
        let old = &taken[i];
        h.second
            .take_over(&old.run, POD_2, LEASE)
            .await
            .unwrap()
            .unwrap();
        let before = written(h, &id).await;
        let lost = write(h, method, &old.run, old.fence, 1).await;
        assert_eq!(lost, Fenced::Lost, "{method:?} after a takeover");
        assert_eq!(written(h, &id).await, before, "{method:?} after a takeover");

        let id = format!("y-{i}");
        h.store.delete_thread(&thread(&id), &quiet).await.unwrap();
        purge_all(h, &id, 100).await;
        let gone = &purged[i];
        let lost = write(h, method, &gone.run, gone.fence, 1).await;
        assert_eq!(lost, Fenced::Lost, "{method:?} after a purge");
        assert_eq!(
            written(h, &id).await.write_seq,
            None,
            "{method:?} after a purge"
        );
    }
}

/// W2, W3: the new owner finished the run; the old owner's `finish_run` holds a `write_seq`
/// one behind by chance, but an older attempt: `Lost`, not `AlreadyApplied`.
pub async fn w3_an_old_owners_finish_after_the_new_owner_finished_is_lost(h: &Harness) {
    let old = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.advance(LEASE + Duration::from_secs(1));
    let record = h
        .second
        .take_over(&old.run, POD_2, LEASE)
        .await
        .unwrap()
        .unwrap();
    let mut new = Writer::of(&record);
    assert_eq!(new.fence.write_seq, old.fence.write_seq);
    new.finish(&*h.second, finish(RunStatus::Succeeded)).await;
    let late = h
        .store
        .finish_run(
            &old.run,
            old.fence,
            finish(RunStatus::Failed),
            &run_finished,
        )
        .await
        .unwrap();

    assert_eq!(late, Fenced::Lost);
    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Succeeded);
}

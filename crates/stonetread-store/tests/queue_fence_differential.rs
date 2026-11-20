//! Apply reproducible interleavings of requests, starts, writes and ownership changes to
//! both stores. Compare their observable state after each transition.
#![cfg(feature = "mysql")]
#![allow(clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::time::Duration;

use serde_json::{Value, json};
use stonetread_core::{
    Author, ErrorCode, EventBatch, EventDraft, ExecutionScope, Fence, Fenced, Message,
    MessageQuery, NewRun, Release, RunFinish, RunQuery, RunRecord, RunRef, RunStartWrite,
    RunStatus, StartOutcome, Store, StoredRunRequest, ThreadMoment,
};
use stonetread_store::MemoryStore;

use testing::TestDatabase;

const LEASE: Duration = Duration::from_mins(5);

struct Sequence(u64);
impl Sequence {
    fn choose(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        usize::try_from((self.0 >> 32) % u64::try_from(n).unwrap()).unwrap()
    }
}

#[derive(Debug)]
enum Operation {
    Request(Box<NewRun>),
    Start(RunRef),
    Write(RunRef, Fence),
    HandOver {
        run: RunRef,
        owner: String,
        fence: Fence,
    },
    Finish(RunRef, Fence),
}

fn quiet(_: &ThreadMoment) -> Vec<EventDraft> {
    Vec::new()
}

fn request(scope: &ExecutionScope, n: usize, rows: &[RunRecord], rng: &mut Sequence) -> Operation {
    let agent = format!("agent-{}", rng.choose(2));
    let author = Author::new(format!("user-{}", rng.choose(2)));
    let mut request = NewRun {
        scope: scope.clone(),
        run_id: format!("r{n}").into(),
        run_id_given: true,
        agent: agent.into(),
        requested_by: Some(author.clone()),
        messages: vec![
            Message::user(format!("question {n}"))
                .id(format!("message-{n}"))
                .author(author),
        ],
        request: StoredRunRequest::default(),
        starts_after: None,
    };
    if !rows.is_empty() && rng.choose(3) == 0 {
        request.starts_after = Some(rows[rng.choose(rows.len())].run_id.clone());
    }
    Operation::Request(Box::new(request))
}

fn choose(
    scope: &ExecutionScope,
    step: usize,
    rows: &[RunRecord],
    rng: &mut Sequence,
) -> Operation {
    if rows.is_empty() || step > 4 && rng.choose(3) == 0 {
        return request(scope, step, rows, rng);
    }
    if let Some(live) = rows.iter().find(|r| r.status == RunStatus::Running) {
        return match if step <= 4 { step } else { rng.choose(5) } {
            3 => Operation::HandOver {
                run: live.run_ref(),
                owner: live.lease_owner.clone().unwrap(),
                fence: live.fence(),
            },
            4 => Operation::Finish(live.run_ref(), live.fence()),
            _ => Operation::Write(live.run_ref(), live.fence()),
        };
    }
    let queued: Vec<_> = rows
        .iter()
        .filter(|r| r.status == RunStatus::Queued)
        .collect();
    if queued.is_empty() {
        request(scope, step, rows, rng)
    } else {
        Operation::Start(queued[rng.choose(queued.len())].run_ref())
    }
}

fn batch(run: &RunRef, fence: Fence) -> Vec<EventBatch> {
    vec![EventBatch {
        run: run.clone(),
        fence,
        events: vec![EventDraft::new("CUSTOM", json!({"fence": fence.write_seq}))],
    }]
}

async fn apply(store: &dyn Store, operation: &Operation) -> Result<Value, ErrorCode> {
    let code = |e: stonetread_core::Error| e.code();
    match operation {
        Operation::Request(request) => {
            let result = store
                .request_run(request.as_ref().clone(), &quiet)
                .await
                .map_err(code)?;
            // Losing the first response must neither append its message twice nor enqueue more work.
            let replay = store
                .request_run(request.as_ref().clone(), &quiet)
                .await
                .map_err(code)?;
            assert_eq!(replay.stored, Vec::new());
            Ok(json!([
                format!("{:?}", result.how),
                result.run.run_id,
                replay.run.run_id
            ]))
        }
        Operation::Start(run) => {
            let result = store
                .start_run(
                    run,
                    RunStartWrite {
                        lease_owner: "worker-a".into(),
                        lease_duration: LEASE,
                        run_started: vec![EventDraft::new("RUN_STARTED", json!({"start":true}))],
                    },
                )
                .await
                .map_err(code)?;
            Ok(match result {
                StartOutcome::Started(r) => json!(["start", r.attempt]),
                StartOutcome::NotStartable(why) => json!(format!("{why:?}")),
            })
        }
        Operation::Write(run, fence) => {
            let applied = store.flush_events(batch(run, *fence)).await.map_err(code)?;
            assert!(matches!(applied.as_slice(), [Fenced::Applied(_)]));
            assert_eq!(
                store.flush_events(batch(run, *fence)).await.map_err(code)?,
                [Fenced::AlreadyApplied]
            );
            assert_eq!(
                store
                    .flush_events(batch(run, fence.next().next()))
                    .await
                    .map_err(code)?,
                [Fenced::OutOfStep]
            );
            Ok(json!("written once"))
        }
        Operation::HandOver { run, owner, fence } => {
            store
                .release_run(run, owner, fence.attempt, Release::HandOver)
                .await
                .map_err(code)?;
            let next = store
                .take_over(
                    run,
                    if owner == "worker-a" {
                        "worker-b"
                    } else {
                        "worker-a"
                    },
                    LEASE,
                )
                .await
                .map_err(code)?
                .unwrap();
            assert_eq!(
                store.flush_events(batch(run, *fence)).await.map_err(code)?,
                [Fenced::Lost]
            );
            Ok(json!(["handover", next.attempt, next.failed_attempts]))
        }
        Operation::Finish(run, fence) => {
            let result = store
                .finish_run(run, *fence, RunFinish::new(RunStatus::Succeeded), &quiet)
                .await
                .map_err(code)?;
            assert!(result.is_applied());
            Ok(json!("finished"))
        }
    }
}

async fn snapshot(store: &dyn Store, scope: &ExecutionScope) -> (Vec<RunRecord>, Value) {
    let mut rows = store.runs(&RunQuery::new(scope)).await.unwrap();
    rows.sort_by(|a, b| a.run_id.as_str().cmp(b.run_id.as_str()));
    assert!(
        rows.iter()
            .filter(|r| r.status == RunStatus::Running)
            .count()
            <= 1
    );
    let runs: Vec<_> = rows
        .iter()
        .map(|r| {
            json!([
                r.run_id,
                r.status,
                r.starts_after,
                r.merged_into,
                r.attempt,
                r.write_seq,
                r.lease_owner
            ])
        })
        .collect();
    let messages: Vec<_> = store
        .messages(&MessageQuery::new(scope))
        .await
        .unwrap()
        .into_iter()
        .map(|m| json!([m.seq, m.id, m.content]))
        .collect();
    let events: Vec<_> = store
        .events(scope, 0, None, 1000)
        .await
        .unwrap()
        .into_iter()
        .enumerate()
        .map(|(index, e)| {
            assert_eq!(e.seq, u64::try_from(index + 1).unwrap());
            json!([e.seq, e.run_id, e.payload])
        })
        .collect();
    (rows, json!([runs, messages, events]))
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn queues_and_fences_agree_after_generated_operations() {
    let Some(database) = TestDatabase::create("st_queue_diff").await else {
        return;
    };
    let mysql = database.store();
    let memory = MemoryStore::new();
    for seed in [7, 19, 61, 113] {
        let scope = ExecutionScope::from(format!("scope-{seed}").as_str());
        let mut rows = Vec::new();
        let mut previous = None;
        let mut rng = Sequence(seed);
        for step in 0..48 {
            let operation = choose(&scope, step, &rows, &mut rng);
            let left = apply(&memory, &operation).await;
            let right = apply(&mysql, &operation).await;
            assert_eq!(left, right, "seed={seed} step={step} {operation:?}");
            let (next, mem) = snapshot(&memory, &scope).await;
            let (_, sql) = snapshot(&mysql, &scope).await;
            assert_eq!(mem, sql, "seed={seed} step={step} {operation:?}");
            if left.is_err()
                && let Some(prior) = &previous
            {
                assert_eq!(
                    &mem, prior,
                    "an unsuccessful operation changed state: seed={seed} step={step}"
                );
            }
            previous = Some(mem);
            rows = next;
        }
    }
}

//! Apply reproducible interleavings of requests, starts, writes and ownership changes to
//! both stores. Compare their observable state after each transition.
#![cfg(feature = "mysql")]
#![allow(clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::cell::Cell;
use std::time::Duration;

use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestRunner};

use serde_json::{Value, json};
use stonetread_core::{
    Author, CancelTarget, ErrorCode, EventBatch, EventDraft, ExecutionScope, Fence, Fenced,
    Message, MessageQuery, NewRun, Release, RunFinish, RunQuery, RunRecord, RunRef, RunStartWrite,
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
    Cancel(CancelTarget),
}

fn quiet(_: &ThreadMoment) -> Vec<EventDraft> {
    Vec::new()
}

fn request(
    scope: &ExecutionScope,
    n: usize,
    rows: &[RunRecord],
    pick: &mut impl FnMut(usize) -> usize,
) -> Operation {
    let agent = format!("agent-{}", pick(2));
    let author = Author::new(format!("user-{}", pick(2)));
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
    if !rows.is_empty() && pick(3) == 0 {
        request.starts_after = Some(rows[pick(rows.len())].run_id.clone());
    }
    Operation::Request(Box::new(request))
}

fn choose(
    scope: &ExecutionScope,
    step: usize,
    rows: &[RunRecord],
    pick: &mut impl FnMut(usize) -> usize,
) -> Operation {
    if rows.is_empty() || step > 4 && pick(3) == 0 {
        return request(scope, step, rows, pick);
    }
    if let Some(live) = rows.iter().find(|r| r.status == RunStatus::Running) {
        return match if step <= 4 { step } else { pick(5) } {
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
        request(scope, step, rows, pick)
    } else {
        Operation::Start(queued[pick(queued.len())].run_ref())
    }
}

fn batch(run: &RunRef, fence: Fence) -> Vec<EventBatch> {
    vec![EventBatch {
        run: run.clone(),
        fence,
        events: vec![EventDraft::new("CUSTOM", json!({"fence": fence.write_seq}))],
    }]
}

async fn request_and_replay(store: &dyn Store, request: &NewRun) -> Result<Value, ErrorCode> {
    let code = |e: stonetread_core::Error| e.code();
    let result = store
        .request_run(request.clone(), &quiet)
        .await
        .map_err(code)?;
    // Losing the first response must neither append its message twice nor enqueue more work.
    let replay = store
        .request_run(request.clone(), &quiet)
        .await
        .map_err(code)?;
    assert_eq!(replay.stored, Vec::new());
    Ok(json!([
        format!("{:?}", result.how),
        result.run.run_id,
        replay.run.run_id
    ]))
}

async fn apply(store: &dyn Store, operation: &Operation) -> Result<Value, ErrorCode> {
    let code = |e: stonetread_core::Error| e.code();
    match operation {
        Operation::Request(request) => request_and_replay(store, request).await,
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
        Operation::Cancel(target) => {
            let result = store
                .cancel(target.clone(), Duration::from_secs(60), &quiet)
                .await
                .map_err(code)?;
            let ids = |runs: Vec<RunRef>| {
                let mut keys: Vec<_> = runs.into_iter().map(|r| r.run_id).collect();
                keys.sort_by(|a, b| a.as_str().cmp(b.as_str()));
                keys
            };
            Ok(json!([
                ids(result.requested),
                ids(result.cancelled),
                result.closed_questions,
                result.cancelled_calls
            ]))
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
                r.lease_owner,
                r.cancel_requested_at.is_some()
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

async fn compare(
    mysql: &dyn Store,
    scope: &ExecutionScope,
    steps: usize,
    mut generate: impl FnMut(usize, &[RunRecord]) -> Operation,
) {
    let memory = MemoryStore::new();
    let mut rows = Vec::new();
    let mut previous = None;
    for step in 0..steps {
        let operation = generate(step, &rows);
        let left = apply(&memory, &operation).await;
        let right = apply(mysql, &operation).await;
        assert_eq!(left, right, "{scope} step={step} {operation:?}");
        let (next, mem) = snapshot(&memory, scope).await;
        let (_, sql) = snapshot(mysql, scope).await;
        assert_eq!(mem, sql, "{scope} step={step} {operation:?}");
        if left.is_err()
            && let Some(prior) = &previous
        {
            assert_eq!(
                &mem, prior,
                "an unsuccessful operation changed state: {scope} step={step}"
            );
        }
        if let Operation::Cancel(CancelTarget::Thread(_)) = operation {
            assert!(left.is_ok());
            assert!(next.iter().all(|r| r.status != RunStatus::Queued
                && (r.status != RunStatus::Running || r.cancel_requested_at.is_some())));
        }
        previous = Some(mem);
        rows = next;
    }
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
    for seed in [7, 19, 61, 113] {
        let scope = ExecutionScope::from(format!("scope-{seed}").as_str());
        let mut rng = Sequence(seed);
        compare(&mysql, &scope, 48, |step, rows| {
            choose(&scope, step, rows, &mut |n| rng.choose(n))
        })
        .await;
    }
}

// One item per transition lets proptest shrink both the number and the parameters of
// operations. Resolve row references against the state reached by the smaller trace.
#[derive(Debug, Clone)]
enum Action {
    Advance([u8; 5]),
    Cancel(u8),
    CancelThread,
}

impl Action {
    fn resolve(&self, scope: &ExecutionScope, step: usize, rows: &[RunRecord]) -> Operation {
        match self {
            Self::CancelThread if !rows.is_empty() => {
                Operation::Cancel(CancelTarget::Thread(scope.clone()))
            }
            Self::Cancel(index) if !rows.is_empty() => {
                let run = rows[usize::from(*index) % rows.len()].run_ref();
                Operation::Cancel(CancelTarget::Run(run))
            }
            Self::Advance(choices) => {
                let mut choices = choices.iter();
                // Skip the forced five-step prefix of the fixed regression traces. At most
                // five choices: operation, agent, requester, dependency, predecessor.
                choose(scope, step + 5, rows, &mut |n| {
                    usize::from(*choices.next().unwrap()) % n
                })
            }
            // A trace that shrinks away its initial request still needs a valid first row.
            _ => request(scope, step, rows, &mut |_| 0),
        }
    }
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[test]
fn generated_queues_shrink_across_cancellations_and_handovers() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let Some(database) = runtime.block_on(TestDatabase::create("st_queue_prop")) else {
        return;
    };
    let mysql = database.store();
    let action = prop_oneof![
        8 => any::<[u8;5]>().prop_map(Action::Advance),
        2 => any::<u8>().prop_map(Action::Cancel),
        1 => Just(Action::CancelThread),
    ];
    let mut runner = TestRunner::new(Config {
        cases: 32,
        max_shrink_iters: 80,
        rng_seed: RngSeed::Fixed(1212),
        failure_persistence: None,
        ..Config::default()
    });
    let cases = Cell::new(0usize);
    let steps = Cell::new(0usize);
    runner
        .run(&prop::collection::vec(action, 1..=48), |trace| {
            // A unique scope also isolates each shrink attempt from the failed example.
            let scope = ExecutionScope::from(format!("prop-{}", cases.get()).as_str());
            cases.set(cases.get() + 1);
            steps.set(steps.get() + trace.len());
            runtime.block_on(compare(&mysql, &scope, trace.len(), |step, rows| {
                trace[step].resolve(&scope, step, rows)
            }));
            Ok(())
        })
        .unwrap();
    eprintln!(
        "matched {} cases and {} transitions",
        cases.get(),
        steps.get()
    );
}

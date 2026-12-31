//! Planning across independent task roots reuses the normal runtime and receipts.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{
    QuestionKind, TaskSnapshot,
    task::{TaskGraph, TaskNode, TaskPlan},
};
use stonetread::{TaskStatus as S, task::TaskAction as A, task::TaskObservation as O};

fn fork() -> TaskGraph {
    TaskGraph::new([
        TaskNode::new("publish").after(["check", "audit"]),
        TaskNode::new("check").after(["collect"]),
        TaskNode::new("audit").after(["collect"]),
        TaskNode::new("collect"),
        TaskNode::new("other"),
    ])
    .unwrap()
}

fn actions(plan: &TaskPlan) -> Vec<A> {
    plan.steps.iter().map(|s| s.action).collect()
}

#[test]
fn validates_nodes_and_prerequisites() {
    for invalid in [
        vec![],
        vec![TaskNode::new("")],
        vec![TaskNode::new("with spaces")],
        vec![TaskNode::new("a").exclusive("")],
        vec![TaskNode::new("a").exclusive("not valid")],
        vec![TaskNode::new("a").exclusive("x".repeat(129))],
        vec![TaskNode::new("a"), TaskNode::new("a")],
        vec![TaskNode::new("a").after(["absent"])],
        vec![TaskNode::new("a").after(["a"])],
        vec![TaskNode::new("a"), TaskNode::new("b").after(["a", "a"])],
        vec![
            TaskNode::new("a").after(["b"]),
            TaskNode::new("b").after(["a"]),
        ],
        vec![
            TaskNode::new("a"),
            TaskNode::new("b").after(["c", "a"]),
            TaskNode::new("c").after(["b"]),
        ],
    ] {
        assert!(TaskGraph::new(invalid).is_err());
    }
    let graph = fork();
    assert!(graph.contains("audit"));
    assert!(graph.requires("publish", "collect"));
    assert!(!graph.requires("check", "audit"));
    assert!(!graph.requires("publish", "publish"));
    assert!(!graph.requires("missing", "collect"));
    assert!(!graph.contains("missing"));
}

#[test]
fn counts_reservations_and_waits_before_selecting_starts() {
    let graph = fork();
    for busy in [
        O::reserved(),
        O::task(S::Queued),
        O::task(S::Running),
        O::task(S::Waiting),
        O::task(S::WaitingInput),
    ] {
        let observed = [
            ("collect", O::task(S::Completed)),
            ("other", busy),
            ("audit", O::pending()),
            ("check", O::pending()),
            ("publish", O::pending()),
        ];
        let plan = graph.plan(observed.clone(), 2).unwrap();
        assert_eq!(plan.active, 1);
        assert_eq!(
            actions(&plan),
            [A::Wait, A::Start, A::Wait, A::Settled, A::Wait]
        );
        assert!(plan.steps[2].ready);
        assert!(!plan.steps[0].ready);
        let paused = graph.plan(observed, 0).unwrap();
        assert_eq!(
            actions(&paused),
            [A::Wait, A::Wait, A::Wait, A::Settled, A::Wait]
        );
    }
    let plan = graph
        .plan(
            [
                ("collect", O::task(S::Completed)),
                ("check", O::pending().available(false)),
                ("audit", O::pending()),
                ("publish", O::pending()),
                ("other", O::pending()),
            ],
            1,
        )
        .unwrap();
    assert!(plan.steps[1].ready);
    assert_eq!(
        actions(&plan),
        [A::Wait, A::Wait, A::Start, A::Settled, A::Wait]
    );
}

#[test]
fn starts_one_available_node_per_exclusive_key() {
    let graph = TaskGraph::new([
        TaskNode::new("first").after(["prep"]).exclusive("scanner"),
        TaskNode::new("second").exclusive("scanner"),
        TaskNode::new("third").exclusive("scanner"),
        TaskNode::new("print").exclusive("printer"),
        TaskNode::new("prep"),
    ])
    .unwrap();
    assert!(!graph.requires("second", "first"));
    assert!(!graph.requires("first", "second"));
    let plan = |first, prep, limit| {
        graph
            .plan(
                [
                    ("prep", prep),
                    ("print", O::pending()),
                    ("third", O::pending()),
                    ("second", O::pending()),
                    ("first", first),
                ],
                limit,
            )
            .unwrap()
    };
    // Declaration order wins even when observation and topological orders differ.
    let done = O::task(S::Completed);
    let initial = plan(O::pending(), done.clone(), 3);
    assert_eq!(
        actions(&initial),
        [A::Start, A::Wait, A::Wait, A::Start, A::Settled]
    );
    assert!(initial.steps[1].ready);
    assert_eq!(initial.steps[1].blocked_by, None);
    assert_eq!(initial.active, 0);
    // Recover every in-flight task even if a previous host admitted two users
    // of the same resource. They occupy two global slots and leave no new scan.
    let recovered = graph
        .plan(
            [
                ("prep", done.clone()),
                ("first", O::pending()),
                ("second", O::reserved()),
                ("third", O::task(S::Running)),
                ("print", O::pending()),
            ],
            3,
        )
        .unwrap();
    assert_eq!(recovered.active, 2);
    assert_eq!(
        actions(&recovered),
        [A::Wait, A::Wait, A::Wait, A::Start, A::Settled]
    );
    assert_eq!(
        actions(&plan(O::pending().available(false), done.clone(), 1)),
        [A::Wait, A::Start, A::Wait, A::Wait, A::Settled]
    );
    assert_eq!(
        actions(&plan(O::pending().stop(true), done, 2)),
        [A::Skip, A::Start, A::Wait, A::Start, A::Settled]
    );
    assert_eq!(
        actions(&plan(O::pending(), O::pending(), 3)),
        [A::Wait, A::Start, A::Wait, A::Start, A::Start]
    );
}

#[test]
fn holds_keys_until_terminal_without_propagating_unrelated_failures() {
    let graph = TaskGraph::new([
        TaskNode::new("next").exclusive("scanner"),
        TaskNode::new("current").exclusive("scanner"),
        TaskNode::new("review").after(["current"]),
        TaskNode::new("print").exclusive("printer"),
    ])
    .unwrap();
    let snapshot = |current| {
        [
            ("next", O::pending()),
            ("current", current),
            ("review", O::pending()),
            ("print", O::pending()),
        ]
    };
    for busy in [
        O::reserved(),
        O::task(S::Queued),
        O::task(S::Running),
        O::task(S::Waiting),
        O::task(S::WaitingInput),
    ] {
        let state = snapshot(busy.clone().available(false));
        let live = graph.plan(state.clone(), 3).unwrap();
        assert_eq!(live.active, 1);
        assert_eq!(actions(&live), [A::Wait, A::Wait, A::Wait, A::Start]);
        let stopping = graph.plan(snapshot(busy.stop(true)), 2).unwrap();
        assert_eq!(actions(&stopping), [A::Wait, A::Cancel, A::Skip, A::Start]);
        assert_eq!(stopping.steps[0].blocked_by, None);
        assert_eq!(stopping.steps[2].blocked_by.as_deref(), Some("current"));
        let stop = graph.stop_all(state).unwrap();
        assert_eq!(actions(&stop), [A::Skip, A::Cancel, A::Skip, A::Skip]);
        assert!(!stop.is_settled());
    }
    for ended in [
        O::task(S::Failed),
        O::task(S::Cancelled),
        O::task(S::Expired),
        O::task(S::Completed).usable(false),
        O::skipped(),
    ] {
        let plan = graph.plan(snapshot(ended), 2).unwrap();
        assert_eq!(actions(&plan), [A::Start, A::Settled, A::Skip, A::Start]);
        assert_eq!(plan.active, 0);
    }
    let done = graph.plan(snapshot(O::task(S::Completed)), 3).unwrap();
    assert_eq!(actions(&done), [A::Start, A::Settled, A::Start, A::Start]);
}

#[test]
fn failure_and_withheld_results_propagate_without_rewriting_history() {
    let graph = fork();
    for lost in [
        O::task(S::Failed),
        O::task(S::Expired),
        O::task(S::Cancelled),
        O::skipped(),
        O::task(S::Completed).usable(false),
    ] {
        let plan = graph
            .plan(
                [
                    ("collect", lost),
                    ("check", O::task(S::Completed)),
                    ("audit", O::reserved()),
                    ("publish", O::pending()),
                    ("other", O::pending()),
                ],
                2,
            )
            .unwrap();
        assert_eq!(
            actions(&plan),
            [A::Skip, A::Settled, A::Cancel, A::Settled, A::Start]
        );
        assert_eq!(plan.steps[0].blocked_by.as_deref(), Some("check"));
        assert_eq!(plan.steps[1].status, Some(S::Completed));
        assert_eq!(plan.steps[2].blocked_by.as_deref(), Some("collect"));
        assert!(!plan.is_settled());
    }

    // A second worker may observe a withdrawn prerequisite after the join
    // started. Its running slot stays occupied until cancellation is confirmed.
    let join = |audit, publish| {
        graph
            .plan(
                [
                    ("collect", O::task(S::Completed)),
                    ("check", O::task(S::Completed)),
                    ("audit", audit),
                    ("publish", publish),
                    ("other", O::pending()),
                ],
                1,
            )
            .unwrap()
    };
    let ready = join(O::task(S::Completed), O::pending());
    assert_eq!(ready.steps[0].action, A::Start);
    let withheld = O::task(S::Completed).usable(false);
    let stopping = join(withheld.clone(), O::task(S::Running));
    assert_eq!(stopping.steps[0].action, A::Cancel);
    assert_eq!(stopping.steps[0].blocked_by.as_deref(), Some("audit"));
    assert_eq!(stopping.steps[4].action, A::Wait);
    let confirmed = join(withheld, O::task(S::Cancelled));
    assert_eq!(confirmed.steps[0].action, A::Settled);
    assert_eq!(confirmed.steps[4].action, A::Start);
}

#[test]
fn stop_requests_do_not_confirm_cancellation() {
    let graph = fork();
    let observed = [
        ("publish", O::pending()),
        ("check", O::task(S::Running).stop(true)),
        ("audit", O::pending()),
        ("collect", O::task(S::Completed)),
        ("other", O::reserved()),
    ];
    let one = graph.plan(observed.clone(), 2).unwrap();
    assert_eq!(
        actions(&one),
        [A::Skip, A::Cancel, A::Wait, A::Settled, A::Wait]
    );
    assert_eq!(one.active, 2);
    assert!(!one.is_settled());
    let all = graph.stop_all(observed).unwrap();
    assert_eq!(
        actions(&all),
        [A::Skip, A::Cancel, A::Skip, A::Settled, A::Cancel]
    );
    assert!(!all.is_settled());
    let done = graph
        .stop_all([
            ("collect", O::task(S::Completed)),
            ("check", O::task(S::Cancelled)),
            ("audit", O::skipped()),
            ("publish", O::skipped()),
            ("other", O::skipped()),
        ])
        .unwrap();
    assert!(done.is_settled());
    assert_eq!(done.active, 0);
    assert_eq!(actions(&done), [A::Settled; 5]);
}

#[test]
fn needs_one_observation_per_node() {
    let graph = TaskGraph::new([TaskNode::new("a"), TaskNode::new("b")]).unwrap();
    assert!(graph.plan([("a", O::pending())], 2).is_err());
    assert!(
        graph
            .plan([("a", O::pending()), ("a", O::reserved())], 2)
            .is_err()
    );
    assert!(
        graph
            .plan([("a", O::pending()), ("wrong", O::skipped())], 2)
            .is_err()
    );
    let stop = graph
        .plan([("a", O::pending().stop(true)), ("b", O::pending())], 1)
        .unwrap();
    assert_eq!(actions(&stop), [A::Skip, A::Start]);
}

#[test]
fn deep_graph_is_iterative() {
    let graph = TaskGraph::new((0..4096).rev().map(|i: usize| {
        TaskNode::new(i.to_string()).after(i.checked_sub(1).map(|n| n.to_string()))
    }))
    .unwrap();
    assert!(graph.requires("4095", "0"));
    let plan = graph
        .plan(
            (0..4096).map(|i| {
                (
                    i.to_string(),
                    if i == 0 {
                        O::task(S::Failed)
                    } else {
                        O::pending()
                    },
                )
            }),
            1,
        )
        .unwrap();
    assert_eq!(plan.steps[0].action, A::Skip);
    assert_eq!(plan.steps.last().unwrap().action, A::Settled);
}

async fn host(store: MemoryStore, model: &ScriptedProvider) -> Runtime {
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(2),
            ..stonetread::WorkerSettings::default()
        })
        .agent(
            Agent::builder("worker")
                .model("scripted:worker")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap()
}

// Recreate the graph from one observed root, including after a restart.
fn scanner_actions(current: &TaskSnapshot) -> Vec<A> {
    let graph = TaskGraph::new([
        TaskNode::new("photo").exclusive("flatbed"),
        TaskNode::new("cover").exclusive("flatbed"),
    ])
    .unwrap();
    let plan = graph
        .plan(
            [
                ("photo", O::pending()),
                ("cover", O::from_snapshot(current).unwrap()),
            ],
            2,
        )
        .unwrap();
    actions(&plan)
}

#[tokio::test]
async fn recovers_existing_roots_and_confirms_cancellation() {
    tokio::time::timeout(Duration::from_secs(20), recover())
        .await
        .unwrap();
}

async fn recover() {
    let graph = TaskGraph::new([
        TaskNode::new("first"),
        TaskNode::new("second").after(["first"]),
    ])
    .unwrap();
    let paused = Pause::new();
    let model = ScriptedProvider::new().script(
        "worker",
        [
            Reply::text("private result"),
            Reply::text("unpublished").pause_after(0, paused.clone()),
        ],
    );
    let store = MemoryStore::new();
    let origin = host(store.clone(), &model).await;
    let thread = ThreadId::generate();
    let by = Author::user("owner");
    let options = TaskOptions::new().task_timeout(Duration::from_secs(60));
    let submit = |rt: &Runtime| {
        let options = options.clone();
        let (thread, by, rt) = (thread.clone(), by.clone(), rt.clone());
        async move {
            rt.start_task(
                stonetread::TaskRequest::new(&thread, "worker", &by, "stable-1", "First")
                    .options(options),
            )
            .await
            .unwrap()
        }
    };
    let first = submit(&origin).await;
    assert_eq!(first.wait().await.unwrap().status, S::Completed);
    origin.shutdown().await;
    let resumed = host(store, &model).await;
    let mut watch = resumed.watch_tasks(&thread, &by).await.unwrap();
    let initial = watch.next().await.unwrap().unwrap();
    assert_eq!(initial.len(), 1);
    // A caller may reconcile a lost response with its original admission key.
    let replay = submit(&resumed).await;
    assert_eq!(replay.id(), first.id());
    let saved = O::from_snapshot(&initial[0]).unwrap();
    assert!(!format!("{saved:?}").contains("private result"));
    let mut child = initial[0].clone();
    child.parent_id = Some(first.id().into());
    assert!(O::from_snapshot(&child).is_err());
    assert!(
        graph
            .plan([("first", saved.clone()), ("second", saved.clone())], 2)
            .is_err()
    );
    let plan = graph
        .plan([("first", saved.clone()), ("second", O::pending())], 1)
        .unwrap();
    assert_eq!(actions(&plan), [A::Settled, A::Start]);
    let second = resumed
        .start_task(
            stonetread::TaskRequest::new(&thread, "worker", &by, "stable-2", "Second")
                .options(options),
        )
        .await
        .unwrap();
    paused.entered().await;
    let live = resumed.task_handle(&thread, second.id()).await.unwrap();
    // On reconnect, the new graph only needs the existing root's snapshot.
    assert_eq!(
        scanner_actions(&live.snapshot().await.unwrap()),
        [A::Wait, A::Wait]
    );
    let stop = graph
        .stop_all([
            ("first", saved.clone()),
            (
                "second",
                O::from_snapshot(&live.snapshot().await.unwrap()).unwrap(),
            ),
        ])
        .unwrap();
    assert_eq!(actions(&stop), [A::Settled, A::Cancel]);
    assert!(!stop.is_settled());
    live.cancel().await.unwrap();
    paused.release();
    let cancelled = live.wait().await.unwrap();
    assert_eq!(cancelled.status, S::Cancelled);
    assert_eq!(scanner_actions(&cancelled), [A::Start, A::Settled]);
    assert!(
        graph
            .stop_all([
                ("first", saved),
                ("second", O::from_snapshot(&cancelled).unwrap())
            ])
            .unwrap()
            .is_settled()
    );
    resumed.shutdown().await;
    model.assert_done();
}

/// Scan the approved page.
#[tool(approval)]
async fn scan(page: String) -> ToolResult<String> {
    Ok(page)
}

#[tokio::test]
async fn restores_exclusive_key_while_approval_is_pending() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let store = MemoryStore::new();
        let model = ScriptedProvider::new()
            .then(Reply::call("scan", serde_json::json!({"page":"cover"})))
            .then_text("Scanned.");
        let open = || {
            Runtime::builder()
                .store(store.clone())
                .model_provider(model.clone())
                .delegated_approvals(true)
                .agent(
                    Agent::builder("operator")
                        .model("scripted")
                        .collaboration(Collaboration::new())
                        .tool(scan)
                        .build()
                        .unwrap(),
                )
                .build()
        };
        let thread = ThreadId::generate();
        let by = Author::user("owner");
        let initial = open().await.unwrap();
        let task = initial
            .start_task(stonetread::TaskRequest::new(
                &thread,
                "operator",
                &by,
                "batch-1",
                "Scan cover",
            ))
            .await
            .unwrap();
        let questions = task.wait_for_questions(&by).await.unwrap().unwrap();
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].kind, QuestionKind::Approval);
        let before = task.snapshot().await.unwrap();
        assert_eq!(before.status, S::WaitingInput);
        assert_eq!(scanner_actions(&before), [A::Wait, A::Wait]);
        initial.shutdown().await;
        drop(task);
        drop(initial);

        let restored = open().await.unwrap();
        let task = restored.task_handle(&thread, &before.id).await.unwrap();
        assert_eq!(
            task.wait_for_questions(&by).await.unwrap().unwrap(),
            questions
        );
        let waiting = task.snapshot().await.unwrap();
        assert_eq!(waiting.status, S::WaitingInput);
        assert_eq!(scanner_actions(&waiting), [A::Wait, A::Wait]);
        restored
            .answer(&thread, [Answer::approve(&questions[0].id)], &by)
            .await
            .unwrap();
        let done = task.wait().await.unwrap();
        assert_eq!(done.status, S::Completed);
        assert_eq!(scanner_actions(&done), [A::Start, A::Settled]);
        let calls = task.tool_outcomes(&by).await.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].status, stonetread::ToolCallStatus::Succeeded);
        restored.shutdown().await;
        model.assert_done();
    })
    .await
    .unwrap();
}

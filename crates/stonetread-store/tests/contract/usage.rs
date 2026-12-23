//! The usage projection uses stored run totals, not repeated scheduler counters.
use super::Harness;
use super::build::{
    AGENT, KIM, LEE, OTHER_AGENT, POD_1, Writer, finish, new_run, none, quiet, running, start_by,
    subagent, thread,
};
use serde_json::json;
use stonetread_core::{
    Author, ExecutionScope, RunId, RunKind, RunStatus, RunTotals, StartOutcome, SubagentContext,
    SubagentParent, TaskStatus, TeamLink, TeamRecord, ThreadId, Usage,
};

/// An ordinary and an independent run may have the same ID. Only the linked
/// child belongs to the conversation. Unattributed and other requesters' runs
/// are excluded, even from the active flag.
pub async fn scoped_synchronous_runs_and_pending_wait(h: &Harness) {
    let id = ThreadId::from("t-1");
    let by = Author::new(KIM).name("Private name");
    let empty = h.store.thread_usage(&id, &by).await.unwrap();
    none(&empty.runs);
    none(&empty.tasks);
    let mut parent = running(h, "t-1", "same", AGENT, Some(KIM)).await;
    parent.call(&*h.store, "m-1", &["call-1"]).await;
    parent.park(&*h.store, vec![subagent("call-1")]).await;
    let mut done = finish(RunStatus::Succeeded);
    done.totals = RunTotals {
        steps: 1,
        usage: Usage::new(20, 7).cached_tokens(5),
    };
    parent.finish(&*h.store, done).await;
    let waiting = h.second.thread_usage(&id, &by).await.unwrap();
    assert!(waiting.active);
    assert_eq!(waiting.runs.len(), 1);
    assert_eq!(waiting.usage, Usage::new(20, 7).cached_tokens(5));
    assert!(
        !h.second
            .thread_usage(&id, &Author::new(LEE))
            .await
            .unwrap()
            .active
    );
    let mut child = new_run("t-1", "same", OTHER_AGENT, Some(KIM));
    child.scope = ExecutionScope::standalone(&child.run_id);
    child.request.subagent_parent = Some(SubagentParent::new(
        thread("t-1"),
        "same".into(),
        "call-1".into(),
        SubagentContext::Task,
    ));
    let child = h.store.request_run(child, &quiet).await.unwrap().run;
    let StartOutcome::Started(started) = h
        .second
        .start_run(&child.run_ref(), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("the child should start");
    };
    let live = h.store.thread_usage(&id, &by).await.unwrap();
    assert_eq!(live.runs.len(), 2);
    assert_eq!(live.runs[1].status, RunStatus::Running);
    assert_eq!(live.runs[1].usage, None);
    assert_eq!(live.usage, waiting.usage);
    let mut failed = finish(RunStatus::Failed);
    failed.totals = RunTotals {
        steps: 2,
        usage: Usage::new(4, 2).reasoning_tokens(1),
    };
    Writer::of(&started).finish(&*h.second, failed).await;
    let mut independent = new_run("t-1", "loose", AGENT, Some(KIM));
    independent.scope = ExecutionScope::standalone(&independent.run_id);
    h.store.request_run(independent, &quiet).await.unwrap();
    h.store
        .request_run(new_run("t-1", "anonymous", AGENT, None), &quiet)
        .await
        .unwrap();
    h.store
        .request_run(new_run("t-1", "other", AGENT, Some(LEE)), &quiet)
        .await
        .unwrap();
    let result = h.store.thread_usage(&id, &by).await.unwrap();
    // Only the parent reported cache reads. Preserve the known subset but
    // do not imply a cache miss for the failed child.
    let mut expected = Usage::new(20, 7).cached_tokens(5);
    expected.add(Usage::new(4, 2).reasoning_tokens(1));
    assert_eq!(result.usage, expected);
    assert_eq!(result.usage.input_tokens, 24);
    assert_eq!(result.usage.output_tokens, 9);
    assert_eq!(result.usage.reasoning_tokens, 1);
    assert_eq!(result.usage.cached_tokens, 5);
    assert_eq!(result.usage.cache_read(), None);
    assert_eq!(result.usage.cache_write(), None);
    assert_eq!(result.usage.uncached_input(), None);
    assert_eq!(result.runs.len(), 2);
    assert_eq!(result.runs[0].kind, RunKind::Thread);
    assert_eq!(result.runs[1].kind, RunKind::Subagent);
    assert_eq!(result.runs[1].status, RunStatus::Failed);
    assert_eq!(result.runs[1].steps, 2);
    assert_eq!(result.runs[1].parent_run_id, Some(RunId::from("same")));
    h.store
        .archive_thread(&thread("t-1"), &quiet)
        .await
        .unwrap();
    let archived = h.second.thread_usage(&id, &by).await.unwrap();
    assert!(!archived.active);
    assert_eq!(archived.usage, result.usage);
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    assert_eq!(h.second.thread_usage(&id, &by).await.unwrap(), empty);
}

fn record() -> TeamRecord {
    let mut jobs = json!({});
    for (id, parent) in [
        ("task", None),
        ("task.1", Some("task")),
        ("task.2", Some("task.1")),
    ] {
        jobs[id] = json!({"view":{
            "id":id, "instance_id":id, "root_id":"task", "parent_id":parent, "agent":AGENT,
            "status":"running", "requested_by": KIM, "input_tokens":999, "output_tokens":999,
            "instruction":"sensitive task input", "progress":["sensitive progress"], "result":"sensitive result"
        }, "mailbox":["sensitive report"]});
    }
    TeamRecord {
        root: "task".into(),
        thread: "t-1".into(),
        version: 0,
        active: true,
        state: json!({"by":{"id": KIM}, "jobs":jobs, "receipts":{"item":"sensitive data"}}),
    }
}

/// A logical task can outlive a run and the reconciler can lag the finish. Count
/// its real turns immediately. A child contributes to every ancestor once.
pub async fn team_status_and_tokens_do_not_depend_on_reconciliation(h: &Harness) {
    let team = record();
    let id = &team.thread;
    let by = Author::new(KIM);
    let teams = h.store.team_store().unwrap();
    assert!(teams.save_team(team.clone(), vec![], &quiet).await.unwrap());
    let pending = h.store.thread_usage(id, &by).await.unwrap();
    assert!(pending.active);
    assert_eq!(pending.tasks.len(), 3);
    none(&pending.runs);
    assert_eq!(pending.usage, Usage::default());
    assert_eq!(
        h.second.task_journal(id, "task.1", &by).await.unwrap(),
        pending.into_task_journal("task.1"),
    );
    for (task, turn, input) in [
        ("task", "task", 1),
        ("task.1", "task.1", 2),
        ("task.2", "task.2", 4),
        ("task.1", "follow", 8),
    ] {
        let mut request = new_run("t-1", turn, AGENT, Some(KIM));
        request.scope = ExecutionScope::standalone(&RunId::from(task));
        request.request.team = Some(TeamLink {
            thread: id.clone(),
            root: team.root.clone(),
            task: task.into(),
            instance: task.into(),
        });
        let run = teams
            .admit_team_run(request.clone(), 1, &quiet)
            .await
            .unwrap()
            .unwrap()
            .run;
        let StartOutcome::Started(started) = h
            .second
            .start_run(&run.run_ref(), start_by(POD_1))
            .await
            .unwrap()
        else {
            panic!("the task should start");
        };
        let live = h.store.task_journal(id, task, &by).await.unwrap().unwrap();
        assert!(live.unfinished);
        assert_eq!(live.run_ids.last().unwrap().as_str(), turn);
        let mut done = finish(RunStatus::Succeeded);
        done.totals = RunTotals {
            steps: 1,
            usage: Usage::new(input, 1),
        };
        Writer::of(&started).finish(&*h.second, done).await;
        teams
            .admit_team_run(request, 1, &quiet)
            .await
            .unwrap()
            .unwrap();
    }
    let report = h.second.thread_usage(id, &by).await.unwrap();
    assert_eq!(report.usage, Usage::new(15, 4));
    assert_eq!(report.runs.len(), 4);
    assert!(report.runs.iter().all(|r| r.kind == RunKind::Team));
    assert_eq!(report.tasks[0].usage, Usage::new(1, 1));
    assert_eq!(report.tasks[0].subtree_usage, report.usage);
    let task = h.store.task_usage(id, "task.1", &by).await.unwrap();
    assert_eq!(task.status, TaskStatus::Running);
    assert_eq!(task.run_ids, ["task.1", "follow"]);
    assert_eq!(task.usage, Usage::new(10, 2));
    assert_eq!(task.subtree_usage, Usage::new(14, 3));
    assert_eq!(task, report.tasks[1]);
    for key in ["task", "task.1", "task.2", "task.3", "Task.1", "missing"] {
        assert_eq!(
            h.second.task_journal(id, key, &by).await.unwrap(),
            report.clone().into_task_journal(key),
        );
    }
    let output = serde_json::to_string(&report).unwrap();
    assert!(!output.contains("sensitive"));
    assert!(!output.contains(KIM));
    let other = Author::new(KIM.to_uppercase());
    let hidden = h.store.thread_usage(id, &other).await.unwrap();
    assert!(!hidden.active);
    none(&hidden.tasks);
    none(&hidden.runs);
    let unauthorized = h.second.task_usage(id, "task.1", &other).await.unwrap_err();
    let absent = h.second.task_usage(id, "missing", &by).await.unwrap_err();
    assert_eq!(unauthorized.code(), absent.code());
    assert_eq!(unauthorized.message(), absent.message());
    assert_eq!(
        h.second.task_journal(id, "task.1", &other).await.unwrap(),
        None
    );
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    assert_eq!(
        h.second.task_journal(id, "task.1", &by).await.unwrap(),
        None
    );
}

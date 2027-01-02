//! The team journal, the revision guarding a reservation, and its private run scopes.
//! The two store handles in a harness act as independent workers.

use super::Harness;
use super::build::{
    AGENT, KIM, POD_1, Recorder, Writer, events, finish, new_run, none, quiet, said, start_by,
    thread,
};
use serde_json::json;
use std::time::Duration;
use stonetread_core::{
    CancelTarget, ErrorCode, ExecutionScope, MessageQuery, NewRun, RequestOutcome, RunId, RunRef,
    RunStatus, StartOutcome, TeamLink, TeamRecord, ThreadNews,
};

fn team(thread_id: &str, root: &str) -> TeamRecord {
    TeamRecord {
        root: root.into(),
        thread: thread_id.into(),
        version: 0,
        active: true,
        state: json!({"mailbox": [], "task": "research"}),
    }
}

fn task(team: &TeamRecord, instance: &str, run: &str) -> NewRun {
    let mut request = new_run(team.thread.as_str(), run, AGENT, Some(KIM));
    request.scope = ExecutionScope::standalone(&RunId::from(instance));
    request.messages.push(said(&format!("m-{run}"), run));
    request.request.team = Some(TeamLink {
        root: team.root.clone(),
        thread: team.thread.clone(),
        task: "research".into(),
        instance: instance.into(),
    });
    request
}

/// One of two workers wins the same revision. The loser emits no events and reloads
/// the winning mailbox before writing again.
pub async fn revision_guards_state_and_news(h: &Harness) {
    let a = h.store.team_store().unwrap();
    let b = h.second.team_store().unwrap();
    let seed = team("t-1", "root");
    assert!(a.save_team(seed.clone(), vec![], &quiet).await.unwrap());
    assert!(!b.save_team(seed.clone(), vec![], &quiet).await.unwrap());
    let mut first = a.team("root").await.unwrap().unwrap();
    let mut second = b.team("root").await.unwrap().unwrap();
    assert_eq!((first.version, second.version), (1, 1));
    first.state["mailbox"] = json!(["a"]);
    second.state["mailbox"] = json!(["b"]);
    let news = vec![ThreadNews::TaskChanged {
        id: "research".into(),
        root_id: seed.root.clone(),
        agent: AGENT.into(),
        status: "running".into(),
    }];
    let recorder = Recorder::default();
    let plan = recorder.news();
    let (one, two) = tokio::join!(
        a.save_team(first, news.clone(), &plan),
        b.save_team(second, news, &plan)
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_ne!(one, two);
    assert_eq!(recorder.moment().news.len(), 1);
    assert_eq!(events(h, "t-1").await.len(), 2);
    let loser = if one { b } else { a };
    let mut current = loser.team("root").await.unwrap().unwrap();
    assert_eq!(current.version, 2);
    assert_eq!(
        current.state["mailbox"],
        if one { json!(["a"]) } else { json!(["b"]) }
    );
    current.active = false;
    assert!(loser.save_team(current, vec![], &quiet).await.unwrap());
    assert!(a.teams(None, "", 10).await.unwrap().is_empty());
    let saved = b.teams(Some(&seed.thread), "", 10).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].version, 3);
    assert!(!saved[0].active);
    assert!(
        a.admit_team_run(task(&seed, "worker", "worker"), 3, &quiet)
            .await
            .unwrap()
            .is_none()
    );
}

/// A page may cross conversations or end in the middle of the next one.
/// Key comparisons stay byte exact. An unrelated or settled tree must not
/// change where a requested conversation resumes.
pub async fn selected_team_pages(h: &Harness) {
    let writer = h.store.team_store().unwrap();
    let reader = h.second.team_store().unwrap();
    for (thread, root) in [("b", "a"), ("B", "z"), ("b", "A"), ("other", "c")] {
        let mut row = team(thread, root);
        row.active = root != "A";
        assert!(writer.save_team(row, vec![], &quiet).await.unwrap());
    }
    let ids = ["B".into(), "b".into(), "unused".into()];
    let first = reader.teams_by_thread(&ids, None, 2).await.unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].root, "z");
    assert_eq!(first[1].root, "A");
    assert!(!first[1].active);
    let after = Some((&first[1].thread, first[1].root.as_str()));
    let last = reader.teams_by_thread(&ids, after, 2).await.unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].root, "a");
    assert_eq!(last[0].thread, ids[1]);
    assert!(
        reader
            .teams_by_thread(&ids, None, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        reader
            .teams_by_thread(&[], None, 1)
            .await
            .unwrap()
            .is_empty()
    );
}

pub async fn question_sequence_fences_the_snapshot(h: &Harness) {
    use stonetread_core::TeamMessage;
    let teams = h.store.team_store().unwrap();
    let row = team("room", "root");
    let message = said("question", "Hello").author(KIM);
    let question = |seq| {
        Some(TeamMessage::Question {
            message: &message,
            seq,
        })
    };
    assert!(
        !teams
            .save_team_with_message(row.clone(), vec![], &quiet, question(2))
            .await
            .unwrap()
    );
    assert!(teams.team("root").await.unwrap().is_none());
    assert_eq!(super::build::messages(h, "room").await.len(), 0);
    let recorder = Recorder::default();
    assert!(
        teams
            .save_team_with_message(row.clone(), vec![], &recorder.news(), question(1))
            .await
            .unwrap()
    );
    assert!(
        !teams
            .save_team_with_message(row, vec![], &quiet, question(1))
            .await
            .unwrap()
    );
    let stored = super::build::messages(h, "room").await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].seq, 1);
    assert_eq!(
        recorder.moment().news,
        [ThreadNews::Messages { messages: stored }]
    );
}

/// Publication must not become visible if writing the event plan fails, or
/// if another scheduler has already committed the same task revision.
pub async fn publication_commits_once_with_its_revision(h: &Harness) {
    use stonetread_core::{EventDraft, Message};
    let a = h.store.team_store().unwrap();
    let b = h.second.team_store().unwrap();
    let seed = team("room", "root");
    assert!(
        a.save_team_with_message(seed.clone(), vec![], &quiet, None)
            .await
            .unwrap()
    );
    let mut next = a.team("root").await.unwrap().unwrap();
    next.active = false;
    let public = Message::assistant("Final")
        .author(AGENT)
        .id("st-msg-task-root")
        .metadata("taskId", "root");
    let bad_plan =
        |_: &stonetread_core::ThreadMoment| vec![EventDraft::new("x".repeat(49), json!({}))];
    let err = a
        .save_team_with_message(
            next.clone(),
            vec![],
            &bad_plan,
            Some(stonetread_core::TeamMessage::Answer(&public)),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidArgument);
    assert_eq!(a.team("root").await.unwrap().unwrap().version, 1);
    assert_eq!(super::build::messages(h, "room").await.len(), 0);
    let recorder = Recorder::default();
    let plan = recorder.news();
    let (left, right) = tokio::join!(
        a.save_team_with_message(
            next.clone(),
            vec![],
            &plan,
            Some(stonetread_core::TeamMessage::Answer(&public))
        ),
        b.save_team_with_message(
            next,
            vec![],
            &plan,
            Some(stonetread_core::TeamMessage::Answer(&public))
        )
    );
    assert_ne!(left.unwrap(), right.unwrap());
    let stored = super::build::messages(h, "room").await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].message, public);
    assert_eq!(
        recorder.moment().news,
        [ThreadNews::Messages { messages: stored }]
    );
    assert_eq!(a.team("root").await.unwrap().unwrap().version, 2);
    assert_eq!(events(h, "room").await.len(), 2);
}

/// A publication cannot consume another team's reserved message ID.
pub async fn publication_matches_the_task_and_root(h: &Harness) {
    use stonetread_core::Message;
    let a = h.store.team_store().unwrap();
    assert!(
        a.save_team(team("room", "root"), vec![], &quiet)
            .await
            .unwrap()
    );
    let next = a.team("root").await.unwrap().unwrap();
    let public = Message::assistant("Final")
        .author(AGENT)
        .id("st-msg-task-root")
        .metadata("taskId", "root");
    // A stale or misrouted result must not reserve another task's message ID.
    for mismatched in [
        public
            .clone()
            .id("st-msg-task-other")
            .metadata("taskId", "other"),
        public.clone().metadata("taskId", "root.1"),
        public
            .clone()
            .id("st-msg-task-root.0")
            .metadata("taskId", "root.0"),
        public
            .clone()
            .id("st-msg-task-root.xyz")
            .metadata("taskId", "root.xyz"),
        Message::assistant("missing link")
            .id("st-msg-task-root")
            .author(AGENT),
        public
            .clone()
            .id("st-msg-task-rooted")
            .metadata("taskId", "rooted"),
    ] {
        let error = a
            .save_team_with_message(
                next.clone(),
                vec![],
                &quiet,
                Some(stonetread_core::TeamMessage::Answer(&mismatched)),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert_eq!(a.team("root").await.unwrap().unwrap().version, 1);
        assert_eq!(super::build::messages(h, "room").await.len(), 0);
    }
    // A separately authorized child can publish under the same root.
    let child = public.id("st-msg-task-root.1").metadata("taskId", "root.1");
    assert!(
        a.save_team_with_message(
            next,
            vec![],
            &quiet,
            Some(stonetread_core::TeamMessage::Answer(&child)),
        )
        .await
        .unwrap()
    );
    assert_eq!(super::build::messages(h, "room").await[0].message, child);
}

/// A stale attempt must fail even when another worker also changed the revision.
pub async fn only_a_live_writer_can_retry_a_revision_conflict(h: &Harness) {
    let active = super::build::running(h, "t-1", "foreground", AGENT, Some(KIM)).await;
    let teams = h.store.team_store().unwrap();
    assert!(
        teams
            .save_team(team("t-1", "root"), vec![], &quiet)
            .await
            .unwrap()
    );
    let stale = teams.team("root").await.unwrap().unwrap();
    let mut newer = stale.clone();
    newer.state["mailbox"] = json!(["updated"]);
    let other = h.second.team_store().unwrap();
    assert!(
        other
            .save_team(newer.clone(), vec![], &quiet)
            .await
            .unwrap()
    );

    let origin = Some((&active.run.run_id, active.fence.attempt));
    assert!(
        !teams
            .save_team_checked(stale.clone(), vec![], &quiet, origin)
            .await
            .unwrap()
    );
    let wrong_attempt = Some((&active.run.run_id, active.fence.attempt + 1));
    let error = teams
        .save_team_checked(stale, vec![], &quiet, wrong_attempt)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert!(std::error::Error::source(&error).is_none());
    h.advance(super::build::LEASE + Duration::from_secs(1));
    let expired = teams
        .save_team_checked(newer.clone(), vec![], &quiet, origin)
        .await
        .unwrap_err();
    assert_eq!(expired.code(), ErrorCode::InvalidArgument);
    assert!(std::error::Error::source(&expired).is_some_and(
        <dyn std::error::Error + 'static>::is::<stonetread_core::store::ExpiredTeamLease>
    ));
    let after = teams.team("root").await.unwrap().unwrap();
    assert_eq!(after.version, newer.version + 1);
    assert_eq!(after.state, newer.state);
}

/// A reservation survives loss of the first worker's reply. Its replacement attaches
/// to the same run, then admits a follow-up to the same private journal.
pub async fn another_worker_resumes_the_private_journal(h: &Harness) {
    let a = h.store.team_store().unwrap();
    let b = h.second.team_store().unwrap();
    let seed = team("t-1", "root");
    assert!(a.save_team(seed.clone(), vec![], &quiet).await.unwrap());
    let request = task(&seed, "worker", "worker");
    assert!(
        a.admit_team_run(request.clone(), 0, &quiet)
            .await
            .unwrap()
            .is_none()
    );
    let reserved = a
        .admit_team_run(request.clone(), 1, &quiet)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reserved.how, RequestOutcome::Queued);
    let recovered = b.teams(None, "", 1).await.unwrap().remove(0);
    assert_eq!(recovered.root, seed.root);
    assert!(b.teams(None, &recovered.root, 1).await.unwrap().is_empty());
    let same = b
        .admit_team_run(request.clone(), recovered.version, &quiet)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(same.how, RequestOutcome::Existing);
    assert_eq!(same.run.request.team, request.request.team);
    assert_eq!(
        h.second
            .run_event_range(&same.run.run_ref(), &KIM.into())
            .await
            .unwrap(),
        None
    );
    let StartOutcome::Started(started) = h
        .second
        .start_run(&same.run.run_ref(), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("the recovered task must be startable");
    };
    Writer::of(&started)
        .finish(&*h.second, finish(RunStatus::Succeeded))
        .await;
    assert!(b.save_team(recovered, vec![], &quiet).await.unwrap());
    let follow = task(&seed, "worker", "r-2");
    assert!(
        a.admit_team_run(follow.clone(), 1, &quiet)
            .await
            .unwrap()
            .is_none()
    );
    let second = a.admit_team_run(follow, 2, &quiet).await.unwrap().unwrap();
    assert_eq!(second.run.scope, same.run.scope);
    assert_eq!(second.run.run_id, "r-2");
    let history = h
        .second
        .messages(&MessageQuery::new(&same.run.scope))
        .await
        .unwrap();
    assert_eq!(
        history
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        ["worker", "r-2"]
    );
    none(&h.store.messages(&MessageQuery::new("t-1")).await.unwrap());
    // A follow-up neither replaces the original admission digest nor duplicates its input.
    let again = b.admit_team_run(request, 2, &quiet).await.unwrap().unwrap();
    assert_eq!(again.how, RequestOutcome::Existing);
    none(&again.stored);
}

/// Two workers saw a stop for the same initial turn. Between their writes a
/// follow-up was assigned to this instance, sharing only its private journal.
pub async fn a_delayed_stop_cannot_cancel_a_followup(h: &Harness) {
    let a = h.store.team_store().unwrap();
    let seed = team("t-1", "root");
    assert!(a.save_team(seed.clone(), vec![], &quiet).await.unwrap());
    let first = a
        .admit_team_run(task(&seed, "worker", "worker"), 1, &quiet)
        .await
        .unwrap()
        .unwrap()
        .run
        .run_ref();
    let stop = CancelTarget::Run(first.clone());
    let timeout = Duration::from_secs(60);
    let stopped = h.store.cancel(stop.clone(), timeout, &quiet).await.unwrap();
    assert_eq!(stopped.cancelled, [first]);
    let mut follow = task(&seed, "worker", "r-2");
    follow.request.team.as_mut().unwrap().task = "followup".into();
    let next = a
        .admit_team_run(follow, 1, &quiet)
        .await
        .unwrap()
        .unwrap()
        .run
        .run_ref();
    let late = h.second.cancel(stop, timeout, &quiet).await.unwrap();
    assert_eq!(late, stonetread_core::CancelOutcome::default());
    assert_eq!(
        h.store.run(&next).await.unwrap().unwrap().status,
        RunStatus::Queued
    );
}

/// A team link cannot be passed through ordinary admission. An active reservation
/// also belongs to exactly one thread and cannot start work after archival.
pub async fn admission_needs_the_current_open_team(h: &Harness) {
    let store = h.store.team_store().unwrap();
    let seed = team("t-1", "root");
    assert!(store.save_team(seed.clone(), vec![], &quiet).await.unwrap());
    let request = task(&seed, "worker", "worker");
    let mut forged = request.clone();
    forged.scope = thread("t-1");
    for invalid in [request.clone(), forged] {
        let error = h.store.request_run(invalid, &quiet).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
    }
    let normal = new_run("other", "r-1", AGENT, Some(KIM));
    let invalid = store
        .admit_team_run(normal.clone(), 1, &quiet)
        .await
        .unwrap_err();
    assert_eq!(invalid.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        h.store.request_run(normal, &quiet).await.unwrap().how,
        RequestOutcome::Queued
    );
    let wrong = team("other", "root");
    assert!(
        !store
            .save_team(wrong.clone(), vec![], &quiet)
            .await
            .unwrap()
    );
    assert!(
        store
            .admit_team_run(task(&wrong, "worker", "worker"), 1, &quiet)
            .await
            .unwrap()
            .is_none()
    );
    h.second
        .archive_thread(&thread("t-1"), &quiet)
        .await
        .unwrap();
    let error = store.admit_team_run(request, 1, &quiet).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadArchived);
    let error = store
        .save_team(team("t-1", "late"), vec![], &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadArchived);
    // Stopping an existing task can need more than one revision after the archive.
    let mut current = store.team("root").await.unwrap().unwrap();
    current.state["stop"] = json!(true);
    assert!(store.save_team(current, vec![], &quiet).await.unwrap());
    let error = store
        .admit_team_run(task(&seed, "worker", "worker"), 2, &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadArchived);
    assert!(
        h.store
            .run(&RunRef::threadless(RunId::from("worker")))
            .await
            .unwrap()
            .is_none()
    );
}

/// A team cannot reuse another operation's journal, even if the instance id is valid.
pub async fn admission_checks_the_instance_owner(h: &Harness) {
    let a = h.store.team_store().unwrap();
    let b = h.second.team_store().unwrap();
    let seed = team("t-1", "root");
    let other = team("t-2", "other");
    assert!(a.save_team(seed.clone(), vec![], &quiet).await.unwrap());
    assert!(b.save_team(other.clone(), vec![], &quiet).await.unwrap());
    let mut ordinary = new_run("t-1", "ordinary", AGENT, Some(KIM));
    ordinary.scope = ExecutionScope::standalone(&ordinary.run_id);
    h.store.request_run(ordinary, &quiet).await.unwrap();
    let owned = task(&seed, "worker", "worker");
    a.admit_team_run(owned.clone(), 1, &quiet)
        .await
        .unwrap()
        .unwrap();
    let mut public = owned.clone();
    public.scope = thread("t-1");
    for request in [
        public,
        task(&other, "worker", "r-other"),
        task(&seed, "ordinary", "r-1"),
        task(&seed, "missing", "r-2"),
    ] {
        let error = b.admit_team_run(request, 1, &quiet).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
    }
    let history = h
        .store
        .messages(&MessageQuery::new(&owned.scope))
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].content, "worker");
}

/// The ordinary queue must also recheck the parent after a reservation was made.
pub async fn archived_team_reservations_never_start(h: &Harness) {
    let teams = h.store.team_store().unwrap();
    let seed = team("t-1", "root");
    assert!(teams.save_team(seed.clone(), vec![], &quiet).await.unwrap());
    let run = teams
        .admit_team_run(task(&seed, "worker", "worker"), 1, &quiet)
        .await
        .unwrap()
        .unwrap()
        .run
        .run_ref();
    assert_eq!(
        h.second.startable_runs(1).await.unwrap(),
        std::slice::from_ref(&run)
    );
    h.store
        .archive_thread(&thread("t-1"), &quiet)
        .await
        .unwrap();
    none(&h.second.startable_runs(1).await.unwrap());
    assert!(
        !h.second
            .thread_activity(&run.scope)
            .await
            .unwrap()
            .startable
    );
    assert_eq!(
        h.second.start_run(&run, start_by(POD_1)).await.unwrap(),
        StartOutcome::NotStartable(stonetread_core::NotStartable::ThreadClosed)
    );
}

/// The conversation tombstone remains, but the team records and all private
/// journals are removed in bounded chunks, even if another worker finishes the purge.
pub async fn purging_removes_only_the_owning_threads_teams(h: &Harness) {
    let a = h.store.team_store().unwrap();
    let b = h.second.team_store().unwrap();
    let seed = team("t-1", "one");
    for record in [seed.clone(), team("t-1", "two"), team("t-2", "three")] {
        assert!(a.save_team(record, vec![], &quiet).await.unwrap());
    }
    let run = a
        .admit_team_run(task(&seed, "worker", "worker"), 1, &quiet)
        .await
        .unwrap()
        .unwrap()
        .run
        .run_ref();
    let thread = thread("t-1");
    h.second.delete_thread(&thread, &quiet).await.unwrap();
    let error = a
        .admit_team_run(task(&seed, "another", "another"), 1, &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadDeleted);
    assert!(h.store.purge_thread(&thread, 1).await.unwrap());
    assert_eq!(b.teams(Some(&seed.thread), "", 10).await.unwrap().len(), 2);
    for _ in 0..16 {
        if !h.second.purge_thread(&thread, 1).await.unwrap() {
            break;
        }
    }
    assert!(!h.store.purge_thread(&thread, 1).await.unwrap());
    assert!(a.team("one").await.unwrap().is_none());
    assert!(b.team("two").await.unwrap().is_none());
    assert!(a.team("three").await.unwrap().is_some());
    assert!(h.store.run(&run).await.unwrap().is_none());
    none(
        &h.second
            .messages(&MessageQuery::new(&run.scope))
            .await
            .unwrap(),
    );
}

/// A different worker can stop the foreground after `start_tool_calls` has
/// returned and before the launch or instruction reaches the team transaction.
pub async fn late_foreground_commands_cannot_launch_or_mutate_teams(h: &Harness) {
    let active = super::build::running(h, "t-1", "foreground", AGENT, Some(KIM)).await;
    let teams = h.store.team_store().unwrap();
    let origin = Some((&active.run.run_id, active.fence.attempt));
    let row = team("t-1", "original");
    let stale = Some((&active.run.run_id, active.fence.attempt + 1));
    assert!(
        teams
            .save_team_checked(row.clone(), vec![], &quiet, stale)
            .await
            .is_err()
    );
    assert!(
        teams
            .save_team_checked(row, vec![], &quiet, origin)
            .await
            .unwrap()
    );
    let previous = teams.team("original").await.unwrap().unwrap();
    h.second
        .cancel(
            CancelTarget::Thread(thread("t-1")),
            Duration::from_secs(60),
            &quiet,
        )
        .await
        .unwrap();
    let before = events(h, "t-1").await;
    for mut write in [previous.clone(), team("t-1", "late")] {
        write.state["change"] = json!(true);
        assert!(
            teams
                .save_team_checked(write, vec![], &quiet, origin)
                .await
                .is_err()
        );
    }
    assert!(teams.team("late").await.unwrap().is_none());
    let unchanged = teams.team("original").await.unwrap().unwrap();
    assert_eq!(unchanged.version, previous.version);
    assert_eq!(unchanged.state, previous.state);
    assert_eq!(events(h, "t-1").await, before);
}

pub async fn parity_a_late_finish_cannot_restore_a_purged_childs_state(h: &Harness) {
    let teams = h.store.team_store().unwrap();
    let seed = team("parent", "root");
    assert!(teams.save_team(seed.clone(), vec![], &quiet).await.unwrap());
    let run = teams
        .admit_team_run(task(&seed, "worker", "worker"), 1, &quiet)
        .await
        .unwrap()
        .unwrap()
        .run
        .run_ref();
    let StartOutcome::Started(row) = h.store.start_run(&run, start_by(POD_1)).await.unwrap() else {
        panic!("expected start")
    };
    h.second
        .delete_thread(&thread("parent"), &quiet)
        .await
        .unwrap();
    assert!(h.second.purge_thread(&thread("parent"), 1).await.unwrap());
    // Only the first event has gone. A previously fenced finish can still arrive.
    let mut done = finish(RunStatus::Cancelled);
    done.state = Some(json!({"stale":true}));
    Writer::of(&row).finish(&*h.store, done).await;
    assert_eq!(h.second.scope_state(&run.scope).await.unwrap(), None);
    super::build::purge_all(h, "parent", 1).await;
    assert_eq!(h.second.scope_state(&run.scope).await.unwrap(), None);
    let heads = h
        .second
        .thread_heads(std::slice::from_ref(&run.scope))
        .await
        .unwrap();
    assert!(heads[0].deleted_at.is_some());
}

pub async fn keyed_steering_lost_revision_does_not_claim_the_id(h: &Harness) {
    use stonetread_core::{Author, TeamSteer};
    let a = h.store.team_store().unwrap();
    let b = h.second.team_store().unwrap();
    let seed = team("room", "first");
    assert!(a.save_team(seed, vec![], &quiet).await.unwrap());
    let stale = b.team("first").await.unwrap().unwrap();
    assert!(a.save_team(stale.clone(), vec![], &quiet).await.unwrap());
    let by = Author::new(KIM);
    let old = TeamSteer {
        by: &by,
        request_id: "edit",
        target: "first",
        text: "old",
    };
    assert!(
        !b.save_team_with_steer(stale, vec![], &quiet, old)
            .await
            .unwrap()
    );
    let mut current = a.team("first").await.unwrap().unwrap();
    current.state["mailbox"] = json!(["new"]);
    let new = TeamSteer { text: "new", ..old };
    assert!(
        a.save_team_with_steer(current.clone(), vec![], &quiet, new)
            .await
            .unwrap()
    );
    let saved = b.team("first").await.unwrap().unwrap();
    assert!(
        b.save_team_with_steer(current, vec![], &quiet, new)
            .await
            .unwrap()
    );
    assert_eq!(
        b.save_team_with_steer(saved.clone(), vec![], &quiet, old)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        a.team("first").await.unwrap().unwrap().version,
        saved.version
    );
}

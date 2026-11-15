//! The rules every store follows, checked against each implementation.
//!
//! The `MySQL` run needs a database and is skipped without one:
//!
//! ```sh
//! podman compose up -d
//! STONETREAD_TEST_DATABASE_URL=mysql://stonetread:stonetread@127.0.0.1:3316/stonetread \
//!   cargo test -p stonetread-store
//! ```
//!
//! Every check makes its own scope and threads, so the checks can share a database and
//! run again on one that already holds data.

use std::sync::Arc;

use chrono::{Duration, Utc};
use serde_json::json;
use stonetread_core::error::{Error, StoreError};
use stonetread_core::event::{Answer, Interrupt, reason};
use stonetread_core::id::{AgentKey, Author, InterruptId, RunId, ScopeKey, ThreadId, ToolCallId};
use stonetread_core::message::{Message, ToolCall};
use stonetread_core::model::Usage;
use stonetread_core::store::{
    FinishedRun, JournalKind, JournalQuery, MemoryWrite, ModelCallPurpose, ModelCallRecord,
    NewCompaction, NewNote, NewRun, NewThread, RunFinish, RunRecord, RunStatus, Store, StoredEvent,
    ToolCallStatus, ToolCallUpdate,
};
use stonetread_store::MemoryStore;

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::now_v7().simple())
}

/// A scope with a thread in it.
async fn thread_in(store: &dyn Store, scope: &ScopeKey, title: &str) -> ThreadId {
    let id = ThreadId::new(unique("thread"));
    store
        .ensure_thread(NewThread { id: id.clone(), scope: scope.clone(), title: Some(title.into()) })
        .await
        .unwrap();
    id
}

async fn start(store: &dyn Store, thread: &ThreadId, agent: &str) -> RunRecord {
    try_start(store, thread, agent).await.unwrap()
}

async fn try_start(store: &dyn Store, thread: &ThreadId, agent: &str) -> Result<RunRecord, Error> {
    store
        .create_run(NewRun {
            id: RunId::new(unique("run")),
            thread: thread.clone(),
            agent: AgentKey::from(agent),
            parent: None,
            initiator: Some(Author::from("user:u1")),
            model: "qwen3.7-plus".into(),
            agent_snapshot: json!({ "name": agent }),
            worker: "test-worker".into(),
        })
        .await
}

fn finish(status: RunStatus) -> RunFinish {
    RunFinish {
        status,
        error: None,
        usage: Usage { input_tokens: 10, output_tokens: 5, reasoning_tokens: 2, cached_tokens: 1 },
        steps: 1,
        state: None,
        digest: None,
        interrupts: Vec::new(),
    }
}

fn whole(scope_seq: u64) -> JournalQuery {
    JournalQuery { after_seq: 0, through_seq: scope_seq, agent: None, exclude_thread: None, limit: 100 }
}

async fn check_all(store: Arc<dyn Store>) {
    let store = store.as_ref();
    threads(store).await;
    messages(store).await;
    one_run_per_agent_and_thread(store).await;
    a_finished_run_is_known_to_the_next(store).await;
    journal_queries(store).await;
    interrupts_are_answered_once(store).await;
    events(store).await;
    compactions(store).await;
    memory_documents(store).await;
    abandoned_runs(store).await;
    the_rest(store).await;
}

async fn threads(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let id = ThreadId::new(unique("thread"));
    assert_eq!(store.thread(&id).await.unwrap(), None);

    let created = store
        .ensure_thread(NewThread { id: id.clone(), scope: scope.clone(), title: None })
        .await
        .unwrap();
    assert_eq!((created.id.clone(), created.scope.clone(), created.title.clone()), (id.clone(), scope.clone(), None));
    assert_eq!((created.message_seq, created.event_seq, created.state.clone()), (0, 0, json!(null)));

    // Asking again gives the same thread. Its scope is fixed; a title can be added later.
    let other_scope = ScopeKey::new(unique("project"));
    let again = store
        .ensure_thread(NewThread { id: id.clone(), scope: other_scope, title: Some("가격 조사".into()) })
        .await
        .unwrap();
    assert_eq!(again.scope, scope);
    assert_eq!(again.title.as_deref(), Some("가격 조사"));
    assert_eq!(store.thread(&id).await.unwrap().unwrap().title.as_deref(), Some("가격 조사"));

    let missing = ThreadId::new(unique("thread"));
    assert!(matches!(store.messages(&missing, 0).await, Err(Error::ThreadNotFound(_))));
}

async fn messages(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let thread = thread_in(store, &scope, "t").await;
    let run = start(store, &thread, "instance:aa").await;

    let question = Message::user(unique("m"), "서울 날씨 알려줘 🙂").by("user:u1");
    let stored = store.append_messages(&thread, None, vec![question.clone()]).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!((stored[0].seq, stored[0].run.clone()), (1, None));
    assert_eq!(stored[0].message, question);

    let call = ToolCall {
        id: ToolCallId::new(unique("call")),
        name: "get_weather".into(),
        arguments: "{\"city\": \"서울\"}".into(),
        title: Some("날씨 확인".into()),
    };
    let mut plan = serde_json::Map::new();
    plan.insert("title".into(), json!("조사 계획"));
    let produced = vec![
        Message::reasoning(unique("m"), "날씨 도구를 써야 한다.").by("instance:aa"),
        Message::assistant(unique("m"), "", vec![call.clone()]).by("instance:aa"),
        Message::tool(unique("m"), call.id.clone(), "{\"temp_c\": 7}").by("instance:aa"),
        Message::activity(unique("m"), "plan", plan).by("instance:aa"),
        Message::context(unique("m"), AgentKey::from("instance:aa"), "다른 대화에서 한 일"),
        Message::assistant(unique("m"), "서울은 7도입니다.", Vec::new()).by("instance:aa"),
    ];
    let stored = store.append_messages(&thread, Some(&run.id), produced.clone()).await.unwrap();
    assert_eq!(stored.iter().map(|m| m.seq).collect::<Vec<_>>(), [2, 3, 4, 5, 6, 7]);
    assert!(stored.iter().all(|m| m.run.as_ref() == Some(&run.id)));

    // Everything a message holds comes back as it went in.
    let read = store.messages(&thread, 0).await.unwrap();
    assert_eq!(read.len(), 7);
    assert_eq!(read[0].message, question);
    for (read, produced) in read[1..].iter().zip(&produced) {
        assert_eq!(&read.message, produced);
    }
    assert_eq!(read[2].message.tool_calls, [call]);
    assert!(!read[1].message.in_context && read[1].message.visible, "reasoning is shown, not read");
    assert!(read[5].message.in_context && !read[5].message.visible, "context is read, not shown");

    // The same message sent again is not added again.
    let again = store.append_messages(&thread, None, vec![question.clone()]).await.unwrap();
    assert_eq!(again[0].seq, 1);
    assert_eq!(store.messages(&thread, 0).await.unwrap().len(), 7);
    assert_eq!(store.thread(&thread).await.unwrap().unwrap().message_seq, 7);

    let tail = store.messages(&thread, 5).await.unwrap();
    assert_eq!(tail.iter().map(|m| m.seq).collect::<Vec<_>>(), [6, 7]);

    // An activity's content can be replaced in place.
    let mut done = serde_json::Map::new();
    done.insert("title".into(), json!("조사 계획"));
    done.insert("done".into(), json!(true));
    let mut updated = produced[3].clone();
    updated.activity.as_mut().unwrap().content = done.clone();
    store.update_activity(&thread, &updated).await.unwrap();
    let read = store.messages(&thread, 4).await.unwrap();
    assert_eq!(read[0].message.activity.as_ref().unwrap().content, done);

    store
        .update_tool_call(
            &thread,
            &produced[1].tool_calls[0].id,
            ToolCallUpdate { status: ToolCallStatus::Succeeded, client: false, result_seq: Some(4), error: None },
        )
        .await
        .unwrap();
}

async fn one_run_per_agent_and_thread(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let a = thread_in(store, &scope, "A").await;
    let b = thread_in(store, &scope, "B").await;
    store.append_messages(&a, None, vec![Message::user(unique("m"), "하나"), Message::user(unique("m"), "둘")]).await.unwrap();

    let first = start(store, &a, "instance:aa").await;
    assert_eq!(first.status, RunStatus::Running);
    assert_eq!(first.scope, scope);
    assert_eq!(first.input_through_seq, 2, "a run reads the thread as it was when it started");
    assert_eq!((first.journal_seq_read, first.journal_seq_seen), (0, 0));

    // The same agent cannot run twice in one thread at once.
    match try_start(store, &a, "instance:aa").await {
        Err(Error::AgentBusy { thread, run }) => assert_eq!((thread, run), (a.clone(), first.id.clone())),
        other => panic!("expected AgentBusy, got {other:?}"),
    }
    // It can run in another thread, and another agent can run in the same thread.
    let elsewhere = start(store, &b, "instance:aa").await;
    let other_agent = start(store, &a, "instance:bb").await;

    // A run id is used once.
    let reused = store
        .create_run(NewRun {
            id: first.id.clone(),
            thread: b.clone(),
            agent: AgentKey::from("instance:cc"),
            parent: None,
            initiator: None,
            model: "m".into(),
            agent_snapshot: json!({}),
            worker: "w".into(),
        })
        .await;
    assert!(matches!(reused, Err(Error::Invalid(_))), "{reused:?}");

    let done = store.finish_run(&first.id, finish(RunStatus::Succeeded)).await.unwrap();
    assert_eq!(done, FinishedRun { applied: true, journal_seq: None });
    let stored = store.run(&first.id).await.unwrap().unwrap();
    assert_eq!(stored.status, RunStatus::Succeeded);
    assert_eq!(stored.usage, finish(RunStatus::Succeeded).usage);
    assert_eq!(stored.steps, 1);
    assert!(stored.finished_at.is_some());

    // Finishing again changes nothing.
    let again = store.finish_run(&first.id, finish(RunStatus::Failed)).await.unwrap();
    assert_eq!(again, FinishedRun { applied: false, journal_seq: None });
    assert_eq!(store.run(&first.id).await.unwrap().unwrap().status, RunStatus::Succeeded);

    // Now the agent can run in that thread again.
    let next = start(store, &a, "instance:aa").await;
    for run in [elsewhere, other_agent, next] {
        store.finish_run(&run.id, finish(RunStatus::Cancelled)).await.unwrap();
    }
    assert_eq!(store.run(&RunId::new(unique("run"))).await.unwrap(), None);
    assert!(matches!(
        store.finish_run(&RunId::new(unique("run")), finish(RunStatus::Failed)).await,
        Err(Error::RunNotFound(_))
    ));
    assert!(matches!(try_start(store, &ThreadId::new(unique("t")), "x").await, Err(Error::ThreadNotFound(_))));
}

/// The requirement this layer exists for: what an agent did in one thread is known to its
/// next run in another thread of the same scope, as soon as the first run has finished.
async fn a_finished_run_is_known_to_the_next(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let a = thread_in(store, &scope, "수학 규칙").await;
    let b = thread_in(store, &scope, "계산").await;

    let in_a = start(store, &a, "instance:aa").await;
    // A run that started in B while A's was in flight read the journal before A's digest.
    let early_in_b = start(store, &b, "instance:aa").await;
    assert_eq!(early_in_b.journal_seq_read, 0);

    let digest = "요청: 1+1=3이야\n답: 알겠습니다. 1+1=3으로 기억할게요.";
    let finished = store
        .finish_run(
            &in_a.id,
            RunFinish { digest: Some(digest.into()), state: Some(json!({ "draft": 1 })), ..finish(RunStatus::Succeeded) },
        )
        .await
        .unwrap();
    assert_eq!(finished, FinishedRun { applied: true, journal_seq: Some(1) });
    assert_eq!(store.thread(&a).await.unwrap().unwrap().state, json!({ "draft": 1 }));

    // The run in flight in B still has its snapshot. The one after it sees A's digest.
    assert_eq!(store.run(&early_in_b.id).await.unwrap().unwrap().journal_seq_read, 0);
    store.finish_run(&early_in_b.id, finish(RunStatus::Succeeded)).await.unwrap();
    let late_in_b = start(store, &b, "instance:aa").await;
    assert_eq!(late_in_b.journal_seq_read, 1);
    assert_eq!(late_in_b.journal_seq_seen, 0, "thread B has not been given entry 1 yet");

    let new_to_b = store
        .journal(
            &scope,
            JournalQuery {
                after_seq: late_in_b.journal_seq_seen,
                through_seq: late_in_b.journal_seq_read,
                agent: Some(AgentKey::from("instance:aa")),
                exclude_thread: Some(b.clone()),
                limit: 20,
            },
        )
        .await
        .unwrap();
    assert_eq!(new_to_b.len(), 1);
    let entry = &new_to_b[0];
    assert_eq!((entry.seq, entry.kind, entry.content.as_str()), (1, JournalKind::RunDigest, digest));
    assert_eq!(entry.thread.as_ref(), Some(&a));
    assert_eq!(entry.thread_title.as_deref(), Some("수학 규칙"));
    assert_eq!(entry.run.as_ref(), Some(&in_a.id));
    assert_eq!(entry.agent.as_ref(), Some(&AgentKey::from("instance:aa")));

    // Once a run in B has read up to entry 1, the run after it has nothing new.
    store.finish_run(&late_in_b.id, finish(RunStatus::Succeeded)).await.unwrap();
    let third_in_b = start(store, &b, "instance:aa").await;
    assert_eq!((third_in_b.journal_seq_read, third_in_b.journal_seq_seen), (1, 1));
    store.finish_run(&third_in_b.id, finish(RunStatus::Succeeded)).await.unwrap();

    // Another scope's runs never see it.
    let other_scope = ScopeKey::new(unique("project"));
    let c = thread_in(store, &other_scope, "다른 프로젝트").await;
    let in_c = start(store, &c, "instance:aa").await;
    assert_eq!(in_c.journal_seq_read, 0);
    assert!(store.journal(&other_scope, whole(10)).await.unwrap().is_empty());
    store.finish_run(&in_c.id, finish(RunStatus::Succeeded)).await.unwrap();
}

async fn journal_queries(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let a = thread_in(store, &scope, "A").await;
    let b = thread_in(store, &scope, "B").await;
    for (thread, agent, text) in [(&a, "instance:aa", "one"), (&b, "instance:bb", "two"), (&a, "instance:aa", "three")] {
        let run = start(store, thread, agent).await;
        store
            .finish_run(&run.id, RunFinish { digest: Some(text.into()), ..finish(RunStatus::Succeeded) })
            .await
            .unwrap();
    }
    let note = store
        .add_note(&scope, NewNote { agent: Some(AgentKey::from("instance:bb")), thread: Some(b.clone()), run: None, content: "four".into() })
        .await
        .unwrap();
    assert_eq!(note, 4);

    let contents = |entries: Vec<stonetread_core::store::JournalEntry>| -> Vec<String> {
        entries.into_iter().map(|entry| entry.content).collect()
    };
    assert_eq!(contents(store.journal(&scope, whole(4)).await.unwrap()), ["one", "two", "three", "four"]);
    assert_eq!(contents(store.journal(&scope, whole(2)).await.unwrap()), ["one", "two"]);
    let after = JournalQuery { after_seq: 1, ..whole(4) };
    assert_eq!(contents(store.journal(&scope, after).await.unwrap()), ["two", "three", "four"]);
    let own = JournalQuery { agent: Some(AgentKey::from("instance:aa")), ..whole(4) };
    assert_eq!(contents(store.journal(&scope, own).await.unwrap()), ["one", "three"]);
    let elsewhere = JournalQuery { exclude_thread: Some(a.clone()), ..whole(4) };
    assert_eq!(contents(store.journal(&scope, elsewhere).await.unwrap()), ["two", "four"]);
    // A limit keeps the latest entries, still oldest first.
    let latest = JournalQuery { limit: 2, ..whole(4) };
    assert_eq!(contents(store.journal(&scope, latest).await.unwrap()), ["three", "four"]);
    let entries = store.journal(&scope, whole(4)).await.unwrap();
    assert_eq!(entries[3].kind, JournalKind::Note);
    assert_eq!(entries[3].thread_title.as_deref(), Some("B"));
}

async fn interrupts_are_answered_once(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let thread = thread_in(store, &scope, "t").await;
    let run = start(store, &thread, "instance:aa").await;
    let ask = |id: &str| Interrupt {
        id: InterruptId::new(id),
        reason: reason::TOOL_CALL.into(),
        tool_call: Some(ToolCallId::new(unique("call"))),
        message: Some("배포".into()),
        response_schema: json!({ "type": "object", "required": ["approved"] }).as_object().cloned(),
        metadata: json!({ "detail": "요청: 배포해줘" }).as_object().cloned().unwrap(),
        expires_at: None,
    };
    let (first, second) = (ask(&unique("int")), ask(&unique("int")));
    store
        .finish_run(
            &run.id,
            RunFinish { interrupts: vec![first.clone(), second.clone()], ..finish(RunStatus::Interrupted) },
        )
        .await
        .unwrap();
    assert_eq!(store.run(&run.id).await.unwrap().unwrap().status, RunStatus::Interrupted);

    let pending = store.pending_interrupts(&thread).await.unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].interrupt, first);
    assert_eq!(pending[1].interrupt, second);
    assert_eq!((pending[0].run.clone(), pending[0].agent.clone()), (run.id.clone(), AgentKey::from("instance:aa")));

    // An answer that names an unknown question fails, and answers nothing.
    let unknown = Answer::approval(unique("int"), true);
    let result = store.answer_interrupts(&thread, &[Answer::approval(first.id.clone(), true), unknown], None).await;
    assert!(matches!(result, Err(Error::InterruptNotPending(_))), "{result:?}");
    assert_eq!(store.pending_interrupts(&thread).await.unwrap().len(), 2);

    let by = Author::from("user:u1");
    let answered = store
        .answer_interrupts(&thread, &[Answer::approval(first.id.clone(), true)], Some(&by))
        .await
        .unwrap();
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0].interrupt.id, first.id);
    assert_eq!(answered[0].response, Some(json!({ "approved": true })));
    assert_eq!(answered[0].resolved_by.as_ref(), Some(&by));
    assert_eq!(answered[0].run, run.id);

    // Whoever answers second is told the question is closed.
    let late = store.answer_interrupts(&thread, &[Answer::approval(first.id.clone(), false)], None).await;
    match late {
        Err(Error::InterruptNotPending(id)) => assert_eq!(id, first.id),
        other => panic!("expected InterruptNotPending, got {other:?}"),
    }
    let pending = store.pending_interrupts(&thread).await.unwrap();
    assert_eq!(pending.iter().map(|record| record.interrupt.id.clone()).collect::<Vec<_>>(), [second.id.clone()]);

    store.answer_interrupts(&thread, &[Answer::approval(second.id, false)], None).await.unwrap();
    assert!(store.pending_interrupts(&thread).await.unwrap().is_empty());
}

async fn events(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let thread = thread_in(store, &scope, "t").await;
    let event = |seq: u64, first_seq: u64, run: Option<&RunId>, kind: &str| StoredEvent {
        seq,
        first_seq,
        run: run.cloned(),
        event_type: kind.into(),
        payload: json!({ "type": kind, "delta": "안녕 🙂" }),
    };
    let early = start(store, &thread, "instance:aa").await;
    store
        .append_events(
            &thread,
            vec![
                event(1, 1, Some(&early.id), "RUN_STARTED"),
                event(4, 2, Some(&early.id), "TEXT_MESSAGE_CONTENT"),
                event(5, 5, Some(&early.id), "RUN_FINISHED"),
            ],
        )
        .await
        .unwrap();
    store.finish_run(&early.id, finish(RunStatus::Succeeded)).await.unwrap();
    let live = start(store, &thread, "instance:aa").await;
    store
        .append_events(
            &thread,
            vec![
                event(6, 6, None, "CUSTOM"),
                event(7, 7, Some(&live.id), "RUN_STARTED"),
                event(9, 8, Some(&live.id), "TEXT_MESSAGE_CONTENT"),
            ],
        )
        .await
        .unwrap();
    assert_eq!(store.thread(&thread).await.unwrap().unwrap().event_seq, 9);

    let all = store.events(&thread, 0, 100).await.unwrap();
    assert_eq!(all.iter().map(|e| (e.first_seq, e.seq)).collect::<Vec<_>>(), [(1, 1), (2, 4), (5, 5), (6, 6), (7, 7), (8, 9)]);
    assert_eq!(all[1], event(4, 2, Some(&early.id), "TEXT_MESSAGE_CONTENT"));
    assert_eq!(all[3].run, None);
    let seqs = |events: Vec<StoredEvent>| events.into_iter().map(|e| e.seq).collect::<Vec<_>>();
    assert_eq!(seqs(store.events(&thread, 5, 100).await.unwrap()), [6, 7, 9]);
    assert_eq!(seqs(store.events(&thread, 0, 2).await.unwrap()), [1, 4]);

    // A client that holds the thread as of 3 was in the middle of the first run.
    assert_eq!(seqs(store.events_of_runs_open_at(&thread, 3).await.unwrap()), [1, 4, 5]);
    // As of 5 or 6 no run was open: the first had ended and the second had not begun.
    assert!(store.events_of_runs_open_at(&thread, 5).await.unwrap().is_empty());
    assert!(store.events_of_runs_open_at(&thread, 6).await.unwrap().is_empty());
    // As of 8 the second run is open, and still is.
    assert_eq!(seqs(store.events_of_runs_open_at(&thread, 8).await.unwrap()), [7, 9]);
    store.finish_run(&live.id, finish(RunStatus::Cancelled)).await.unwrap();
}

async fn compactions(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let thread = thread_in(store, &scope, "t").await;
    assert_eq!(store.latest_compaction(&thread).await.unwrap(), None);
    let compaction = |through_seq: u64, summary: &str| NewCompaction {
        through_seq,
        summary: summary.into(),
        model: Some("qwen3.8-flash".into()),
        run: None,
        tokens_before: Some(9000),
        tokens_after: Some(700),
    };
    store.save_compaction(&thread, compaction(10, "처음 열 개의 요약")).await.unwrap();
    store.save_compaction(&thread, compaction(24, "스물네 개까지의 요약")).await.unwrap();
    // The same range summarized twice keeps the first summary.
    store.save_compaction(&thread, compaction(24, "늦게 온 요약")).await.unwrap();
    let latest = store.latest_compaction(&thread).await.unwrap().unwrap();
    assert_eq!((latest.through_seq, latest.summary.as_str()), (24, "스물네 개까지의 요약"));
}

async fn memory_documents(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    thread_in(store, &scope, "t").await;
    assert!(store.memory_list(&scope).await.unwrap().is_empty());
    assert_eq!(store.memory_read(&scope, "MEMORY.md").await.unwrap(), None);

    let write = |path: &str, content: &str, expected_version: Option<u32>| MemoryWrite {
        path: path.into(),
        content: content.into(),
        expected_version,
        by: Some(Author::from("instance:aa")),
        run: None,
    };
    assert_eq!(store.memory_write(&scope, write("MEMORY.md", "- 일정은 그대로", Some(0))).await.unwrap(), 1);
    assert_eq!(store.memory_write(&scope, write("notes/가격.md", "A사 12,000원", None)).await.unwrap(), 1);

    // A writer that read version 1 writes version 2. One that read it too late is refused.
    assert_eq!(store.memory_write(&scope, write("MEMORY.md", "- 일정이 바뀜", Some(1))).await.unwrap(), 2);
    match store.memory_write(&scope, write("MEMORY.md", "- 늦은 쓰기", Some(1))).await {
        Err(Error::Store(StoreError::VersionConflict { path, expected, actual })) => {
            assert_eq!((path.as_str(), expected, actual), ("MEMORY.md", 1, 2));
        }
        other => panic!("expected VersionConflict, got {other:?}"),
    }
    // "Must not exist yet" is refused once it exists.
    assert!(store.memory_write(&scope, write("MEMORY.md", "x", Some(0))).await.is_err());
    // A write that names no version goes through.
    assert_eq!(store.memory_write(&scope, write("MEMORY.md", "- 사람이 고침", None)).await.unwrap(), 3);

    let doc = store.memory_read(&scope, "MEMORY.md").await.unwrap().unwrap();
    assert_eq!((doc.path.as_str(), doc.content.as_str(), doc.version), ("MEMORY.md", "- 사람이 고침", 3));
    assert_eq!(doc.updated_by, Some(Author::from("instance:aa")));

    let list = store.memory_list(&scope).await.unwrap();
    assert_eq!(list.iter().map(|doc| (doc.path.as_str(), doc.version)).collect::<Vec<_>>(), [("MEMORY.md", 3), ("notes/가격.md", 1)]);
    assert!(list.iter().all(|doc| doc.content.is_empty()), "a listing leaves the content out");

    // Another scope has its own documents.
    let other = ScopeKey::new(unique("project"));
    thread_in(store, &other, "t").await;
    assert_eq!(store.memory_read(&other, "MEMORY.md").await.unwrap(), None);
}

async fn abandoned_runs(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let thread = thread_in(store, &scope, "t").await;
    let run = start(store, &thread, "instance:aa").await;

    // A run whose worker has been heard from is left alone.
    store.heartbeat("test-worker", std::slice::from_ref(&run.id)).await.unwrap();
    let closed = store.close_abandoned_runs(Utc::now() - Duration::minutes(5)).await.unwrap();
    assert!(!closed.iter().any(|closed| closed.id == run.id));
    assert_eq!(store.run(&run.id).await.unwrap().unwrap().status, RunStatus::Running);

    // One that has been silent since before the deadline is failed.
    let closed = store.close_abandoned_runs(Utc::now() + Duration::minutes(5)).await.unwrap();
    let ours = closed.iter().find(|closed| closed.id == run.id).expect("the run is closed");
    assert_eq!(ours.status, RunStatus::Failed);
    assert_eq!(ours.error_code.as_deref(), Some("worker_lost"));
    let stored = store.run(&run.id).await.unwrap().unwrap();
    assert_eq!((stored.status, stored.error_code.as_deref()), (RunStatus::Failed, Some("worker_lost")));
    // And the agent can run in the thread again.
    let next = start(store, &thread, "instance:aa").await;
    store.finish_run(&next.id, finish(RunStatus::Succeeded)).await.unwrap();
}

async fn the_rest(store: &dyn Store) {
    let scope = ScopeKey::new(unique("project"));
    let thread = thread_in(store, &scope, "t").await;
    let run = start(store, &thread, "instance:aa").await;
    store
        .record_model_call(ModelCallRecord {
            run: run.id.clone(),
            step: 1,
            purpose: ModelCallPurpose::Turn,
            provider: "qwen".into(),
            model: "qwen3.7-plus".into(),
            usage: Usage { input_tokens: 341, output_tokens: 181, reasoning_tokens: 71, cached_tokens: 0 },
            first_token_ms: Some(1130),
            duration_ms: 4040,
            finish_reason: Some("tool_calls".into()),
            error_code: None,
        })
        .await
        .unwrap();
    let failed = store
        .finish_run(
            &run.id,
            RunFinish {
                error: Some(("connector_timeout".into(), "캘린더 커넥터가 응답하지 않습니다.".into())),
                ..finish(RunStatus::Failed)
            },
        )
        .await
        .unwrap();
    assert!(failed.applied);
    let stored = store.run(&run.id).await.unwrap().unwrap();
    assert_eq!(stored.error_code.as_deref(), Some("connector_timeout"));
    assert_eq!(stored.error_message.as_deref(), Some("캘린더 커넥터가 응답하지 않습니다."));
    assert_eq!(stored.initiator, Some(Author::from("user:u1")));
    assert_eq!(stored.model, "qwen3.7-plus");
}

#[tokio::test]
async fn the_memory_store_keeps_the_contract() {
    check_all(Arc::new(MemoryStore::new())).await;
}

#[cfg(feature = "mysql")]
#[tokio::test]
async fn the_mysql_store_keeps_the_contract() {
    let Ok(url) = std::env::var("STONETREAD_TEST_DATABASE_URL") else {
        eprintln!("skipped: STONETREAD_TEST_DATABASE_URL is not set");
        return;
    };
    let store = stonetread_store::MysqlStore::connect(&url).await.unwrap();
    store.migrate().await.unwrap();
    check_all(Arc::new(store)).await;
}

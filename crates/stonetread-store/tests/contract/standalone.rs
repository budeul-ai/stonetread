//! Admission, execution, and isolation of a run without a conversation.

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Answer, Author, CancelTarget, ErrorCode, ExecutionScope, GrantLookup, GrantQuery, Message,
    MessageQuery, NewRun, Release, Remember, RequestOutcome, RunId, RunQuery, RunRef, RunStatus,
    RunSummaryQuery, StartOutcome, ThreadId, ThreadInput,
};

use super::Harness;
use super::build::{
    AGENT, KIM, LEASE, LEE, OTHER_AGENT, POD_1, POD_2, Recorder, Writer, approval_remembering,
    draft, ending_on, finish, new_run, none, quiet, said, start_by, thread,
};

fn standalone(id: &str, message: Message) -> NewRun {
    let mut request = new_run(id, id, AGENT, Some(KIM));
    request.scope = ExecutionScope::standalone(&request.run_id);
    request.messages.push(message);
    request
}

pub async fn host_invocations_reserve_one_private_input_and_refuse_conflicting_replays(
    h: &Harness,
) {
    let invoke = |edition: u64| {
        stonetread_core::ToolInvocation::new(
            "copy",
            AGENT,
            Author::user("reader"),
            "folio",
            json!({"edition":edition}),
        )
        .unwrap()
    };
    let input = invoke(1);
    let root = input.root_id().clone();
    let scope = ExecutionScope::standalone(&root);
    assert!(h.store.tool_invocation(&root).await.unwrap().is_none());
    assert_eq!(
        h.second
            .thread_heads(std::slice::from_ref(&scope))
            .await
            .unwrap()
            .len(),
        0
    );
    let (one, two) = tokio::join!(
        h.store.request_tool_invocation(input.clone(), &quiet),
        h.second.request_tool_invocation(input.clone(), &quiet),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    let run = one.run.run_ref();
    assert_eq!(run, two.run.run_ref());
    assert_eq!(run, RunRef::threadless(&root));
    let by = input.requested_by();
    assert_eq!(h.second.run_event_range(&run, by).await.unwrap(), None);
    assert_ne!(one.how, two.how);
    assert_eq!(
        h.store.tool_invocation(&root).await.unwrap(),
        Some(input.clone())
    );
    assert!(
        h.store
            .thread(&ExecutionScope::from(&ThreadId::from(root.as_str())))
            .await
            .unwrap()
            .is_none()
    );
    let changed = invoke(2);
    assert_eq!(changed.root_id(), &root);
    assert_eq!(
        h.second
            .request_tool_invocation(changed, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert!(
        h.store
            .request_run(standalone(root.as_str(), Message::user("other")), &quiet)
            .await
            .is_err()
    );
    assert_eq!(h.second.tool_invocation(&root).await.unwrap(), Some(input));
    let stale = stonetread_core::ToolInvocation::new(
        "expired",
        AGENT,
        Author::user("reader"),
        "folio",
        json!({}),
    )
    .unwrap()
    .expires_at(h.store.now().await.unwrap());
    assert!(
        h.second
            .request_tool_invocation(stale.clone(), &quiet)
            .await
            .is_err()
    );
    assert_eq!(
        h.store.tool_invocation(stale.root_id()).await.unwrap(),
        None
    );
    assert_eq!(
        h.store
            .thread_heads(&[ExecutionScope::standalone(stale.root_id())])
            .await
            .unwrap()
            .len(),
        0
    );
    assert!(
        h.store
            .run(&RunRef::threadless(stale.root_id()))
            .await
            .unwrap()
            .is_none()
    );
}

pub async fn standalone_runs_have_private_input_and_independent_leases(h: &Harness) {
    let named = thread("same-id");
    let first = standalone("same-id", said("known", "private"));
    let scope = first.scope.clone();
    let first = h.store.request_run(first, &quiet).await.unwrap();
    let second = h
        .store
        .request_run(
            standalone("different-id", said("known", "separate")),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(first.how, RequestOutcome::Queued);
    assert_eq!(second.how, RequestOutcome::Queued);
    assert_eq!(first.last_message_seq, 1);
    assert_eq!(second.last_message_seq, 1);
    assert!(h.store.thread(&scope).await.unwrap().is_none());
    assert!(h.store.thread(&named).await.unwrap().is_none());
    assert_eq!(
        h.store.conversation(&scope).await.unwrap_err().code(),
        ErrorCode::ThreadNotFound,
    );
    none(&h.store.runs(&RunQuery::new(&named)).await.unwrap());
    none(&h.store.messages(&MessageQuery::new(&named)).await.unwrap());

    let mut ordinary = new_run("same-id", "same-id", AGENT, Some(KIM));
    ordinary.messages.push(said("known", "public"));
    let ordinary = h.store.request_run(ordinary, &quiet).await.unwrap();
    assert_eq!(ordinary.how, RequestOutcome::Queued);
    let first = first.run.run_ref();
    let second = second.run.run_ref();
    let ordinary = ordinary.run.run_ref();
    let startable = h.store.startable_runs(10).await.unwrap();
    for run in [&first, &second, &ordinary] {
        assert!(startable.contains(run));
        assert!(matches!(
            h.store.start_run(run, start_by(POD_1)).await.unwrap(),
            StartOutcome::Started(_)
        ));
        let range = h
            .second
            .run_event_range(run, &KIM.into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(range.head.scope, run.scope);
    }

    let public = h.store.conversation(&named).await.unwrap();
    assert_eq!(public.messages.len(), 1);
    assert_eq!(public.messages[0].content, "public");
    let private = h.store.messages(&MessageQuery::new(&scope)).await.unwrap();
    assert_eq!(private.len(), 1);
    assert_eq!(private[0].content, "private");
    assert_eq!(h.store.runs(&RunQuery::new(&named)).await.unwrap().len(), 1);
    assert_eq!(h.store.run(&first).await.unwrap().unwrap().scope, scope);
    assert_eq!(
        h.store
            .archive_thread(&scope, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadNotFound
    );
    assert_eq!(
        h.store
            .delete_thread(&scope, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadNotFound,
    );
    assert!(!h.store.purge_thread(&scope, 5).await.unwrap());
}

pub async fn standalone_admission_replays_or_rejects_the_original_immutable_input(h: &Harness) {
    let recorder = Recorder::default();
    let plan = recorder.news();
    let request = standalone("once", Message::user("do it").metadata("source", "api"));
    let mut duplicate = request.clone();
    duplicate.messages.push(duplicate.messages[0].clone());
    assert_eq!(
        h.store
            .request_run(duplicate, &plan)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert!(
        h.store
            .run(&RunRef::threadless("once"))
            .await
            .unwrap()
            .is_none()
    );
    let first = h.store.request_run(request.clone(), &plan).await.unwrap();

    let mut again = request.clone();
    again.messages[0].id = "new-delivery-id".into();
    again.request.client_tools = Some(Vec::new());
    let replay = h.second.request_run(again, &plan).await.unwrap();
    assert_eq!(replay.how, RequestOutcome::Existing);
    assert_eq!(replay.run, first.run);
    none(&replay.stored);
    assert_eq!(replay.last_message_seq, 1);

    let mut changed_author = request.clone();
    changed_author.requested_by = Some(Author::new(LEE));
    let mut changed_agent = request.clone();
    changed_agent.agent = OTHER_AGENT.into();
    let mut changed_content = request.clone();
    changed_content.messages[0].content.push('!');
    let mut changed_metadata = request.clone();
    changed_metadata.messages[0]
        .metadata
        .insert("source".into(), json!("screen"));
    let mut changed_options = request.clone();
    changed_options.request.skills.push("editor".to_owned());
    let mut starts_after = request.clone();
    starts_after.starts_after = Some(RunId::from("after"));
    for different in [
        changed_author,
        changed_agent,
        changed_content,
        changed_metadata,
        changed_options,
        starts_after,
    ] {
        assert_eq!(
            h.second
                .request_run(different, &plan)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    let stored = h
        .store
        .messages(&MessageQuery::new(&request.scope))
        .await
        .unwrap();
    assert_eq!(stored, first.stored);
    assert_eq!(recorder.moments().len(), 1);
}

pub async fn standalone_takeover_reuses_the_fenced_journal_and_hides_conversation_summaries(
    h: &Harness,
) {
    let request = standalone("recover", said("input", "remember me"));
    let scope = request.scope.clone();
    let run = h
        .store
        .request_run(request.clone(), &quiet)
        .await
        .unwrap()
        .run
        .run_ref();
    let StartOutcome::Started(first) = h.store.start_run(&run, start_by(POD_1)).await.unwrap()
    else {
        panic!("standalone run must start");
    };
    let mut original = Writer::of(&first);
    original.flush(&*h.store, vec![draft("CUSTOM")]).await;
    h.store
        .release_run(&run, POD_1, first.attempt, Release::HandOver)
        .await
        .unwrap();
    assert_eq!(
        h.second
            .expired_leases(Duration::ZERO, 10)
            .await
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&run),
    );
    let taken = h
        .second
        .take_over(&run, POD_2, LEASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(taken.attempt, first.attempt + 1);
    assert_eq!(taken.write_seq, original.fence.write_seq);
    let mut writer = Writer::of(&taken);
    let mut finished = finish(RunStatus::Succeeded);
    finished.state = Some(json!({"scope": "private"}));
    finished.messages.push(Message::assistant("remembered"));
    finished.summary = Some(("remember me".into(), "remembered".into()));
    writer.finish(&*h.second, finished).await;

    assert_eq!(
        h.store.scope_state(&scope).await.unwrap(),
        Some(json!({"scope": "private"}))
    );
    assert!(
        h.store
            .scope_state(&thread("recover"))
            .await
            .unwrap()
            .is_none()
    );
    let replay = h.store.request_run(request, &quiet).await.unwrap();
    assert_eq!(replay.run.status, RunStatus::Succeeded);
    none(&replay.stored);
    none(
        &h.store
            .run_summaries(&RunSummaryQuery::new())
            .await
            .unwrap(),
    );
    let journal = h.store.events(&scope, 0, None, 10).await.unwrap();
    assert_eq!(
        journal
            .iter()
            .map(|event| event.event_type.as_str())
            .collect::<Vec<_>>(),
        ["RUN_STARTED", "CUSTOM", "RUN_FINISHED"]
    );
    assert!(
        journal
            .iter()
            .all(|event| event.run_id.as_ref() == Some(&run.run_id))
    );
    none(
        &h.store
            .events(&thread("recover"), 0, None, 10)
            .await
            .unwrap(),
    );
}

pub async fn standalone_input_and_cancel_cannot_create_a_scope(h: &Harness) {
    let run = RunRef::threadless("missing");
    let scope = run.scope.clone();
    let input = ThreadInput::new(scope.clone()).messages([said("message", "unknown")]);
    assert_eq!(
        h.store
            .record_input(input, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::RunNotFound
    );
    let mut response = ThreadInput::new(scope.clone()).by(KIM);
    response.client_tools = Some(Vec::new());
    assert_eq!(
        h.store
            .record_response(response, AGENT.into(), RunId::generate(), &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument,
    );
    assert_eq!(
        h.store
            .cancel(CancelTarget::Run(run), Duration::from_secs(60), &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::RunNotFound,
    );
    none(&h.store.thread_heads(&[scope]).await.unwrap());
}

pub async fn a_remembered_standalone_approval_stays_in_its_execution_scope(h: &Harness) {
    let root = h
        .store
        .request_run(standalone("approval", Message::user("send it")), &quiet)
        .await
        .unwrap()
        .run;
    let browser = stonetread_core::model::ToolSpec::builder("client")
        .description("browser tool")
        .parameters(json!({"type":"object"}))
        .build();
    let forbidden = ThreadInput::new(root.scope.clone()).client_tools([browser]);
    assert_eq!(
        h.store
            .record_input(forbidden, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    let StartOutcome::Started(started) = h
        .store
        .start_run(&root.run_ref(), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("standalone run must start before asking for approval");
    };
    let mut writer = Writer::of(&started);
    writer.call(&*h.store, "assistant", &["call"]).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![approval_remembering("call", "send_mail", false)]),
        )
        .await;
    let answer = ThreadInput::new(&root.scope)
        .by(KIM)
        .answers([Answer::approve("call").remember(Remember::Thread)]);
    let continued = h
        .second
        .record_input(answer, &quiet)
        .await
        .unwrap()
        .continued;
    assert_eq!(continued.len(), 1);
    assert_eq!(continued[0].continues.as_ref(), Some(&root.run_id));
    assert_eq!(continued[0].scope, root.scope);
    assert!(
        h.store
            .startable_runs(10)
            .await
            .unwrap()
            .contains(&continued[0].run_ref())
    );

    let mut lookup = GrantLookup {
        agent_instance: None,
        agent: AGENT.into(),
        key: "send_mail".into(),
        account: None,
        account_owner: None,
        target: None,
        requested_by: Some(KIM.into()),
        scope: root.scope.clone(),
    };
    let grant = h.store.find_grant(&lookup).await.unwrap().unwrap();
    assert_eq!(
        h.second
            .grant_approver(&root.scope, &grant.agent, grant.id)
            .await
            .unwrap(),
        Some(Author::new(KIM))
    );
    assert!(
        h.second
            .grant_approver(&root.scope, &OTHER_AGENT.into(), grant.id)
            .await
            .unwrap()
            .is_none()
    );
    lookup.scope = thread("approval");
    assert!(
        h.second
            .grant_approver(&lookup.scope, &grant.agent, grant.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(h.store.find_grant(&lookup).await.unwrap().is_none());
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
    none(
        &h.store
            .grants(&GrantQuery::new().thread(&ThreadId::from("approval")))
            .await
            .unwrap(),
    );
}

pub async fn two_standalone_admissions_with_the_same_id_store_input_once(h: &Harness) {
    let first = standalone("one-admission", Message::user("same work"));
    let second = standalone("one-admission", Message::user("same work"));
    let scope = first.scope.clone();
    let (first, second) = tokio::join!(
        h.store.request_run(first, &quiet),
        h.second.request_run(second, &quiet)
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.run, second.run);
    assert_eq!(first.stored.len() + second.stored.len(), 1);
    assert!(matches!(
        (first.how, second.how),
        (RequestOutcome::Queued, RequestOutcome::Existing)
            | (RequestOutcome::Existing, RequestOutcome::Queued)
    ));
    assert_eq!(
        h.store
            .messages(&MessageQuery::new(&scope))
            .await
            .unwrap()
            .len(),
        1
    );
}

pub async fn concurrent_conflicting_standalone_admissions_keep_only_the_winner(h: &Harness) {
    let first = standalone("conflicting-admission", Message::user("first"));
    let second = standalone("conflicting-admission", Message::user("second"));
    let scope = first.scope.clone();
    let (first, second) = tokio::join!(
        h.store.request_run(first, &quiet),
        h.second.request_run(second, &quiet),
    );
    let (winner, loser) = match (first, second) {
        (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
        (first, second) => panic!("one admission must win: {first:?}, {second:?}"),
    };
    assert_eq!(winner.how, RequestOutcome::Queued);
    assert_eq!(loser.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        h.store.messages(&MessageQuery::new(&scope)).await.unwrap(),
        winner.stored,
    );
}

pub async fn standalone_retention_respects_the_cutoff_and_reserves_the_root(h: &Harness) {
    let root = RunId::from("old-operation");
    let request = standalone(root.as_str(), said("u", "old input"));
    let run = RunRef::threadless(&root);
    h.store.request_run(request.clone(), &quiet).await.unwrap();
    let now = h.store.now().await.unwrap();
    let cutoff = now + time::Duration::DAY;
    assert!(!h.store.purge_standalone(&root, cutoff, 1).await.unwrap());
    let StartOutcome::Started(started) = h.store.start_run(&run, start_by(POD_1)).await.unwrap()
    else {
        panic!("expected a start")
    };
    let mut writer = Writer::of(&started);
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    assert!(!h.store.purge_standalone(&root, now, 1).await.unwrap());
    assert!(h.store.run(&run).await.unwrap().is_some());
    while h.second.purge_standalone(&root, cutoff, 1).await.unwrap() {}
    assert!(h.store.run(&run).await.unwrap().is_none());
    assert_eq!(
        h.store
            .request_run(request, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadDeleted
    );
}

pub async fn parity_standalone_purge_marks_the_head_and_preserves_the_cutoff(h: &Harness) {
    let request = standalone("same", said("input", "work"));
    let scope = request.scope.clone();
    let root = request.run_id.clone();
    let run = h
        .store
        .request_run(request, &quiet)
        .await
        .unwrap()
        .run
        .run_ref();
    let StartOutcome::Started(row) = h.store.start_run(&run, start_by(POD_1)).await.unwrap() else {
        panic!("expected start")
    };
    let finished = Writer::of(&row)
        .finish(&*h.store, finish(RunStatus::Succeeded))
        .await
        .run
        .finished_at
        .unwrap();
    let head = async || {
        h.second
            .thread_heads(std::slice::from_ref(&scope))
            .await
            .unwrap()
            .remove(0)
    };
    assert!(!h.store.purge_standalone(&root, finished, 1).await.unwrap());
    assert_eq!(head().await.deleted_at, None);
    let cutoff = finished + time::Duration::NANOSECOND;
    assert!(h.store.purge_standalone(&root, cutoff, 1).await.unwrap());
    let at = head()
        .await
        .deleted_at
        .expect("a purged standalone scope has a tombstone");
    while h.store.purge_standalone(&root, cutoff, 1).await.unwrap() {}
    assert_eq!(head().await.deleted_at, Some(at));
    assert!(h.store.run(&run).await.unwrap().is_none());
}

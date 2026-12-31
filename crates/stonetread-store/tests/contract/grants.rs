//! G1 to G6: remembered approvals.

use std::time::Duration;

use stonetread_core::{
    Answer, Author, ErrorCode, Grant, GrantLookup, GrantQuery, NewGrant, Remember, ThreadId,
    ToolCallStatus, ToolCallUpdate,
};
use time::Duration as TimeDelta;

use super::Harness;
use super::build::{
    AGENT, KIM, answering, approval_remembering, ending_on, none, purge_all, queued, quiet, result,
    running, thread,
};

const NOTE: &str = "instance:note";
const MINSU: &str = "user:minsu";
const HANA: &str = "user:hana";
const ACCOUNT: &str = "jiyoung@example.com";

/// Threads t-3 and t-4, which grants can name.
async fn threads(h: &Harness) {
    queued(h, "t-3", "r-1", AGENT, Some(KIM)).await;
    queued(h, "t-4", "r-1", AGENT, Some(KIM)).await;
}

fn narrow(thread: &ThreadId) -> NewGrant {
    NewGrant::new(NOTE, "notion.write")
        .account(ACCOUNT)
        .requested_by(MINSU)
        .thread(thread)
        .granted_by("user:jiyoung")
}

fn lookup(account: Option<&str>, requested_by: Option<&str>, scope: &str) -> GrantLookup {
    GrantLookup {
        agent_instance: None,
        agent: NOTE.into(),
        key: "notion.write".into(),
        account: account.map(Into::into),
        account_owner: None,
        target: None,
        requested_by: requested_by.map(Author::new),
        scope: scope.into(),
    }
}

async fn find(h: &Harness, lookup: GrantLookup) -> Option<Grant> {
    h.store.find_grant(&lookup).await.unwrap()
}

/// G1: a grant matches its agent, key, account, requester and thread; any one of them
/// different does not match. Check group 19 (what a grant matches).
pub async fn g1_a_grant_matches_its_agent_key_account_requester_and_thread(h: &Harness) {
    threads(h).await;
    let granted = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap();

    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(MINSU), "t-3")).await,
        Some(granted)
    );
    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(MINSU), "t-4")).await,
        None
    );
    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(HANA), "t-3")).await,
        None
    );
    assert_eq!(
        find(h, lookup(Some("team@example.com"), Some(MINSU), "t-3")).await,
        None
    );
    let mut other_agent = lookup(Some(ACCOUNT), Some(MINSU), "t-3");
    other_agent.agent = "instance:mail".into();
    assert_eq!(find(h, other_agent).await, None);
    let mut other_key = lookup(Some(ACCOUNT), Some(MINSU), "t-3");
    other_key.key = "notion.delete".into();
    assert_eq!(find(h, other_key).await, None);
    assert_eq!(
        h.store
            .grants(&GrantQuery::new().thread(&ThreadId::from("t-3 ")))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidId
    );
}

/// G1: the account is compared byte for byte. Check group 19 (what a grant matches).
pub async fn g1_the_account_is_compared_byte_for_byte(h: &Harness) {
    threads(h).await;
    h.store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap();
    assert_eq!(
        find(h, lookup(Some("Jiyoung@example.com"), Some(MINSU), "t-3")).await,
        None
    );
}

/// G1: a run nobody asked for matches only a grant for anyone; a person's run matches the
/// person's grant. Check group 25 ("anyone" is a column).
pub async fn g1_a_run_nobody_asked_for_matches_only_a_grant_for_anyone(h: &Harness) {
    threads(h).await;
    let for_minsu = NewGrant::new(NOTE, "notion.write")
        .requested_by(MINSU)
        .thread(&ThreadId::from("t-4"))
        .granted_by("user:jiyoung");
    h.store.put_grant(for_minsu).await.unwrap();
    assert_eq!(find(h, lookup(None, None, "t-4")).await, None);
    assert!(find(h, lookup(None, Some(MINSU), "t-4")).await.is_some());
    let for_anyone = NewGrant::new(NOTE, "notion.write")
        .any_requester()
        .thread(&ThreadId::from("t-4"))
        .granted_by("user:jiyoung");
    h.store.put_grant(for_anyone).await.unwrap();

    let found = find(h, lookup(None, None, "t-4")).await.unwrap();
    assert!(found.any_requester);
    assert_eq!(found.requested_by, None);
}

/// G1: a grant for every thread and anyone matches another thread and another person. Check
/// group 21 (every thread, anyone).
pub async fn g1_a_grant_for_every_thread_and_anyone_matches_elsewhere(h: &Harness) {
    threads(h).await;
    let wide = NewGrant::new(NOTE, "notion.write")
        .account(ACCOUNT)
        .any_requester()
        .every_thread()
        .granted_by("user:jiyoung");
    h.store.put_grant(wide).await.unwrap();

    let found = find(h, lookup(Some(ACCOUNT), Some(HANA), "t-4"))
        .await
        .unwrap();
    assert_eq!(found.thread, None);
    assert!(found.any_requester);
}

/// G1, G3: a grant without an account and one with an empty account are the same grant (the
/// schema's `''`); a lookup with either matches it.
pub async fn g1_no_account_and_an_empty_account_are_the_same(h: &Harness) {
    threads(h).await;
    let base = || {
        NewGrant::new(NOTE, "calendar.write")
            .requested_by(MINSU)
            .thread(&ThreadId::from("t-3"))
            .granted_by("user:jiyoung")
    };
    let first = h.store.put_grant(base().account("")).await.unwrap();
    let second = h.store.put_grant(base()).await.unwrap();

    assert_eq!(second.id, first.id);
    assert_eq!(second.account, None);
    let mut lookup = lookup(Some(""), Some(MINSU), "t-3");
    lookup.key = "calendar.write".into();
    assert_eq!(
        find(h, lookup.clone()).await.map(|grant| grant.id),
        Some(first.id)
    );
    lookup.account = None;
    assert_eq!(find(h, lookup).await.map(|grant| grant.id), Some(first.id));
}

/// G1: an expired grant no longer matches. Check group 21 (expired).
pub async fn g1_an_expired_grant_no_longer_matches(h: &Harness) {
    threads(h).await;
    let original = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")).expires_in(Duration::from_secs(60)))
        .await
        .unwrap();
    let query = GrantQuery::new().thread(&ThreadId::from("t-3"));
    assert_eq!(
        h.store.grants(&query).await.unwrap(),
        std::slice::from_ref(&original)
    );
    assert!(
        find(h, lookup(Some(ACCOUNT), Some(MINSU), "t-3"))
            .await
            .is_some()
    );
    h.advance(Duration::from_secs(61));
    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(MINSU), "t-3")).await,
        None
    );
    none(&h.store.grants(&query).await.unwrap());
    assert_eq!(
        h.store.grants(&query.include_revoked()).await.unwrap(),
        [original]
    );
}

/// G2: the narrower grant wins: this thread before every thread, this requester before
/// anyone. Check group 21 (narrower first).
pub async fn g2_the_narrower_grant_wins(h: &Harness) {
    threads(h).await;
    let base = || {
        NewGrant::new(NOTE, "notion.write")
            .account(ACCOUNT)
            .granted_by("user:jiyoung")
    };
    let wide = h
        .store
        .put_grant(base().any_requester().every_thread())
        .await
        .unwrap();
    let everywhere_for_minsu = h
        .store
        .put_grant(base().requested_by(MINSU).every_thread())
        .await
        .unwrap();
    let here_for_anyone = h
        .store
        .put_grant(base().any_requester().thread(&ThreadId::from("t-3")))
        .await
        .unwrap();
    let here_for_minsu = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap();

    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(MINSU), "t-3")).await,
        Some(here_for_minsu)
    );
    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(HANA), "t-3")).await,
        Some(here_for_anyone)
    );
    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(MINSU), "t-4")).await,
        Some(everywhere_for_minsu)
    );
    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(HANA), "t-4")).await,
        Some(wide)
    );
}

/// G3: one live row per agent, key, account, requester or anyone, and thread or every
/// thread; putting it again renews that row. Check group 20 (one live row).
pub async fn g3_one_live_row_per_five_things_renewed_not_duplicated(h: &Harness) {
    threads(h).await;
    let first = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap();
    let month = Duration::from_hours(30 * 24);
    let again = narrow(&ThreadId::from("t-3"))
        .granted_by("user:admin")
        .expires_in(month);
    let before = h.store.now().await.unwrap();
    let renewed = h.store.put_grant(again).await.unwrap();
    let after = h.store.now().await.unwrap();

    assert_eq!(renewed.id, first.id);
    assert_eq!(renewed.granted_by.id(), "user:admin");
    // T2: the store computes the expiry from the duration, by its clock.
    let expires_at = renewed.expires_at.unwrap();
    assert!(
        before + TimeDelta::days(30) <= expires_at && expires_at <= after + TimeDelta::days(30)
    );
    let live = h.store.grants(&GrantQuery::new()).await.unwrap();
    assert_eq!(live, vec![renewed]);
    let every_thread = || {
        NewGrant::new(NOTE, "notion.write")
            .any_requester()
            .every_thread()
            .granted_by("user:jiyoung")
    };
    let wide = h.store.put_grant(every_thread()).await.unwrap();
    assert_eq!(h.store.put_grant(every_thread()).await.unwrap().id, wide.id);
}

/// G3: a revoked row does not stand in the way of a new one. Check group 21 (revoked).
pub async fn g3_a_revoked_row_does_not_stand_in_the_way(h: &Harness) {
    threads(h).await;
    let first = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap();
    h.store
        .revoke_grant(first.id, &"user:jiyoung".into())
        .await
        .unwrap();
    let second = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap();

    assert_ne!(second.id, first.id);
    let all = h
        .store
        .grants(&GrantQuery::new().include_revoked())
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(
        h.store.grants(&GrantQuery::new()).await.unwrap(),
        vec![second]
    );
}

/// G4: a grant that does not say whose requests and where, or says both of a pair, is
/// refused with `INVALID_ARGUMENT`. Check group 25 ("anyone" is a column).
pub async fn g4_a_grant_must_say_whose_and_where(h: &Harness) {
    threads(h).await;
    let base = || NewGrant::new(NOTE, "notion.write").granted_by("user:jiyoung");
    let t3 = ThreadId::from("t-3");
    for refused in [
        base().thread(&t3),
        base().requested_by(MINSU),
        base().requested_by(MINSU).any_requester().thread(&t3),
        base().requested_by(MINSU).thread(&t3).every_thread(),
    ] {
        let error = h.store.put_grant(refused).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
    }
    none(
        &h.store
            .grants(&GrantQuery::new().include_revoked())
            .await
            .unwrap(),
    );
}

/// G1, G3: an account is compared byte for byte: `"acme "` is not `"acme"`, so a lookup for
/// one does not find the other's grant, and granting it makes a second row.
pub async fn g1_an_account_with_a_trailing_space_is_another_account(h: &Harness) {
    threads(h).await;
    let grant = |account: &str| {
        NewGrant::new(NOTE, "notion.write")
            .account(account)
            .requested_by(MINSU)
            .every_thread()
            .granted_by("user:jiyoung")
    };
    let first = h.store.put_grant(grant("acme")).await.unwrap();
    let found = h
        .store
        .find_grant(&lookup(Some("acme "), Some(MINSU), "t-3"))
        .await
        .unwrap();
    assert_eq!(found, None);
    let second = h.store.put_grant(grant("acme ")).await.unwrap();

    assert_ne!(second.id, first.id);
    assert_eq!(second.account.as_deref(), Some("acme "));
    let kept = h
        .store
        .find_grant(&lookup(Some("acme"), Some(MINSU), "t-3"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.id, first.id);
}

/// G4: a grant naming an unknown thread is `THREAD_NOT_FOUND`, a deleted one (purged or not)
/// `THREAD_DELETED`; an archived thread takes one.
pub async fn g4_a_grant_names_a_thread_that_is_there_and_not_deleted(h: &Harness) {
    threads(h).await;
    let unknown = h
        .store
        .put_grant(narrow(&ThreadId::from("t-9")))
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), ErrorCode::ThreadNotFound);
    h.store
        .archive_thread(&thread("t-4"), &quiet)
        .await
        .unwrap();
    h.store
        .put_grant(narrow(&ThreadId::from("t-4")))
        .await
        .unwrap();
    h.store.delete_thread(&thread("t-3"), &quiet).await.unwrap();
    let deleted = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap_err();
    assert_eq!(deleted.code(), ErrorCode::ThreadDeleted);
    purge_all(h, "t-3", 100).await;
    let purged = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap_err();
    assert_eq!(purged.code(), ErrorCode::ThreadDeleted);

    let kept = h.store.grants(&GrantQuery::new()).await.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].thread, Some(thread("t-4")));
}

/// G4: a key or an account that breaks its rule is `INVALID_ARGUMENT`; a bad id is
/// `INVALID_ID`.
pub async fn g4_a_bad_key_account_or_id_is_refused(h: &Harness) {
    threads(h).await;
    let whose_and_where = |grant: NewGrant| {
        grant
            .any_requester()
            .every_thread()
            .granted_by("user:jiyoung")
    };
    let cases = [
        (
            whose_and_where(NewGrant::new(NOTE, "notion write")),
            ErrorCode::InvalidArgument,
        ),
        (
            whose_and_where(NewGrant::new(NOTE, "notion.write").account("x".repeat(256))),
            ErrorCode::InvalidArgument,
        ),
        (
            whose_and_where(NewGrant::new("instance note", "notion.write")),
            ErrorCode::InvalidId,
        ),
    ];
    for (grant, code) in cases {
        assert_eq!(h.store.put_grant(grant).await.unwrap_err().code(), code);
    }
    none(
        &h.store
            .grants(&GrantQuery::new().include_revoked())
            .await
            .unwrap(),
    );
}

/// G5: revoking sets `revoked_at` once; the row stays and no longer matches. Check group 21
/// (revoked).
pub async fn g5_a_revoked_grant_stays_and_no_longer_matches(h: &Harness) {
    threads(h).await;
    let granted = h
        .store
        .put_grant(narrow(&ThreadId::from("t-3")))
        .await
        .unwrap();
    assert!(
        h.store
            .revoke_grant(granted.id, &"user:jiyoung".into())
            .await
            .unwrap()
    );
    assert!(
        !h.store
            .revoke_grant(granted.id, &"user:admin".into())
            .await
            .unwrap()
    );

    assert_eq!(
        find(h, lookup(Some(ACCOUNT), Some(MINSU), "t-3")).await,
        None
    );
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
    let kept = h
        .store
        .grants(&GrantQuery::new().include_revoked())
        .await
        .unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].revoked_at.is_some());
    assert_eq!(
        h.second
            .grant_approver(&thread("t-3"), &granted.agent, granted.id)
            .await
            .unwrap(),
        Some(granted.granted_by)
    );
}

/// G6: purging a deleted thread removes its grants; a grant for every thread stays and no
/// longer names the question that went with the thread. Check group 23 (a thread's grants
/// go with it).
pub async fn g6_purging_removes_the_threads_grants_and_unlinks_the_others(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    let gated = |call| ToolCallUpdate {
        account: Some(ACCOUNT.into()),
        account_owner: None,
        target: None,
        result: None,
        ..result(call, &[ToolCallStatus::Pending], ToolCallStatus::Pending)
    };
    writer
        .update_calls(&*h.store, vec![gated("call-1"), gated("call-2")])
        .await;
    let mut questions = vec![
        approval_remembering("call-1", "mail.send", false),
        approval_remembering("call-2", "notion.write", true),
    ];
    for question in &mut questions {
        question.body.account = Some(ACCOUNT.into());
    }
    writer.finish(&*h.store, ending_on(questions)).await;
    h.store
        .record_input(
            answering(
                "t-1",
                "user:jiyoung",
                vec![
                    Answer::approve("call-1").remember(Remember::Thread),
                    Answer::approve("call-2").remember(Remember::Always),
                ],
            ),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(h.store.grants(&GrantQuery::new()).await.unwrap().len(), 2);
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    super::build::purge_all(h, "t-1", 100).await;

    let left = h
        .store
        .grants(&GrantQuery::new().include_revoked())
        .await
        .unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].thread, None);
    assert_eq!(left[0].key, "notion.write");
    assert_eq!(left[0].question_id, None);
}

pub async fn history_retention_preserves_live_grants_and_observer_cost_history(h: &Harness) {
    use stonetread_core::{ModelCallFinish, RunStatus};
    let grant = |key: &str| {
        NewGrant::new(AGENT, key)
            .requested_by(KIM)
            .granted_by(KIM)
            .every_thread()
    };
    h.store.put_grant(grant("active")).await.unwrap();
    let old = h.store.put_grant(grant("revoked")).await.unwrap();
    h.store
        .revoke_grant(old.id, &Author::new(KIM))
        .await
        .unwrap();
    let mut writer = running(h, "record", "r", AGENT, Some(KIM)).await;
    let input = writer.begin_step(&*h.store, 1, false).await;
    let mut finish = super::build::finish(RunStatus::Succeeded);
    finish.model_call = Some(ModelCallFinish {
        id: input.model_call_id,
        usage: stonetread_core::Usage::default(),
        usage_estimated: false,
        detail: None,
    });
    finish.observers.push("pending".into());
    writer.finish(&*h.store, finish).await;
    let cutoff = h.store.now().await.unwrap() + TimeDelta::DAY;
    assert_eq!(
        h.store.prune_history(None, Some(cutoff), 5).await.unwrap(),
        0
    );
    assert_eq!(
        h.store.prune_history(Some(cutoff), None, 1).await.unwrap(),
        1
    );
    assert_eq!(
        h.store.prune_history(Some(cutoff), None, 10).await.unwrap(),
        0
    );
    assert_eq!(h.store.model_calls(&writer.run).await.unwrap().len(), 1);
    h.store
        .observer_delivered(&writer.run, "pending")
        .await
        .unwrap();
    assert_eq!(
        h.store.prune_history(None, Some(cutoff), 1).await.unwrap(),
        1
    );
    none(&h.store.model_calls(&writer.run).await.unwrap());
    assert!(h.store.run(&writer.run).await.unwrap().is_some());
}

pub async fn parity_grant_retention_uses_a_strict_cutoff(h: &Harness) {
    let by = Author::new(KIM);
    let grant = NewGrant::new(AGENT, "one")
        .requested_by(KIM)
        .granted_by(KIM)
        .every_thread();
    let row = h.store.put_grant(grant).await.unwrap();
    assert!(h.store.revoke_grant(row.id, &by).await.unwrap());
    let query = GrantQuery::new().include_revoked();
    let at = h.second.grants(&query).await.unwrap()[0]
        .revoked_at
        .unwrap();
    assert_eq!(h.store.prune_history(Some(at), None, 1).await.unwrap(), 0);
    assert_eq!(
        h.store
            .prune_history(Some(at + TimeDelta::NANOSECOND), None, 1)
            .await
            .unwrap(),
        1
    );
    none(&h.second.grants(&query).await.unwrap());
}

/// One action and requester, two owners, two destinations. Each combination
/// keeps an independent live row even when the connection label stays fixed.
pub async fn g1_connection_owner_and_target_are_independent_in_live_grants(h: &Harness) {
    use stonetread_core::{ToolConnection, ToolTarget};
    threads(h).await;
    let mut expected = Vec::new();
    for owner in [Some(KIM), Some(HANA), None] {
        let connection = ToolConnection::new(ACCOUNT, owner.map(Author::new)).unwrap();
        for name in [None, Some("east"), Some("west")] {
            let target = name.map(|n| ToolTarget::new("room", n).unwrap());
            let mut input = narrow(&ThreadId::from("t-3")).with_connection(&connection);
            let mut key = lookup(Some(ACCOUNT), Some(MINSU), "t-3");
            key.account_owner = connection.owner().cloned();
            if let Some(t) = &target {
                input = input.target(t);
                key.target = Some(t.clone());
            }
            assert!(find(h, key.clone()).await.is_none());
            let grant = h.store.put_grant(input).await.unwrap();
            assert_eq!(grant.target, target);
            assert_eq!(grant.connection().as_ref(), Some(&connection));
            expected.push((key, grant));
        }
    }
    for (key, grant) in expected {
        assert_eq!(h.second.find_grant(&key).await.unwrap(), Some(grant));
    }
}

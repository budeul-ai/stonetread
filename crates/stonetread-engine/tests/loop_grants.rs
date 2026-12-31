//! Group 4.7: remembered approvals.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    AllowedBy, Answer, Author, ErrorCode, ExecutionScope, GrantQuery, NewGrant, Outcome,
    PendingQuestion, PermissionDecision, Remember, RunResult, ThreadId, ToolCallStatus,
};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::tools::{push, reading_cx, schema};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

fn push_to(branch: &str) -> Reply {
    Reply::call("push", json!({"repo": "acme/site", "branch": branch}))
}

async fn run_as(h: &Harness, t: &ExecutionScope, agent: &str, by: Option<&Author>) -> RunResult {
    // Without a requester the run has no message either: a person's message makes its author
    // the requester (runtime.md "시킨 사람").
    let mut request = ask(t, agent);
    if let Some(by) = by {
        request = request
            .message(stonetread_core::Message::user("push해 줘").author(by.clone()))
            .requested_by(by.clone());
    }
    h.a()
        .engine
        .run(request)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

fn minsu() -> Author {
    person("minsu")
}

#[tokio::test]
async fn remembered_approval_skips_the_second_question() {
    let (tool, pushes) = push();
    let model = ScriptedProvider::new()
        .then(push_to("feature"))
        .then(push_to("fix"))
        .then_text("두 브랜치를 push했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("assistant").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let me = minsu();
    let result = run_as(&h, &t, "assistant", Some(&me)).await;
    let asks = interrupts(&result);
    let resumed = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
            &me,
        )
        .await
        .unwrap();
    let result = resumed.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(pushes.get(), 2);
    let grants = h
        .a()
        .engine
        .grants(&GrantQuery::new().granted_by(&me))
        .await
        .unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].key, "github.push:acme/site");
    assert_eq!(
        calls_named(&h, &t, "push").await[1].allowed_by,
        Some(AllowedBy::Grant)
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_matching_grant_runs_the_call_and_records_how() {
    let (tool, seen) = reading_cx("push", schema(&["repo", "branch"]));
    let tool = tool.gate(|args, _cx| {
        PermissionDecision::approval("push할까요?").remember(format!(
            "github.push:{}",
            args["repo"].as_str().unwrap_or_default()
        ))
    });
    let model = ScriptedProvider::new()
        .then(push_to("feature"))
        .then_text("push했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let jiyoung = person("jiyoung");
    let grant = h
        .a()
        .engine
        .grant(
            NewGrant::new("a", "github.push:acme/site")
                .requested_by(minsu())
                .every_thread()
                .granted_by(jiyoung.clone()),
        )
        .await
        .unwrap();
    run_as(&h, &t, "a", Some(&minsu())).await;
    let call = calls_named(&h, &t, "push").await.remove(0);
    assert_eq!(call.allowed_by, Some(AllowedBy::Grant));
    assert_eq!(call.grant_id, Some(grant.id));
    assert_eq!(seen.lock().unwrap()[0].approved_by, Some(jiyoung));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn remember_thread_covers_this_thread_only() {
    let (tool, _) = push();
    let model = ScriptedProvider::new()
        .then(push_to("feature"))
        .then_text("1")
        .then(push_to("feature"));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let first = thread("t1");
    let asks = interrupts(&run_as(&h, &first, "a", Some(&minsu())).await);
    h.a()
        .engine
        .answer(
            &first,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
            &minsu(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let result = run_as(&h, &thread("t2"), "a", Some(&minsu())).await;
    assert_eq!(interrupts(&result).len(), 1, "asks in the other thread");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn remember_always_covers_every_thread_of_the_agent() {
    let (tool, pushes) = push();
    let (other_tool, _) = push();
    let model = ScriptedProvider::new()
        .script(
            "a",
            [
                push_to("feature"),
                Reply::text("1"),
                push_to("feature"),
                Reply::text("2"),
            ],
        )
        .script("b", [push_to("feature")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent_own("a").tool(tool).build().unwrap())
            .agent(agent_own("b").tool(other_tool).build().unwrap()),
    )
    .await;
    let first = thread("t1");
    let asks = interrupts(&run_as(&h, &first, "a", Some(&minsu())).await);
    h.a()
        .engine
        .answer(
            &first,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Always)],
            &minsu(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let elsewhere = run_as(&h, &thread("t2"), "a", Some(&minsu())).await;
    assert_eq!(elsewhere.outcome, Outcome::Succeeded);
    assert_eq!(pushes.get(), 2);
    let other_agent = run_as(&h, &thread("t3"), "b", Some(&minsu())).await;
    assert_eq!(interrupts(&other_agent).len(), 1);
    assert_eq!(model.remaining(), 0);
}

/// A toolset call whose gate asks remembering `key`, with `grant` put first; whether it asks.
async fn asks_with_grant(grant: NewGrant, scope: &str, requester: &str) -> bool {
    let repo = TestToolset::new("gh", vec![toolset_tool("push", &["repo"])])
        .account("acme-bot")
        .gate(|_tool, _args, _cx| {
            PermissionDecision::approval("push할까요?").remember("gh.push:acme/site")
        });
    let model = ScriptedProvider::new()
        .then_call("gh__push", json!({"repo": "acme/site"}))
        .then_text("push했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(repo).build().unwrap()),
    )
    .await;
    let t = thread(scope);
    // The grant's thread must exist.
    h.a()
        .engine
        .append(&t, vec![said("minsu", "준비")])
        .await
        .unwrap();
    h.a()
        .engine
        .append(&thread("t"), vec![said("minsu", "준비")])
        .await
        .unwrap();
    h.a().engine.grant(grant).await.unwrap();
    let result = run_as(&h, &t, "a", Some(&person(requester))).await;
    let asked = matches!(result.outcome, Outcome::Interrupted(_));
    assert_eq!(model.remaining(), usize::from(asked));
    if asked {
        // The reply after the push is for a run that never comes: the call asks instead.
        h.overdrawn_ok();
    }
    asked
}

fn base_grant() -> NewGrant {
    NewGrant::new("a", "gh.push:acme/site")
        .account("acme-bot")
        .requested_by(minsu())
        .thread(&ThreadId::from("t"))
        .granted_by(minsu())
}

#[tokio::test]
async fn a_grant_matches_on_agent_key_account_requester_and_where() {
    assert!(
        !asks_with_grant(base_grant(), "t", "minsu").await,
        "it matches as given"
    );
    let mut other_agent = base_grant();
    other_agent.agent = "b".into();
    assert!(asks_with_grant(other_agent, "t", "minsu").await);
    let mut other_key = base_grant();
    other_key.key = "gh.push:acme/other".into();
    assert!(asks_with_grant(other_key, "t", "minsu").await);
    let mut other_account = base_grant();
    other_account.account = Some("someone-else".into());
    assert!(asks_with_grant(other_account, "t", "minsu").await);
    assert!(
        asks_with_grant(base_grant(), "t", "sujin").await,
        "another requester"
    );
    assert!(
        asks_with_grant(base_grant(), "t-other", "minsu").await,
        "another thread"
    );
}

#[tokio::test]
async fn an_offer_to_anyone_covers_other_requesters() {
    let repo = TestToolset::new("gh", vec![toolset_tool("push", &["repo"])])
        .account("jiyoung@acme")
        .owner(person("jiyoung"))
        .gate(|_tool, _args, _cx| {
            PermissionDecision::approval("push할까요?")
                .remember("gh.push:acme/site")
                .upto(Remember::Always)
                .any_requester()
        });
    let model = ScriptedProvider::new()
        .then_call("gh__push", json!({"repo": "acme/site"}))
        .then_text("1")
        .then_call("gh__push", json!({"repo": "acme/site"}))
        .then_text("2");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(repo.clone()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&run_as(&h, &t, "a", Some(&minsu())).await);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Always)],
            &person("jiyoung"),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let sujins = run_as(&h, &thread("t2"), "a", Some(&person("sujin"))).await;
    assert_eq!(sujins.outcome, Outcome::Succeeded);
    assert_eq!(repo.calls().len(), 2);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_run_nobody_asked_for_is_offered_nothing_and_matches_only_grants_for_anyone() {
    let (tool, pushes) = push();
    let model = ScriptedProvider::new()
        .then(push_to("feature"))
        .then(push_to("feature"))
        .then_text("push했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .grant(
            NewGrant::new("a", "github.push:acme/site")
                .requested_by(minsu())
                .every_thread()
                .granted_by(minsu()),
        )
        .await
        .unwrap();
    let asked: Vec<PendingQuestion> = interrupts(&run_as(&h, &t, "a", None).await);
    assert_eq!(asked[0].remember, None, "nothing is offered");
    h.a()
        .engine
        .grant(
            NewGrant::new("a", "github.push:acme/site")
                .any_requester()
                .every_thread()
                .granted_by(minsu()),
        )
        .await
        .unwrap();
    let again = run_as(&h, &thread("t2"), "a", None).await;
    assert_eq!(again.outcome, Outcome::Succeeded);
    assert_eq!(pushes.get(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn remember_expires_in_bounds_the_grant() {
    let tool = push().0.gate(|args, _cx| {
        PermissionDecision::approval("push할까요?")
            .remember(format!(
                "github.push:{}",
                args["repo"].as_str().unwrap_or_default()
            ))
            .remember_expires_in(Duration::from_secs(3600))
    });
    let model = ScriptedProvider::new()
        .then(push_to("feature"))
        .then_text("1")
        .then(push_to("feature"));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&run_as(&h, &t, "a", Some(&minsu())).await);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
            &minsu(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    h.advance(Duration::from_hours(2));
    let later = run_as(&h, &t, "a", Some(&minsu())).await;
    assert_eq!(interrupts(&later).len(), 1, "asks again");
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_grant_revoked_just_before_the_start_makes_the_call_ask);
async fn a_grant_revoked_just_before_the_start_makes_the_call_ask(backend: Backend) {
    let (tool, pushes) = push();
    let model = ScriptedProvider::new().then(push_to("feature"));
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let grant = h
        .a()
        .engine
        .grant(
            NewGrant::new("a", "github.push:acme/site")
                .requested_by(minsu())
                .every_thread()
                .granted_by(minsu()),
        )
        .await
        .unwrap();
    let start = h.a().store.hold_next("start_tool_calls");
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap();
    start.entered().await;
    assert_eq!(h.a().store.count("find_grant"), 1);
    h.a().engine.revoke_grant(grant.id, &minsu()).await.unwrap();
    start.release();
    let result = run.wait().await.unwrap();
    let asks = interrupts(&result);
    assert_eq!(asks.len(), 1);
    assert_eq!(pushes.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_refusing_gate_is_not_passed_by_a_grant() {
    let (tool, pushes) = push();
    let model = ScriptedProvider::new()
        .then(push_to("main"))
        .then_text("main에는 못 합니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .grant(
            NewGrant::new("a", "github.push:acme/site")
                .any_requester()
                .every_thread()
                .granted_by(minsu()),
        )
        .await
        .unwrap();
    run_as(&h, &t, "a", Some(&minsu())).await;
    let call = calls_named(&h, &t, "push").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(h.a().store.count("find_grant"), 0);
    assert_eq!(pushes.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_new_grant_does_not_close_questions_already_open() {
    let (tool, pushes) = push();
    let model = ScriptedProvider::new()
        .then(push_to("feature").and_call("push", json!({"repo": "acme/site", "branch": "fix"})))
        .then_text("둘 다 push했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&run_as(&h, &t, "a", Some(&minsu())).await);
    assert_eq!(asks.len(), 2);
    let carrier = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
            &minsu(),
        )
        .await
        .unwrap();
    h.a().tick_sweep().await;
    assert_eq!(
        h.question(&t, &asks[1].id).await.status,
        stonetread_core::QuestionStatus::Pending
    );
    assert_eq!(
        h.run(&carrier.run_ref()).await.status,
        stonetread_core::RunStatus::Queued,
        "the carrying run waits for the second answer (O3)"
    );
    assert_eq!(pushes.get(), 0);
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(asks[1].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(pushes.get(), 2);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn approving_the_same_thing_again_keeps_one_live_grant() {
    let (tool, _) = push();
    let model = ScriptedProvider::new()
        .then(push_to("feature"))
        .then_text("1")
        .then(push_to("feature"))
        .then_text("2");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    for name in ["t1", "t2"] {
        let t = thread(name);
        let asks = interrupts(&run_as(&h, &t, "a", Some(&minsu())).await);
        h.a()
            .engine
            .answer(
                &t,
                vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
                &minsu(),
            )
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let live = h
        .a()
        .engine
        .grants(&GrantQuery::new().agent("a"))
        .await
        .unwrap();
    assert_eq!(live.len(), 2, "one per thread");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_application_grant_must_say_whose_and_where() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let error = h
        .a()
        .engine
        .grant(NewGrant::new("a", "k").granted_by(minsu()))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn an_application_grant_for_a_deleted_thread_is_refused() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let grant = |t: &ExecutionScope| {
        NewGrant::new("a", "k")
            .any_requester()
            .thread(t.conversation_id().unwrap())
            .granted_by(minsu())
    };
    let unknown = h.a().engine.grant(grant(&thread("nowhere"))).await;
    assert_eq!(unknown.unwrap_err().code(), ErrorCode::ThreadNotFound);
    let (deleted, archived) = (thread("deleted"), thread("archived"));
    for t in [&deleted, &archived] {
        h.a()
            .engine
            .append(t, vec![said("minsu", "hi")])
            .await
            .unwrap();
    }
    h.a().engine.delete_thread(&deleted).await.unwrap();
    h.a().engine.archive_thread(&archived).await.unwrap();
    let refused = h.a().engine.grant(grant(&deleted)).await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::ThreadDeleted);
    assert!(h.a().engine.grant(grant(&archived)).await.is_ok());
}

#[tokio::test]
async fn a_changed_account_does_not_match_the_grant() {
    let repo = TestToolset::new("gh", vec![toolset_tool("push", &["repo"])])
        .account("x")
        .gate(|_tool, _args, _cx| {
            PermissionDecision::approval("push할까요?").remember("gh.push:acme/site")
        });
    let model = ScriptedProvider::new().then_call("gh__push", json!({"repo": "acme/site"}));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(repo.clone()).build().unwrap()),
    )
    .await;
    h.a()
        .engine
        .grant(
            NewGrant::new("a", "gh.push:acme/site")
                .account("x")
                .requested_by(minsu())
                .every_thread()
                .granted_by(minsu()),
        )
        .await
        .unwrap();
    repo.set_account(Some("y"));
    let result = run_as(&h, &thread("t"), "a", Some(&minsu())).await;
    assert_eq!(interrupts(&result).len(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16_a_revoke_and_a_start_race() {
    const TIMES: usize = 50;
    // One agent per round, with its own script: a round that asks leaves its second reply.
    let mut model = ScriptedProvider::new();
    let (tool, pushes) = push();
    let mut parts = Parts::new(&model);
    for n in 0..TIMES {
        let name = format!("a{n}");
        model = model.script(
            &name,
            [
                Reply::call("push", json!({"repo": format!("acme/r{n}"), "branch": "f"})),
                Reply::text("했습니다"),
            ],
        );
        parts = parts.agent(agent_own(&name).tool(tool.clone()).build().unwrap());
    }
    let Some(h) = Harness::agents_on(Backend::Mysql, 2, parts).await else {
        return;
    };
    let (mut started, mut gone) = (0, 0);
    for n in 0..TIMES {
        let t = thread(&format!("t{n}"));
        let agent = format!("a{n}");
        let grant = h
            .a()
            .engine
            .grant(
                NewGrant::new(agent.as_str(), format!("github.push:acme/r{n}").as_str())
                    .requested_by(minsu())
                    .every_thread()
                    .granted_by(minsu()),
            )
            .await
            .unwrap();
        let before = pushes.get();
        let starts_before = h.b().store.calls_of("start_tool_calls").len();
        let run = async {
            h.b()
                .engine
                .run(ask(&t, &agent).requested_by(minsu()))
                .await
                .unwrap()
                .wait()
                .await
                .unwrap()
        };
        let finding = h.b().store.hold_next("find_grant");
        let revoke = async {
            // Around the start: as the lookup goes on, after 0 to 3 ms.
            finding.entered().await;
            finding.release();
            tokio::time::sleep(Duration::from_millis((n % 4) as u64)).await;
            h.a().engine.revoke_grant(grant.id, &minsu()).await.unwrap();
            std::time::Instant::now()
        };
        let (result, revoked) = tokio::join!(run, revoke);
        let ran = pushes.get() > before;
        let start = h
            .b()
            .store
            .calls_of("start_tool_calls")
            .into_iter()
            .nth(starts_before);
        if let Some(start) = start
            && start.started > revoked
        {
            assert!(!ran, "round {n}: started after the revoke returned");
            assert_eq!(interrupts(&result).len(), 1, "round {n}: the call asks");
        }
        if ran {
            started += 1;
        } else {
            gone += 1;
        }
    }
    eprintln!("e16: {started} started before the revoke, {gone} asked");
    // A round whose call asks leaves its second reply: which rounds do is the race.
    h.overdrawn_ok();
}

// ---- one result shape, whoever let the call through ----

/// What `send` gives: multi-byte text, and text that looks like JSON.
const SAID: &str = r#"{"sent": "김"} 보냄 ✓"#;

/// `send`: its gate opens for `{"how": "gate"}`, refuses for `{"how": "deny"}`, and otherwise
/// asks with an offer to remember. It gives `SAID`, or fails with it.
fn send(fails: bool) -> stonetread_core::Tool {
    stonetread_core::Tool::builder("send")
        .description("The send tool.")
        .input_schema(schema(&["how"]))
        .function(move |_cx, _args| async move {
            if fails {
                Err::<String, _>(stonetread_core::ToolError::new(SAID))
            } else {
                Ok(SAID.to_owned())
            }
        })
        .gate(|args, _cx| match args["how"].as_str() {
            Some("gate") => PermissionDecision::Open,
            Some("deny") => PermissionDecision::deny("not now"),
            _ => PermissionDecision::approval("보낼까요?").remember("send:key"),
        })
}

fn send_as(how: &str) -> Reply {
    Reply::call("send", json!({ "how": how }))
}

/// One thread where `send` runs three ways: its gate opens; a person approves it and remembers
/// it for the thread; the grant lets it through.
async fn three_ways(fails: bool) -> (Harness, ExecutionScope, ScriptedProvider) {
    let model = ScriptedProvider::new()
        .then(send_as("gate"))
        .then(send_as("ask"))
        .then(send_as("ask"))
        .then_text("끝");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(send(fails)).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let me = minsu();
    let asks = interrupts(&run_as(&h, &t, "a", Some(&me)).await);
    let result = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
            &me,
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    (h, t, model)
}

/// The stored tool message of a call.
async fn stored_result(
    h: &Harness,
    t: &ExecutionScope,
    call: &stonetread_core::ToolCallRecord,
) -> stonetread_core::Message {
    h.messages(t)
        .await
        .into_iter()
        .find(|stored| stored.message.tool_call_id.as_ref() == Some(&call.tool_call_id))
        .unwrap()
        .message
}

/// D14: whoever let the call through, its result is the tool's own output, byte for byte, in
/// the stored message and in what the model reads next; how it came to run is beside it.
#[tokio::test]
async fn one_tool_gives_the_same_bytes_through_approval_grant_and_gate() {
    use AllowedBy::{Approval, Gate as ByGate, Grant};
    for fails in [false, true] {
        let (h, t, model) = three_ways(fails).await;
        let calls = calls_named(&h, &t, "send").await;
        assert_eq!(
            calls.iter().map(|call| call.allowed_by).collect::<Vec<_>>(),
            [Some(ByGate), Some(Approval), Some(Grant)],
            "fails: {fails}"
        );
        let mut contents = Vec::new();
        for (index, (call, (allowed, by))) in calls
            .iter()
            .zip([
                (ByGate, None),
                (Approval, Some(minsu())),
                (Grant, Some(minsu())),
            ])
            .enumerate()
        {
            let message = stored_result(&h, &t, call).await;
            assert_eq!(message.allowed_by, Some(allowed), "fails: {fails}");
            assert_eq!(
                message.approved_by.as_ref().map(Author::id),
                by.as_ref().map(Author::id),
                "fails: {fails}"
            );
            let read = results(&model.requests()[index + 1])
                .into_iter()
                .find(|(id, _)| id == call.tool_call_id.as_str())
                .unwrap()
                .1;
            assert_eq!(read, message.content, "the model reads what is stored");
            contents.push(message.content);
        }
        if fails {
            assert!(contents[0].contains(SAID), "{}", contents[0]);
        } else {
            assert_eq!(contents[0], SAID);
        }
        assert!(
            contents.iter().all(|content| content == &contents[0]),
            "fails: {fails}: {contents:?}"
        );
        assert_eq!(model.remaining(), 0);
    }
}

/// D14: the result event of a call that ran says how it came to run and who approved it; the
/// results the framework writes for a call that did not run say neither.
#[tokio::test]
async fn a_result_event_says_who_let_the_call_through() {
    let (h, t, _model) = three_ways(false).await;
    let said: Vec<(serde_json::Value, serde_json::Value)> =
        payloads(&h.events(&t).await, "TOOL_RESULT")
            .into_iter()
            .map(|payload| {
                (
                    payload["allowed_by"].clone(),
                    payload["approved_by"]["id"].clone(),
                )
            })
            .collect();
    let minsu_id = json!(minsu().id());
    assert_eq!(
        said,
        [
            (json!("gate"), serde_json::Value::Null),
            (json!("approval"), minsu_id.clone()),
            (json!("grant"), minsu_id),
        ]
    );

    // Refused by its gate, declined, expired: fixed sentences, with neither key.
    let model = ScriptedProvider::new()
        .then(send_as("deny"))
        .then(send_as("ask"))
        .then(send_as("ask"))
        .then_text("끝");
    let h = Setup::new(1)
        .settings(|settings| settings.limits.question_timeout = Some(Duration::from_secs(600)))
        .agents(Parts::new(&model).agent(agent("a").tool(send(false)).build().unwrap()))
        .memory()
        .await;
    let t = thread("t");
    let me = minsu();
    let asks = interrupts(&run_as(&h, &t, "a", Some(&me)).await);
    let asks = interrupts(
        &h.a()
            .engine
            .answer(&t, vec![Answer::reject(asks[0].id.clone())], &me)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    assert_eq!(asks.len(), 1);
    h.advance(Duration::from_secs(601));
    h.a()
        .sweep_until("the expired call's result", || async {
            calls_named(&h, &t, "send").await[2].result_seq.is_some()
        })
        .await;
    let calls = calls_named(&h, &t, "send").await;
    assert_eq!(
        calls.iter().map(|call| call.status).collect::<Vec<_>>(),
        [
            ToolCallStatus::Denied,
            ToolCallStatus::Rejected,
            ToolCallStatus::Expired
        ]
    );
    let events = payloads(&h.events(&t).await, "TOOL_RESULT");
    assert_eq!(events.len(), 3);
    for payload in events {
        let object = payload.as_object().unwrap();
        assert!(
            !object.contains_key("allowed_by") && !object.contains_key("approved_by"),
            "{payload}"
        );
    }
    for call in &calls {
        let message = stored_result(&h, &t, call).await;
        assert_eq!((message.allowed_by, message.approved_by), (None, None));
    }
}

crate::both!(a_remembered_approval_covers_only_the_same_local_target);
async fn a_remembered_approval_covers_only_the_same_local_target(backend: Backend) {
    let service = |id| {
        let (tool, calls) = push();
        let target = stonetread_core::ToolTarget::new("github", id).unwrap();
        (
            agent("a").tool(tool.with_target(target)).build().unwrap(),
            calls,
        )
    };
    let (a, calls_a) = service("org-7/actor-a");
    let (b, calls_b) = service("org-7/actor-b");
    let model = ScriptedProvider::new()
        .then(push_to("feature"))
        .then(push_to("fix"))
        .then_text("done")
        .then(push_to("fix"));
    let resolver = TestResolver::with(vec![a]);
    let Some(h) =
        Harness::agents_on(backend, 1, Parts::new(&model).resolver(resolver.clone())).await
    else {
        return;
    };
    let t = thread("t");
    let asks = interrupts(&run_as(&h, &t, "a", Some(&minsu())).await);
    let approval = Answer::approve(&asks[0].id).remember(Remember::Thread);
    h.a()
        .engine
        .answer(&t, vec![approval], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(calls_a.get(), 2);
    let records = calls_named(&h, &t, "push").await;
    assert_eq!(records[1].allowed_by, Some(AllowedBy::Grant));
    let grants = h
        .a()
        .engine
        .grants(&GrantQuery::new().granted_by(minsu()))
        .await
        .unwrap();
    assert_eq!(
        grants[0]
            .target
            .as_ref()
            .map(stonetread_core::ToolTarget::as_str),
        Some("local:v1:github:org-7/actor-a")
    );
    assert_eq!(records[1].target, grants[0].target);
    assert!(records[1].account.is_none());
    resolver.set(vec![b]);
    let again = interrupts(&run_as(&h, &t, "a", Some(&minsu())).await);
    assert_eq!(
        again[0]
            .target
            .as_ref()
            .map(stonetread_core::ToolTarget::as_str),
        Some("local:v1:github:org-7/actor-b")
    );
    assert_eq!(calls_b.get(), 0);
    model.assert_done();
}

crate::both!(late_answer_uses_the_saved_offer_but_rechecks_the_current_declaration);
async fn late_answer_uses_the_saved_offer_but_rechecks_the_current_declaration(backend: Backend) {
    use stonetread_core::Approval;

    for rotate in [false, true] {
        let model = ScriptedProvider::new()
            .then_call("report", json!({}))
            .then_text("done")
            .then_call("report", json!({}));
        if !rotate {
            model.queue(Reply::text("reused"));
        }
        let make = |updated: bool| {
            let (tool, seen) = reading_cx("report", schema(&[]));
            let key = if updated && rotate {
                "report.v2"
            } else {
                "report.v1"
            };
            let scope = if updated {
                Remember::Thread
            } else {
                Remember::Always
            };
            let tool = tool.approval_with(Approval::new().remember(key).upto(scope));
            (agent("a").tool(tool).build().unwrap(), seen)
        };
        let (old, _) = make(false);
        let resolver = TestResolver::with(vec![old]);
        let Some(h) =
            Harness::agents_on(backend, 1, Parts::new(&model).resolver(resolver.clone())).await
        else {
            return;
        };
        let first = thread("first");
        let second = thread("second");
        let question = interrupts(&run_as(&h, &first, "a", Some(&minsu())).await).remove(0);
        assert_eq!(question.remember.as_ref().unwrap().upto, Remember::Always);
        let (new, seen) = make(true);
        resolver.set(vec![new]);
        let answer = Answer::approve(question.id).remember(Remember::Always);
        h.a()
            .engine
            .answer(&first, vec![answer], &minsu())
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(
            calls_named(&h, &first, "report").await[0].status,
            ToolCallStatus::Denied
        );
        assert_eq!(seen.lock().unwrap().len(), 0);
        let grants = h.a().engine.grants(&GrantQuery::new()).await.unwrap();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].key, "report.v1");
        assert!(grants[0].thread.is_none());
        let result = run_as(&h, &second, "a", Some(&minsu())).await;
        if rotate {
            let ask = interrupts(&result).remove(0);
            assert_eq!(ask.remember.unwrap().key, "report.v2");
            assert_eq!(seen.lock().unwrap().len(), 0);
        } else {
            assert_eq!(
                calls_named(&h, &second, "report").await[0].allowed_by,
                Some(AllowedBy::Grant)
            );
            assert_eq!(seen.lock().unwrap().len(), 1);
        }
        model.assert_done();
    }
}

crate::both!(a_running_tool_preserves_its_grant_when_a_late_lookup_fails_or_is_cancelled);
async fn a_running_tool_preserves_its_grant_when_a_late_lookup_fails_or_is_cancelled(
    backend: Backend,
) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use stonetread_core::{Message, Tool, ToolError};

    for cancel in [false, true] {
        let sent = Arc::new(AtomicUsize::new(0));
        let writes = sent.clone();
        let tool = Tool::builder("preview")
            .description("Request a scan")
            .function(move |cx, _| {
                let writes = writes.clone();
                async move {
                    cx.recheck_grant().await?;
                    writes.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, ToolError>("sent")
                }
            })
            .gate(|_, _| PermissionDecision::approval("Preview?").remember("preview"));
        let model = ScriptedProvider::new().then_call("preview", json!({}));
        let model = if cancel {
            model
        } else {
            model.then_text("The preview is unavailable.")
        };
        let Some(h) = Harness::agents_on(
            backend,
            1,
            Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
        )
        .await
        else {
            return;
        };
        let grant = h
            .a()
            .engine
            .grant(
                NewGrant::new("a", "preview")
                    .every_thread()
                    .requested_by(minsu())
                    .granted_by(minsu()),
            )
            .await
            .unwrap();
        let hold = Hold::new();
        // The gate lookup succeeds. Fault only the running tool's check.
        let fault = if cancel {
            Fault::Hold(hold.clone())
        } else {
            Fault::Before
        };
        h.a().store.fault_later("find_grant", 1, fault);
        let t = thread("recheck");
        let run = h
            .a()
            .engine
            .run(
                ask(&t, "a")
                    .message(Message::user("Map").author(minsu()))
                    .requested_by(minsu()),
            )
            .await
            .unwrap();
        if cancel {
            hold.entered().await;
            h.a().engine.cancel(&run.run_ref()).await.unwrap();
            assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
            hold.release();
        } else {
            assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
        }
        let row = calls_named(&h, &t, "preview").await.remove(0);
        assert_eq!(row.allowed_by, Some(AllowedBy::Grant));
        assert_eq!(row.grant_id, Some(grant.id));
        assert_eq!(row.retries, 0);
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        assert_eq!(h.questions(&t).await.len(), 0);
        if !cancel {
            assert_eq!(row.status, ToolCallStatus::Failed);
        }
    }
}

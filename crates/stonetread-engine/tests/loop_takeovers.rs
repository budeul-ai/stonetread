//! Group 4.16: takeovers through the agent loop (two or three engines on one store).

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    AllowedBy, Answer, Author, ModelCallPurpose, ModelSpec, QuestionId, QuestionKind,
    ToolCallStatus,
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::tools::{counting, held, send_mail};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

fn minsu() -> Author {
    person("minsu")
}

async fn take_over(h: &Harness, from: usize, to: usize) {
    h.pods[from].kill();
    h.advance(PAST_THE_LEASE);
    h.pods[to].tick_sweep().await;
}

crate::both!(takeover_restores_pending_tool_slots_and_exhausted_limits);
async fn takeover_restores_pending_tool_slots_and_exhausted_limits(backend: Backend) {
    use ToolCallStatus::{Denied, Succeeded};
    let (tool, calls) = counting("search");
    let model = ScriptedProvider::new()
        .then(Reply::call("search", json!({})).and_call("search", json!({})))
        .then_call("search", json!({}))
        .then_text("done");
    let a = agent("a")
        .tool(tool)
        .tool_call_limit("search", 1)
        .build()
        .unwrap();
    let Some(h) = Harness::agents_on(backend, 2, Parts::new(&model).agent(a)).await else {
        return;
    };
    let t = thread("limited");
    let hold = h.a().store.hold_next("start_tool_calls");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    assert_eq!(calls.get(), 0);
    take_over(&h, 0, 1).await;
    hold.release();
    assert_eq!(run.wait().await.unwrap().text(), "done");
    assert_eq!(calls.get(), 1);
    assert_eq!(
        h.calls(&t)
            .await
            .iter()
            .map(|c| c.status)
            .collect::<Vec<_>>(),
        [Succeeded, Denied, Denied]
    );
    model.assert_done();
}

crate::both!(takeover_uses_the_committed_snapshot_even_if_the_prepare_reply_was_lost);
async fn takeover_uses_the_committed_snapshot_even_if_the_prepare_reply_was_lost(backend: Backend) {
    for committed in [false, true] {
        let model = ScriptedProvider::new().then_text("done");
        let configured = |name: &str| {
            agent("a")
                .model(format!("scripted:{name}"))
                .build()
                .unwrap()
        };
        let resolver = TestResolver::with(vec![configured("original")]);
        let Some(h) =
            Harness::agents_on(backend, 2, Parts::new(&model).resolver(resolver.clone())).await
        else {
            return;
        };
        let pause = Hold::new();
        let fault = if committed {
            Fault::HoldReply(pause.clone())
        } else {
            Fault::Hold(pause.clone())
        };
        h.a().store.fault_next("prepare_run", fault);
        let run = h.a().engine.run(ask(&thread("t"), "a")).await.unwrap();
        pause.entered().await;
        assert_eq!(
            h.run(&run.run_ref()).await.agent_snapshot.is_some(),
            committed
        );

        resolver.set(vec![configured("replacement")]);
        take_over(&h, 0, 1).await;
        pause.release();
        assert_eq!(run.wait().await.unwrap().text(), "done");
        assert_eq!(h.b().store.count("prepare_run"), usize::from(!committed));
        let expected = if committed { "original" } else { "replacement" };
        assert_eq!(model.requests()[0].request.model, expected);
    }
}

crate::both!(a_takeover_during_a_model_response_asks_the_model_again);
async fn a_takeover_during_a_model_response_asks_the_model_again(backend: Backend) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(
            Reply::text("잘린 답")
                .in_pieces(2)
                .pause_after(1, pause.clone()),
        )
        .then_text("다시 한 답");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "말해 줘")))
        .await
        .unwrap();
    pause.entered().await;
    h.a().tick_flush().await;
    take_over(&h, 0, 1).await;
    let result = run.wait().await.unwrap();
    assert_eq!(result.text(), "다시 한 답");
    let messages = h.messages(&t).await;
    assert!(
        messages
            .iter()
            .any(|stored| stored.message.incomplete && stored.message.content == "잘린")
    );
    let requests = model.requests();
    assert_eq!(
        requests[1].request, requests[0].request,
        "the cut-short text is not read"
    );
    pause.release();
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_takeover_keeps_text_on_both_sides_of_a_tool_call);
async fn a_takeover_keeps_text_on_both_sides_of_a_tool_call(backend: Backend) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(
            Reply::text("before ")
                .and_call("count", json!({}))
                .and_text("after")
                .pause_after(4, pause.clone()),
        )
        .then_text("retried");
    let (tool, count) = counting("count");
    let parts = Parts::new(&model).agent(agent("a").tool(tool).build().unwrap());
    let Some(h) = Harness::agents_on(backend, 2, parts).await else {
        return;
    };
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    h.a().tick_flush().await;
    let starts = payloads(&h.events(&t).await, "TEXT_STARTED");
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0]["message"], starts[1]["message"]);

    take_over(&h, 0, 1).await;
    let result = run.wait().await.unwrap();
    pause.release();
    assert_eq!(result.text(), "retried");
    assert_eq!(count.get(), 0);
    let messages = h.messages(&t).await;
    let cut: Vec<_> = messages.iter().filter(|m| m.message.incomplete).collect();
    assert_eq!(cut.len(), 1);
    assert_eq!(cut[0].message.id.as_str(), starts[0]["message"]);
    assert_eq!(cut[0].message.content, "before after");
    let ends = payloads(&h.events(&t).await, "TEXT_FINISHED");
    assert_eq!(ends[1]["message"], starts[0]["message"]);
    assert_eq!(ends[1]["incomplete"], true);
    model.assert_done();
}

#[tokio::test]
async fn a_takeover_between_a_step_and_its_tools_gates_them_again() {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"}));
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let start = h.a().store.hold_next("finish_run");
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap();
    start.entered().await;
    take_over(&h, 0, 1).await;
    let result = run.wait().await.unwrap();
    let asks = interrupts(&result);
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(asks[0].id, QuestionId::for_call(&call.tool_call_id));
    assert_eq!(sent.get(), 0);
    start.release();
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_takeover_during_a_tool_makes_the_call_unknown);
async fn a_takeover_during_a_tool_makes_the_call_unknown(backend: Backend) {
    let hold = support::Hold::new();
    let (tool, count) = held("t", &hold);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("모릅니다");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    take_over(&h, 0, 1).await;
    hold.release();
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert!(results(&model.requests()[1]).iter().any(|(_, content)| content.starts_with("The result of this call is unknown: it was started, but no result came back. It may")));
    assert_eq!(count.get(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_takeover_keeps_the_results_already_written() {
    let hold = support::Hold::new();
    let (slow, _) = held("slow", &hold);
    let (quick, _) = counting("quick");
    let model = ScriptedProvider::new()
        .then(Reply::call("quick", json!({})).and_call("slow", json!({})))
        .then_text("done");
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(quick).tool(slow).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    support::wait_until("the quick result", || {
        let h = &h;
        let t = t.clone();
        async move { calls_named(h, &t, "quick").await[0].status == ToolCallStatus::Succeeded }
    })
    .await;
    take_over(&h, 0, 1).await;
    hold.release();
    run.wait().await.unwrap();
    assert_eq!(
        calls_named(&h, &t, "quick").await[0].status,
        ToolCallStatus::Succeeded
    );
    assert_eq!(
        calls_named(&h, &t, "slow").await[0].status,
        ToolCallStatus::Unknown
    );
    let contents: Vec<String> = results(&model.requests()[1])
        .into_iter()
        .map(|(_, c)| c)
        .collect();
    assert_eq!(contents[0], "ok");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_takeover_during_a_compaction_finishes_both_rows() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(50))
        .then(Reply::text("S").pause_after(0, pause.clone()))
        .then_text("S2")
        .then_text("done");
    let h = Harness::agents(2, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    thread_of(&h, &t, 30).await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    take_over(&h, 0, 1).await;
    run.wait().await.unwrap();
    let calls = h.base.model_calls(&run.run_ref()).await.unwrap();
    assert!(
        calls.iter().all(|call| call.finished_at.is_some()),
        "{calls:?}"
    );
    let compactions: Vec<_> = calls
        .iter()
        .filter(|call| call.purpose == ModelCallPurpose::Compaction)
        .collect();
    assert_eq!(
        compactions.len(),
        2,
        "a new row for the compaction asked again"
    );
    assert!(compactions[0].usage_estimated);
    assert_eq!(
        h.base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .unwrap()
            .summary,
        "S2"
    );
    pause.release();
    assert_eq!(model.remaining(), 0);
}

crate::both!(an_answer_on_one_engine_is_carried_on_by_the_other);
async fn an_answer_on_one_engine_is_carried_on_by_the_other(backend: Backend) {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"}))
        .then_text("보냈습니다");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(ask(&t, "a").requested_by(minsu()))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    let carrier = h
        .b()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    carrier.wait().await.unwrap();
    assert_eq!(
        h.b().store.count("start_run"),
        1,
        "pod-b started the carrying run"
    );
    assert_eq!(sent.get(), 1);
    assert_eq!(
        calls_named(&h, &t, "send_mail").await[0].allowed_by,
        Some(AllowedBy::Approval)
    );
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_takeover_while_carrying_on_before_the_approved_call_started_runs_it);
async fn a_takeover_while_carrying_on_before_the_approved_call_started_runs_it(backend: Backend) {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"}))
        .then_text("보냈습니다");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(ask(&t, "a").requested_by(minsu()))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    let start = h.a().store.hold_next("start_tool_calls");
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    start.entered().await;
    take_over(&h, 0, 1).await;
    carrier.wait().await.unwrap();
    assert_eq!(sent.get(), 1, "one run of the tool");
    start.release();
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_takeover_after_the_approved_call_started_asks_whether_to_run_again);
async fn a_takeover_after_the_approved_call_started_asks_whether_to_run_again(backend: Backend) {
    let hold = support::Hold::new();
    let (tool, count) = held("t", &hold);
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").tool(tool.approval()).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(ask(&t, "a").requested_by(minsu()))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    take_over(&h, 0, 1).await;
    hold.release();
    let retry = interrupts(&carrier.wait().await.unwrap()).remove(0);
    assert_eq!(retry.kind, QuestionKind::Retry);
    assert_eq!(
        calls_named(&h, &t, "t").await[0].status,
        ToolCallStatus::AwaitingApproval
    );
    assert_eq!(count.get(), 1);
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_retry_question_asked_on_one_engine_is_answered_and_run_on_the_other);
async fn a_retry_question_asked_on_one_engine_is_answered_and_run_on_the_other(backend: Backend) {
    let hold = support::Hold::new();
    let (tool, count) = held("t", &hold);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("다시 했습니다");
    let Some(h) = Harness::agents_on(
        backend,
        3,
        Parts::new(&model).agent(agent("a").tool(tool.approval()).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(ask(&t, "a").requested_by(minsu()))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    take_over(&h, 0, 1).await;
    hold.release();
    let retry = interrupts(&carrier.wait().await.unwrap()).remove(0);
    let next = h.pods[2]
        .engine
        .answer(&t, vec![Answer::approve(retry.id.clone())], &minsu())
        .await
        .unwrap();
    next.wait().await.unwrap();
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!((call.retries, call.status), (1, ToolCallStatus::Succeeded));
    assert_eq!(count.get(), 2);
    assert_eq!(
        h.pods[2].store.count("start_run"),
        1,
        "pod-c started the carrying run"
    );
    assert_eq!(model.remaining(), 0);
}

crate::both!(local_target_change_on_takeover_blocks_pending_calls_and_new_calls);
async fn local_target_change_on_takeover_blocks_pending_calls_and_new_calls(backend: Backend) {
    let (old, first) = counting("save");
    let (new, redirected) = counting("save");
    let (other, unrelated) = counting("other");
    let service = |tool: stonetread_core::Tool, id| {
        agent("a")
            .tool(tool.with_target(stonetread_core::ToolTarget::new("notes", id).unwrap()))
            .tool(other.clone())
            .build()
            .unwrap()
    };
    let resolver = TestResolver::with(vec![service(old, "a")]);
    let model = ScriptedProvider::new()
        .then_call("save", json!({}))
        .then(
            Reply::call("save", json!({}))
                .and_call("other", json!({}))
                .allow_unoffered(),
        )
        .then_text("done");
    let Some(h) =
        Harness::agents_on(backend, 2, Parts::new(&model).resolver(resolver.clone())).await
    else {
        return;
    };
    let t = thread("t");
    let start = h.a().store.hold_next("start_tool_calls");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    start.entered().await;
    let pending = calls_named(&h, &t, "save").await.remove(0);
    assert_eq!(pending.status, ToolCallStatus::Pending);
    assert_eq!(pending.account, None);
    resolver.set(vec![service(new, "b")]);
    take_over(&h, 0, 1).await;
    start.release();
    run.wait().await.unwrap();
    assert_eq!((first.get(), redirected.get(), unrelated.get()), (0, 0, 1));
    let calls = calls_named(&h, &t, "save").await;
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|call| call.status == ToolCallStatus::Failed)
    );
    for request in model.requests().iter().skip(1) {
        assert_eq!(request.request.tools.len(), 1);
        assert_eq!(request.request.tools[0].name, "other");
    }
    model.assert_done();
}

crate::both!(local_target_change_on_takeover_never_retries_an_unknown_call_elsewhere);
async fn local_target_change_on_takeover_never_retries_an_unknown_call_elsewhere(backend: Backend) {
    let hold = Hold::new();
    let (tool, first) = held("save", &hold);
    let (replacement, redirected) = counting("save");
    let service = |tool: stonetread_core::Tool, id| {
        let target = stonetread_core::ToolTarget::new("notes", id).unwrap();
        let connection = stonetread_core::ToolConnection::new("card", minsu()).unwrap();
        agent("a")
            .tool(
                tool.idempotent()
                    .with_connection(connection)
                    .with_target(target),
            )
            .build()
            .unwrap()
    };
    let resolver = TestResolver::with(vec![service(tool, "a")]);
    let model = ScriptedProvider::new()
        .then_call("save", json!({}))
        .then_text("unknown");
    let Some(h) =
        Harness::agents_on(backend, 2, Parts::new(&model).resolver(resolver.clone())).await
    else {
        return;
    };
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    resolver.set(vec![service(replacement, "b")]);
    take_over(&h, 0, 1).await;
    hold.release();
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "save").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(
        call.target
            .as_ref()
            .map(stonetread_core::ToolTarget::as_str),
        Some("local:v1:notes:a")
    );
    assert_eq!(call.account.as_deref(), Some("card"));
    assert_eq!(call.account_owner, Some(minsu()));
    assert_eq!((first.get(), redirected.get()), (1, 0));
    assert_empty(&model.requests()[1].request.tools);
    model.assert_done();
}

crate::both!(remote_takeover_requires_the_same_account_owner_and_policy);
async fn remote_takeover_requires_the_same_account_owner_and_policy(backend: Backend) {
    use stonetread_core::ToolsetPolicy;
    use support::toolset::{TestToolset, toolset_tool};

    for change in ["account", "owner", "policy", "target", "remove"] {
        let (other, unrelated) = counting("other");
        let make = |changed| {
            let label = if changed && change == "account" {
                "conn-2"
            } else {
                "conn-1"
            };
            let owner = if changed && change == "owner" {
                "new"
            } else {
                "original"
            };
            let mut policy = ToolsetPolicy::closed("restricted").open(["save"]);
            if changed && change == "policy" {
                policy = policy.trust_read_only_hint();
            }
            let mut remote = TestToolset::new("docs", vec![toolset_tool("save", &[])])
                .account(label)
                .owner(person(owner))
                .policy(policy);
            if !changed || change != "remove" {
                let id = if changed && change == "target" {
                    "other"
                } else {
                    "original"
                };
                remote.target = Some(stonetread_core::ToolTarget::new("notes", id).unwrap());
            }
            (
                agent("a")
                    .tool(other.clone())
                    .toolset(remote.clone())
                    .build()
                    .unwrap(),
                remote,
            )
        };
        let (original, before) = make(false);
        let resolver = TestResolver::with(vec![original]);
        let model = ScriptedProvider::new()
            .then_call("docs__save", json!({}))
            .then(
                Reply::call("docs__save", json!({}))
                    .and_call("other", json!({}))
                    .allow_unoffered(),
            )
            .then_text("done");
        let Some(h) =
            Harness::agents_on(backend, 2, Parts::new(&model).resolver(resolver.clone())).await
        else {
            return;
        };
        let t = thread("t");
        let hold = h.a().store.hold_next("start_tool_calls");
        let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
        hold.entered().await;
        let (next, after) = make(true);
        resolver.set(vec![next]);
        take_over(&h, 0, 1).await;
        hold.release();
        run.wait().await.unwrap();
        assert_eq!(
            (before.calls().len(), after.calls().len(), unrelated.get()),
            (0, 0, 1)
        );
        let calls = calls_named(&h, &t, "docs__save").await;
        let code = if change == "policy" {
            "TOOLSET_TOOL_CHANGED"
        } else {
            "TOOLSET_ACCOUNT_CHANGED"
        };
        assert_eq!(calls.len(), 2);
        for call in calls {
            assert_eq!(call.status, ToolCallStatus::Denied, "{change}");
            assert!(call.error.unwrap().contains(code), "{change}");
        }
        for request in model.requests().iter().skip(1) {
            assert_eq!(request.request.tools.len(), 1);
            assert_eq!(request.request.tools[0].name, "other");
        }
        model.assert_done();
    }
}

#[tokio::test]
async fn takeover_revalidates_picked_skill_files_and_bindings_before_exposing_them() {
    use stonetread_core::{Approval, Skill, SkillToolset};
    for change in [
        "none",
        "policy",
        "added",
        "removed",
        "body",
        "attachment",
        "binding",
    ] {
        let dir = std::env::temp_dir()
            .join(format!("st-takeover-{}-{change}", std::process::id()))
            .join("notes");
        std::fs::create_dir_all(&dir).unwrap();
        let (lookup, reads) = counting("lookup");
        let build = |next: bool| {
            let body = if next && change == "body" {
                "changed body"
            } else {
                "original"
            };
            let text = if next && change == "attachment" {
                "changed file"
            } else {
                "private file"
            };
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: notes\ndescription: Notes\n---\n{body}"),
            )
            .unwrap();
            std::fs::write(dir.join("format.md"), text).unwrap();
            let mut skill = Skill::from_dir(&dir).unwrap();
            if !((next && change == "removed") || (!next && change == "added")) {
                let message = if next && change == "policy" {
                    "Changed?"
                } else {
                    "Read?"
                };
                skill = skill.approval(Approval::new().message(message));
            }
            let mut binding = SkillToolset::new(skill).tool(lookup.clone());
            if next && change == "binding" {
                binding = binding.tool(counting("more").0);
            }
            agent("a").skill_toolset(binding).build().unwrap()
        };
        let pause = Pause::new();
        let model = ScriptedProvider::new()
            .then(Reply::text("interrupted").pause_after(0, pause.clone()))
            .then(
                Reply::call(
                    "read_skill_file",
                    json!({"name":"notes","path":"format.md"}),
                )
                .and_call("read_skill", json!({"name":"notes"}))
                .and_call("lookup", json!({}))
                .allow_unoffered(),
            )
            .then_text("done");
        let resolver = TestResolver::with(vec![build(false)]);
        let h = Harness::agents(2, Parts::new(&model).resolver(resolver.clone())).await;
        let t = thread("t");
        let run = h
            .a()
            .engine
            .run(ask(&t, "a").skill("notes").requested_by(minsu()))
            .await
            .unwrap();
        pause.entered().await;
        resolver.set(vec![build(true)]);
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
        take_over(&h, 0, 1).await;
        run.wait().await.unwrap();
        let valid = change == "none";
        let requests = model.requests();
        assert_eq!(
            requests[1].tool_names().contains(&"lookup"),
            valid,
            "{change}"
        );
        assert_eq!(reads.get(), usize::from(valid), "{change}");
        let answers = results(&requests[2]);
        assert_eq!(
            answers.iter().any(|(_, v)| v == "private file"),
            valid,
            "{change}"
        );
        assert!(
            !answers
                .iter()
                .any(|(_, v)| v.contains("changed file") || v.contains("changed body"))
        );
        assert_empty(&h.questions(&t).await);
    }
}

crate::both!(takeover_restores_a_committed_guarded_read_without_a_tool_binding);
async fn takeover_restores_a_committed_guarded_read_without_a_tool_binding(backend: Backend) {
    use stonetread_core::{Approval, NewGrant, Skill};
    let pause = Pause::new();
    let skill = Skill::builder("notes")
        .description("Notes")
        .approval(Approval::new().remember_by_name())
        .revision("r1")
        .loader(|| async { Ok::<_, String>("version one ".repeat(8000)) })
        .build();
    // Put the receipt on the next page of committed tool results.
    let before = (1..32).fold(Reply::call("ping", json!({})), |step, _| {
        step.and_call("ping", json!({}))
    });
    let model = ScriptedProvider::new()
        .then(before)
        .then_call("read_skill", json!({"name":"notes"}))
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then_call("read_skill", json!({"name":"notes"}))
        .then_text("finished");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(
            agent("a")
                .skill(skill)
                .tool(counting("ping").0)
                .context_policy(stonetread_core::ContextPolicy::new().tool_result_limit(1024))
                .build()
                .unwrap(),
        ),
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
            NewGrant::new("a", "skill.notes")
                .requested_by(minsu())
                .every_thread()
                .granted_by(minsu()),
        )
        .await
        .unwrap();
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap();
    pause.entered().await;
    h.a().engine.revoke_grant(grant.id, &minsu()).await.unwrap();
    take_over(&h, 0, 1).await;
    run.wait().await.unwrap();
    let calls = calls_named(&h, &t, "read_skill").await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].allowed_by, Some(AllowedBy::Grant));
    assert_eq!(calls[1].allowed_by, Some(AllowedBy::Gate));
    assert_eq!(calls[1].status, ToolCallStatus::Succeeded);
    assert_empty(&h.questions(&t).await);
}

crate::both!(takeover_does_not_restore_revoked_delegation_or_expand_call_limits);
async fn takeover_does_not_restore_revoked_delegation_or_expand_call_limits(backend: Backend) {
    use stonetread_core::Subagent;
    let (tool, calls) = counting("search");
    let model = ScriptedProvider::new()
        .then(Reply::call("search", json!({})).and_call("search", json!({})))
        .then_text("done");
    let original = agent("a")
        .tool(tool.clone())
        .tool_call_limit("search", 1)
        .subagent(Subagent::new("b").description("review"))
        .build()
        .unwrap();
    let resolver = TestResolver::with(vec![original, agent("b").build().unwrap()]);
    let Some(h) =
        Harness::agents_on(backend, 2, Parts::new(&model).resolver(resolver.clone())).await
    else {
        return;
    };
    let pause = Hold::new();
    h.a()
        .store
        .fault_next("prepare_run", Fault::HoldReply(pause.clone()));
    let run = h.a().engine.run(ask(&thread("t"), "a")).await.unwrap();
    pause.entered().await;
    assert!(h.run(&run.run_ref()).await.agent_snapshot.is_some());
    resolver.set(vec![
        agent("a")
            .tool(tool)
            .tool_call_limit("search", 2)
            .build()
            .unwrap(),
        agent("b").build().unwrap(),
    ]);
    take_over(&h, 0, 1).await;
    pause.release();
    assert_eq!(run.wait().await.unwrap().text(), "done");
    let req = model.requests();
    assert!(!req[0].tool_names().contains(&"delegate_task"));
    assert_eq!(calls.get(), 1);
}

//! Round 3: hammering the approval carrying (restructured in ad64ea0: one table decides what a
//! run does with a call that waited; the continuation sweep is gone, a carrier is picked or
//! made in the transaction of the answer or of the expiry). Memory store, two `Runtime`s on it
//! where a second process matters, the scripted model.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{ClientToolResult, Outcome, PendingQuestion, QuestionKind};

/// How often each tool ran, shared by the runtimes of one test (cx.data).
#[derive(Clone, Default)]
struct Ran {
    pay: Arc<AtomicUsize>,
    ship: Arc<AtomicUsize>,
    hang_first: Arc<AtomicUsize>,
}

/// Pays out; asks first. The first run of it hangs when `hang_first` is 0 (a slow bank), so a
/// process can die in the middle of it.
#[tool(approval)]
async fn pay(cx: &ToolContext, order_id: String) -> ToolResult<String> {
    let ran = cx.data::<Ran>();
    let n = ran.pay.fetch_add(1, Ordering::SeqCst);
    if n == 0 && ran.hang_first.load(Ordering::SeqCst) == 0 {
        std::future::pending::<()>().await;
    }
    Ok(format!("paid {order_id}"))
}

/// Ships an order; asks first.
#[tool(approval)]
async fn ship(cx: &ToolContext, order_id: String) -> ToolResult<String> {
    cx.data::<Ran>().ship.fetch_add(1, Ordering::SeqCst);
    Ok(format!("shipped {order_id}"))
}

/// Pays out; asks first, and the question expires after 300 ms.
#[tool(gate = quick_gate)]
async fn quick_pay(cx: &ToolContext, order_id: String) -> ToolResult<String> {
    cx.data::<Ran>().pay.fetch_add(1, Ordering::SeqCst);
    Ok(format!("paid {order_id}"))
}

fn quick_gate(args: &QuickPayArgs, _cx: &ToolContext) -> PermissionDecision {
    PermissionDecision::approval(format!("pay {}?", args.order_id))
        .expires_in(Duration::from_millis(300))
}

fn agent() -> Agent {
    Agent::builder("ops")
        .model("scripted")
        .tools([pay(), ship(), quick_pay()])
        .build()
        .expect("agent")
}

async fn process(
    store: &MemoryStore,
    model: &ScriptedProvider,
    ran: &Ran,
    name: &str,
) -> anyhow::Result<Runtime> {
    Ok(Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .agent(agent())
        .data(ran.clone())
        .worker(stonetread::WorkerSettings {
            lease_duration: Duration::from_millis(600),
            flush_interval: Duration::from_millis(20),
            name: name.to_owned(),
            ..stonetread::WorkerSettings::default()
        })
        .limits(stonetread::ExecutionLimits {
            client_tool_timeout: Duration::from_millis(500),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await?)
}

/// Waits until the model has had `n` requests (the work went on somewhere).
async fn requests(model: &ScriptedProvider, n: usize, limit: Duration) -> bool {
    let start = Instant::now();
    while model.requests().len() < n {
        if start.elapsed() > limit {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

fn last_tool_text(model: &ScriptedProvider) -> String {
    model
        .requests()
        .last()
        .and_then(|r| {
            r.messages()
                .iter()
                .rev()
                .find(|m| matches!(m, stonetread::model::ChatMessage::Tool { .. }))
                .map(|m| m.text().to_owned())
        })
        .unwrap_or_default()
}

async fn ask(
    rt: &Runtime,
    t: &ThreadId,
    who: &Author,
    text: &str,
) -> anyhow::Result<Vec<PendingQuestion>> {
    let result = rt
        .run(RunRequest::new(t, "ops").message(Message::user(text).author(who.clone())))
        .await?
        .wait()
        .await?;
    match result.outcome {
        Outcome::Interrupted(asks) => Ok(asks),
        other => anyhow::bail!("expected a question, got {other:?}"),
    }
}

/// An approval that nobody answers expires; the model is told and the agent's work goes on.
#[tokio::test]
async fn r3_an_expired_approval_is_told_and_not_run() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("quick_pay", json!({"order_id": "A-1"}))
        .then_text("it expired");
    let (store, ran) = (MemoryStore::new(), Ran::default());
    let rt = process(&store, &model, &ran, "one").await?;
    let t = ThreadId::generate();
    ask(&rt, &t, &Author::user("a"), "pay A-1").await?;
    assert!(
        requests(&model, 2, Duration::from_secs(15)).await,
        "nothing carried the expired call on"
    );
    let told = last_tool_text(&model);
    println!("expired: the model read {told:?}");
    assert_eq!(ran.pay.load(Ordering::SeqCst), 0);
    assert!(told.to_lowercase().contains("expire"), "{told}");
    assert!(rt.snapshot(&t).await?.pending_questions.is_empty());
    rt.shutdown().await;
    Ok(())
}

/// The process that took the answer dies right after it answered: the other one carries the
/// approved call out, once.
#[tokio::test]
async fn r3_kill_between_the_answer_and_the_call() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("pay", json!({"order_id": "A-1"}))
        .then_text("paid");
    let (store, ran) = (MemoryStore::new(), Ran::default());
    ran.hang_first.store(1, Ordering::SeqCst); // the bank answers at once here
    let (one, two) = (
        process(&store, &model, &ran, "one").await?,
        process(&store, &model, &ran, "two").await?,
    );
    let t = ThreadId::generate();
    let a = Author::user("a");
    let asks = ask(&one, &t, &a, "pay A-1").await?;
    let started = Instant::now();
    let carrier = one.answer(&t, [Answer::approve(&asks[0].id)], &a).await?;
    one.test_control().kill().await;
    let result = tokio::time::timeout(Duration::from_secs(20), carrier.wait()).await??;
    println!(
        "kill after answer: {:?} after {:?}; pay ran {} time(s)",
        result.outcome,
        started.elapsed(),
        ran.pay.load(Ordering::SeqCst)
    );
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );
    assert_eq!(ran.pay.load(Ordering::SeqCst), 1);
    two.shutdown().await;
    Ok(())
}

/// A kill in the middle of an approved call; the retry question is approved (run once more) or
/// declined (not run again, the model told).
#[tokio::test]
async fn r3_kill_mid_call_then_the_retry_question() -> anyhow::Result<()> {
    for approve_retry in [true, false] {
        let model = ScriptedProvider::new()
            .then_call("pay", json!({"order_id": "A-1"}))
            .then_text("done");
        let (store, ran) = (MemoryStore::new(), Ran::default());
        let (one, two) = (
            process(&store, &model, &ran, "one").await?,
            process(&store, &model, &ran, "two").await?,
        );
        let t = ThreadId::generate();
        let a = Author::user("a");
        let asks = ask(&one, &t, &a, "pay A-1").await?;
        one.answer(&t, [Answer::approve(&asks[0].id)], &a).await?;
        // The bank hangs on the first payment; die in the middle of it.
        let start = Instant::now();
        while ran.pay.load(Ordering::SeqCst) == 0 && start.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        one.test_control().kill().await;
        let mut retry = None;
        let start = Instant::now();
        while retry.is_none() && start.elapsed() < Duration::from_secs(15) {
            retry = two
                .snapshot(&t)
                .await?
                .pending_questions
                .into_iter()
                .find(|q| q.kind == QuestionKind::Retry);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let retry = retry.expect("a retry question after the takeover");
        println!(
            "retry question after {:?}: {:?}",
            start.elapsed(),
            retry.message
        );
        let answer = if approve_retry {
            Answer::approve(&retry.id)
        } else {
            Answer::reject(&retry.id).reason("I checked: it went out")
        };
        let carrier = two.answer(&t, [answer], &a).await?;
        let result = tokio::time::timeout(Duration::from_secs(20), carrier.wait()).await??;
        let told = last_tool_text(&model);
        println!(
            "retry {}: {:?}; pay ran {} time(s); the model read {told:?}",
            if approve_retry {
                "approved"
            } else {
                "declined"
            },
            result.outcome,
            ran.pay.load(Ordering::SeqCst)
        );
        assert!(
            matches!(result.outcome, Outcome::Succeeded),
            "{:?}",
            result.outcome
        );
        if approve_retry {
            assert_eq!(ran.pay.load(Ordering::SeqCst), 2);
            assert_eq!(told, "paid A-1");
        } else {
            assert_eq!(ran.pay.load(Ordering::SeqCst), 1);
            assert!(told.to_lowercase().contains("unknown"), "{told}");
        }
        two.shutdown().await;
    }
    Ok(())
}

/// Two approvals asked in one step: answered together, and answered one by one (the second
/// refused). Each tool runs at most once; a refused one never.
#[tokio::test]
async fn r3_two_approvals_in_one_step() -> anyhow::Result<()> {
    for together in [true, false] {
        let model = ScriptedProvider::new()
            .then(
                Reply::call("pay", json!({"order_id": "A-1"}))
                    .and_call("ship", json!({"order_id": "A-1"})),
            )
            .then_text("done");
        let (store, ran) = (MemoryStore::new(), Ran::default());
        ran.hang_first.store(1, Ordering::SeqCst);
        let rt = process(&store, &model, &ran, "one").await?;
        let t = ThreadId::generate();
        let a = Author::user("a");
        let asks = ask(&rt, &t, &a, "pay and ship A-1").await?;
        assert_eq!(asks.len(), 2, "{asks:?}");
        let result = if together {
            rt.answer(
                &t,
                [Answer::approve(&asks[0].id), Answer::approve(&asks[1].id)],
                &a,
            )
            .await?
            .wait()
            .await?
        } else {
            let first = rt.answer(&t, [Answer::approve(&asks[0].id)], &a).await?;
            let mid = rt.snapshot(&t).await?.pending_questions.len();
            let second = rt
                .answer(&t, [Answer::reject(&asks[1].id).reason("not yet")], &a)
                .await?;
            println!(
                "one by one: after the first answer {mid} question(s) open; handles {} and {}",
                first.run_id, second.run_id
            );
            second.wait().await?
        };
        println!(
            "two approvals ({}): {:?}; pay {} ship {}; model requests {}",
            if together { "together" } else { "one by one" },
            result.outcome,
            ran.pay.load(Ordering::SeqCst),
            ran.ship.load(Ordering::SeqCst),
            model.requests().len()
        );
        assert!(
            matches!(result.outcome, Outcome::Succeeded),
            "{:?}",
            result.outcome
        );
        assert_eq!(ran.pay.load(Ordering::SeqCst), 1);
        assert_eq!(ran.ship.load(Ordering::SeqCst), usize::from(together));
        assert_eq!(
            model.requests().len(),
            2,
            "the model was asked again before both were decided"
        );
        model.assert_done();
        rt.shutdown().await;
    }
    Ok(())
}

/// A stop racing an answer, many times: the call runs at most once, nothing stays open, and a
/// call that did not run never runs later.
#[tokio::test]
async fn r3_a_stop_racing_an_answer() -> anyhow::Result<()> {
    let mut ran_count = [0usize; 2];
    for round in 0..20 {
        let model = ScriptedProvider::new()
            .then_call("pay", json!({"order_id": "A-1"}))
            .then_text("paid")
            .then_text("later");
        let (store, ran) = (MemoryStore::new(), Ran::default());
        ran.hang_first.store(1, Ordering::SeqCst);
        let (one, two) = (
            process(&store, &model, &ran, "one").await?,
            process(&store, &model, &ran, "two").await?,
        );
        let t = ThreadId::generate();
        let a = Author::user("a");
        let asks = ask(&one, &t, &a, "pay A-1").await?;
        let (answered, stopped) = tokio::join!(
            one.answer(&t, [Answer::approve(&asks[0].id)], &a),
            two.cancel_thread(&t)
        );
        stopped?;
        if let Ok(h) = &answered {
            let _ = tokio::time::timeout(Duration::from_secs(10), h.wait()).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let after = ran.pay.load(Ordering::SeqCst);
        assert!(after <= 1, "round {round}: ran {after} times");
        assert!(
            two.snapshot(&t).await?.pending_questions.is_empty(),
            "round {round}: a question stayed open"
        );
        // A later run of the agent does not run a call that did not run.
        let follow = two
            .run(
                RunRequest::new(&t, "ops")
                    .message(Message::user("anything else?").author(a.clone())),
            )
            .await?;
        let _ = tokio::time::timeout(Duration::from_secs(10), follow.wait()).await;
        assert_eq!(
            ran.pay.load(Ordering::SeqCst),
            after,
            "round {round}: a later run executed the call"
        );
        ran_count[after] += 1;
        one.shutdown().await;
        two.shutdown().await;
    }
    println!(
        "stop racing an answer, 20 rounds: the call ran in {} and did not in {}",
        ran_count[1], ran_count[0]
    );
    Ok(())
}

/// A client tool's result on time and too late (client_tool_timeout 500 ms).
#[tokio::test]
async fn r3_client_tool_result_on_time_and_late() -> anyhow::Result<()> {
    for late in [false, true] {
        let model = ScriptedProvider::new()
            .then_call("pick_date", json!({}))
            .then_text("noted")
            .then_text("noted again");
        let (store, ran) = (MemoryStore::new(), Ran::default());
        let rt = process(&store, &model, &ran, "one").await?;
        let t = ThreadId::generate();
        let tool = stonetread::agui::Tool::builder("pick_date")
            .description("Lets the person pick a delivery date.")
            .parameters(json!({"type": "object"}))
            .build();
        let result = rt
            .run(
                RunRequest::new(&t, "ops")
                    .message(Message::user("when?").author("user:a"))
                    .client_tools(vec![tool]),
            )
            .await?
            .wait()
            .await?;
        let call = result.client_tool_calls[0].clone();
        if late {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        let next = rt
            .submit_tool_results(&t, vec![ClientToolResult::new(&call.id, "Tuesday")])
            .await?;
        if late {
            println!("late result: {} run(s) carried it on", next.len());
            // The next run of the agent reads what became of the call.
            rt.run(RunRequest::new(&t, "ops").message(Message::user("so?").author("user:a")))
                .await?
                .wait()
                .await?;
        } else {
            next[0].wait().await?;
        }
        let told = last_tool_text(&model);
        println!(
            "client tool {}: the model read {told:?}",
            if late { "late" } else { "on time" }
        );
        if late {
            assert!(!told.contains("Tuesday"), "a late result was used: {told}");
        } else {
            assert_eq!(told, "Tuesday");
        }
        rt.shutdown().await;
    }
    Ok(())
}

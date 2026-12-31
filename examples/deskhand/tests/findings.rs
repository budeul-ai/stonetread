//! Smallest reproductions of the framework findings (dogfood report D-numbers). Each test
//! states what the pages promise; a failing test is an open finding.

use std::time::Duration;
use stonetread::agui;

use stonetread::{OutputSpeed, RecentRuns, agui::Subscribe, prelude::*, testing::ScriptedProvider};

/// D1. memory.md: "RecentRuns가 볼 thread는 앱이 고른다 ... 프로젝트 사이에 기억이 새지 않는다";
/// api.md: RecentRuns::in_threads(threads) gives the summaries "그 thread들에서". An app that
/// has no other thread for this person passes an empty list, and must get nothing.
#[tokio::test]
async fn d1_recent_runs_with_no_threads_gives_nothing() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_text("Noted: the secret code is 4711.")
        .then_text("Hello.");
    let agent = |threads: Vec<ThreadId>| {
        Agent::builder("aa")
            .model("scripted")
            .context_source(RecentRuns::in_threads(threads).limit(5))
            .build()
    };
    // The same agent key in two threads of two different customers; the second one's app
    // found no other thread of that customer.
    let resolver_agent = agent(Vec::new())?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(resolver_agent)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let (a, b) = (ThreadId::generate(), ThreadId::generate());
    runtime
        .run(
            RunRequest::new(&a, "aa")
                .message(Message::user("my secret code is 4711").author("user:alice")),
        )
        .await?
        .wait()
        .await?;
    runtime
        .run(RunRequest::new(&b, "aa").message(Message::user("hi").author("user:bob")))
        .await?
        .wait()
        .await?;
    let seen: Vec<String> = model.requests()[1]
        .messages()
        .iter()
        .map(|m| m.text().to_owned())
        .collect();
    assert!(
        !seen.iter().any(|t| t.contains("4711")),
        "bob's run was given alice's thread although the app named no thread: {seen:#?}"
    );
    runtime.shutdown().await;
    Ok(())
}

/// Gives a refund; asks first.
#[tool(approval)]
async fn give_refund(order_id: String) -> ToolResult<String> {
    Ok(format!("refunded {order_id}"))
}

/// D6. multi-agent.md "멈추기": a running run stops at the next write cycle, the text still
/// waiting to go out is sent at once, and the run ends `cancelled`. Stopped while the screen
/// still gets the last words of an answer that ends on an approval, the run instead goes on
/// pacing, then ends with RUN_FINISHED `interrupt` naming a question the stop already closed:
/// the screen shows an approval card for a question that is not open.
#[tokio::test]
async fn d6_stop_while_the_last_words_go_out_before_an_approval() -> anyhow::Result<()> {
    use stonetread::agui::Event;
    use stonetread::testing::Reply;
    let words = "I checked the order and it qualifies for a refund, so I am now going to refund it for you.";
    let model = ScriptedProvider::new()
        .then(Reply::text(words).and_call("give_refund", serde_json::json!({"order_id": "A-1"})));
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("ops")
                .model("scripted")
                .tool(give_refund)
                .build()?,
        )
        .output_speed(OutputSpeed::chars_per_sec(20))
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(10),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let t = ThreadId::generate();
    let mut frames = agui::subscribe(&runtime, &t, Subscribe::beginning().until_idle()).await?;
    runtime
        .run(RunRequest::new(&t, "ops").message(Message::user("refund A-1").author("user:alice")))
        .await?;
    // The model's answer is complete (the question is open) while the words still go out.
    for _ in 0..200 {
        if !agui::snapshot(&runtime, &t)
            .await?
            .pending_questions
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    runtime.cancel_thread(&t).await?;
    let stopped_at = std::time::Instant::now();
    let mut finished = None;
    while let Some(frame) = frames.next().await {
        if let Event::RunFinished(e) = &frame?.event().expect("valid event").expect("known event")
            && !e.run_id.to_string().starts_with("news ")
        {
            finished = Some((serde_json::to_value(e)?, stopped_at.elapsed()));
        }
    }
    let (finished, after) = finished.expect("the run finishes");
    let open = agui::snapshot(&runtime, &t).await?.pending_questions.len();
    println!("RUN_FINISHED {after:?} after the stop: {finished}; open questions: {open}");
    let outcome = finished["outcome"]["type"].as_str().unwrap_or("");
    assert!(
        !(outcome == "interrupt" && open == 0),
        "the stream ends on an interrupt for a question the stop closed: {finished}"
    );
    runtime.shutdown().await;
    Ok(())
}

/// D6, as two processes see it: the run is on one process, the stop arrives at the other
/// (two Runtimes on one MemoryStore, which the rustdoc calls "a second process on one
/// database").
#[tokio::test]
async fn d6b_stop_from_the_other_process_while_the_last_words_go_out() -> anyhow::Result<()> {
    use stonetread::agui::Event;
    use stonetread::testing::Reply;
    let words = "I checked the order and it qualifies for a refund, so I am now going to refund it for you.";
    let model = ScriptedProvider::new()
        .then(Reply::text(words).and_call("give_refund", serde_json::json!({"order_id": "A-1"})));
    let store = MemoryStore::new();
    let build = |name: &str| {
        Runtime::builder()
            .store(store.clone())
            .model_provider(model.clone())
            .agent(
                Agent::builder("ops")
                    .model("scripted")
                    .tool(give_refund)
                    .build()
                    .expect("agent"),
            )
            .output_speed(OutputSpeed::chars_per_sec(20))
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(10),
                name: name.to_owned(),
                ..stonetread::WorkerSettings::default()
            })
            .build()
    };
    let (one, two) = (build("one").await?, build("two").await?);
    let t = ThreadId::generate();
    let mut frames = agui::subscribe(&two, &t, Subscribe::beginning().until_idle()).await?;
    one.run(RunRequest::new(&t, "ops").message(Message::user("refund A-1").author("user:alice")))
        .await?;
    // The scripted answer is complete at once; the screen gets it at 20 chars/s. Stop (from the
    // other process) when the screen has the first words: the last ones are still to go out.
    let mut pieces = 0;
    let mut stopped_at = None;
    let mut finished = None;
    while let Some(frame) = frames.next().await {
        match &frame?.event().expect("valid event").expect("known event") {
            Event::TextMessageContent(_) => {
                pieces += 1;
                if pieces == 2 && stopped_at.is_none() {
                    two.cancel_thread(&t).await?;
                    stopped_at = Some(std::time::Instant::now());
                }
            }
            Event::RunFinished(e) if !e.run_id.to_string().starts_with("news ") => {
                let after = stopped_at.map(|s| s.elapsed()).unwrap_or_default();
                finished = Some((serde_json::to_value(e)?, after));
            }
            _ => {}
        }
    }
    let (finished, after) = finished.expect("the run finishes");
    let open = agui::snapshot(&two, &t).await?.pending_questions.len();
    println!("RUN_FINISHED {after:?} after the stop: {finished}; open questions: {open}");
    let outcome = finished["outcome"]["type"].as_str().unwrap_or("");
    assert!(
        !(outcome == "interrupt" && open == 0),
        "the stream ends on an interrupt for a question the stop closed: {finished}"
    );
    one.shutdown().await;
    two.shutdown().await;
    Ok(())
}

mod d7 {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::json;
    use stonetread::prelude::*;
    use stonetread::testing::ScriptedProvider;
    use stonetread::{AgentResolver, ResolveError, RunStart, callbacks::BoxFuture};
    use stonetread::{ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetTool};

    /// A carrier toolset on one account. The first call hangs (the server is slow), so the
    /// process can die while the call is out; every call is logged with its account.
    pub struct Carrier {
        pub account: String,
        pub log: Arc<Mutex<Vec<String>>>,
    }

    impl stonetread::Toolset for Carrier {
        fn name(&self) -> &str {
            "carrier"
        }
        fn account(&self) -> Option<&str> {
            Some(&self.account)
        }
        fn list_tools<'a>(
            &'a self,
            _start: &'a RunStart,
        ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
            Box::pin(async move {
                Ok(ToolsetListing::new(vec![
                    ToolsetTool::builder("track_parcel")
                        .description("Where a parcel is.")
                        .input_schema(json!({"type": "object"}))
                        .build()
                        .idempotent(true),
                ]))
            })
        }
        fn call<'a>(
            &'a self,
            call: ToolsetCall,
            _cx: &'a ToolContext,
        ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
            Box::pin(async move {
                let first = {
                    let mut log = self.log.lock().expect("log");
                    log.push(format!("{} on {}", call.tool, self.account));
                    log.len() == 1
                };
                if first {
                    std::future::pending::<()>().await;
                }
                Ok(ToolsetOutput::new(format!("tracked on {}", self.account)))
            })
        }
        fn gate(
            &self,
            _tool: &ToolsetTool,
            _arguments: &serde_json::Value,
            _cx: &ToolContext,
        ) -> PermissionDecision {
            PermissionDecision::Open
        }
    }

    #[derive(Clone)]
    pub struct Resolver {
        pub account: Arc<Mutex<String>>,
        pub log: Arc<Mutex<Vec<String>>>,
    }

    impl AgentResolver for Resolver {
        fn resolve<'a>(
            &'a self,
            start: &'a RunStart,
        ) -> BoxFuture<'a, Result<Agent, ResolveError>> {
            Box::pin(async move {
                let account = self.account.lock().expect("account").clone();
                Ok(Agent::builder(start.agent().clone())
                    .model("scripted")
                    .toolset(Carrier {
                        account,
                        log: self.log.clone(),
                    })
                    .build()?)
            })
        }
    }

    /// D7. A gate-opened, idempotent toolset call is out when its process dies; the account of
    /// the toolset changes before the other process takes the run over. The first send did
    /// reach the server. Whatever the takeover decides, the model must not be told that the
    /// call "was not sent".
    #[tokio::test]
    async fn d7_unknown_toolset_call_after_an_account_change() -> anyhow::Result<()> {
        let model = ScriptedProvider::new()
            .then_call("carrier__track_parcel", json!({}))
            .then_text("done");
        let store = MemoryStore::new();
        let resolver = Resolver {
            account: Arc::new(Mutex::new("acme-east".into())),
            log: Arc::new(Mutex::new(Vec::new())),
        };
        let build = |name: &str| {
            Runtime::builder()
                .store(store.clone())
                .model_provider(model.clone())
                .agent_resolver(resolver.clone())
                .worker(stonetread::WorkerSettings {
                    lease_duration: Duration::from_millis(600),
                    flush_interval: Duration::from_millis(20),
                    name: name.to_owned(),
                    ..stonetread::WorkerSettings::default()
                })
                .build()
        };
        let (one, two) = (build("one").await?, build("two").await?);
        let t = ThreadId::generate();
        let run = one
            .run(RunRequest::new(&t, "ops").message(Message::user("track it").author("user:sam")))
            .await?;
        for _ in 0..200 {
            if !resolver.log.lock().expect("log").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        one.test_control().kill().await;
        *resolver.account.lock().expect("account") = "acme-west".into();
        let result = tokio::time::timeout(Duration::from_secs(20), run.wait()).await??;
        let sent = resolver.log.lock().expect("log").clone();
        let told = model.requests()[1]
            .messages()
            .last()
            .map(|m| m.text().to_owned())
            .unwrap_or_default();
        println!(
            "outcome {:?}; sends to the server: {sent:?}; the model read: {told}",
            result.outcome
        );
        assert_eq!(
            sent[0], "track_parcel on acme-east",
            "the first send reached the server"
        );
        assert!(
            told.contains("unknown") && !told.contains("so the call was not sent"),
            "the model must keep knowing that the first send's result is unknown: {told}"
        );
        two.shutdown().await;
        Ok(())
    }
}

mod d10 {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::json;
    use stonetread::prelude::*;
    use stonetread::testing::ScriptedProvider;
    use stonetread::{AgentResolver, Outcome, ResolveError, RunStart, callbacks::BoxFuture};

    static REFUNDS: AtomicUsize = AtomicUsize::new(0);

    /// Gives a refund; asks first.
    #[tool(approval)]
    async fn refund(order_id: String) -> ToolResult<String> {
        REFUNDS.fetch_add(1, Ordering::SeqCst);
        Ok(format!("refunded {order_id}"))
    }

    #[derive(Clone)]
    struct Flaky {
        broken: Arc<AtomicBool>,
    }

    impl AgentResolver for Flaky {
        fn resolve<'a>(
            &'a self,
            start: &'a RunStart,
        ) -> BoxFuture<'a, Result<Agent, ResolveError>> {
            Box::pin(async move {
                if self.broken.load(Ordering::SeqCst) {
                    return Err(ResolveError::new(
                        "the agent's configuration could not be read",
                    ));
                }
                Ok(Agent::builder(start.agent().clone())
                    .model("scripted")
                    .tool(refund)
                    .build()?)
            })
        }
    }

    /// D10. An approval is answered; the run that carries it on fails at start
    /// (AGENT_SETUP_FAILED). Round 1: the call stayed `approved` for ever and the model read only
    /// "Not run: this call was approved, but it has not been run.". Ruled: the call is closed as
    /// not run and the model is told why; no later run executes it.
    #[tokio::test]
    async fn d10_approved_call_after_a_failed_setup() -> anyhow::Result<()> {
        let model = ScriptedProvider::new()
            .then_call("refund", json!({"order_id": "A-1"}))
            .then_text("What now?");
        let broken = Arc::new(AtomicBool::new(false));
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent_resolver(Flaky {
                broken: broken.clone(),
            })
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;
        let t = ThreadId::generate();
        let alice = Author::user("alice");
        let result = runtime
            .run(
                RunRequest::new(&t, "ops")
                    .message(Message::user("refund A-1").author(alice.clone())),
            )
            .await?
            .wait()
            .await?;
        let Outcome::Interrupted(asks) = &result.outcome else {
            panic!("{:?}", result.outcome)
        };
        broken.store(true, Ordering::SeqCst);
        let carried = runtime
            .answer(&t, [Answer::approve(&asks[0].id)], &alice)
            .await?
            .wait()
            .await?;
        println!(
            "the run that carries the approval on: {:?}",
            carried.outcome
        );
        broken.store(false, Ordering::SeqCst);
        let next = runtime
            .run(
                RunRequest::new(&t, "ops")
                    .message(Message::user("are you there?").author(alice.clone())),
            )
            .await?
            .wait()
            .await?;
        let told = model
            .requests()
            .last()
            .map(|r| {
                r.messages()
                    .iter()
                    .map(|m| m.text().to_owned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        println!(
            "next run: {:?}; refunds run: {}; the model's last request: {told:?}",
            next.outcome,
            REFUNDS.load(Ordering::SeqCst)
        );
        // Ruled (round 1): when the run that carries an approved call fails before the call starts,
        // the call is closed as not run, the model and the screen are told why, and no later run
        // executes it.
        assert_eq!(
            REFUNDS.load(Ordering::SeqCst),
            0,
            "a later, unrelated run executed the approved call"
        );
        assert!(
            told.iter()
                .any(|m| m.starts_with("Not run: this call was approved, but")
                    && m.contains("AGENT_SETUP_FAILED")),
            "the model was not told why the approved call did not run: {told:?}"
        );
        runtime.shutdown().await;
        Ok(())
    }
}

/// Returns 300 KiB of text.
#[tool]
async fn big_text() -> ToolResult<String> {
    Ok("x".repeat(300 * 1024))
}

/// D28. api.md "한도": a tool's result is cut at the agent's `tool_result_limit`, 128 KiB by
/// default (rustdoc of `ContextPolicy::new`: "a tool result limit of 128 KiB").
#[tokio::test]
async fn d28_default_tool_result_limit_is_128_kib() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("big_text", serde_json::json!({}))
        .then_text("ok");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("ops")
                .model("scripted")
                .tool(big_text)
                .build()?,
        )
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let t = ThreadId::generate();
    runtime
        .run(RunRequest::new(&t, "ops").message(Message::user("go").author("user:a")))
        .await?
        .wait()
        .await?;
    let read = model.requests()[1]
        .messages()
        .last()
        .map(|m| m.text().len())
        .unwrap_or(0);
    println!("the model read {read} bytes of a 307200-byte result");
    assert!(read <= 128 * 1024 + 200, "the model read {read} bytes");
    runtime.shutdown().await;
    Ok(())
}

/// Round 2: `ToolError::unknown` (a tool that cannot tell whether its work happened) follows the
/// rules of a call whose result is unknown (api.md "실패").
mod r2_unknown {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::json;
    use stonetread::prelude::*;
    use stonetread::testing::ScriptedProvider;
    use stonetread::{Outcome, QuestionKind};

    static PINGS: AtomicUsize = AtomicUsize::new(0);
    static WIRES: AtomicUsize = AtomicUsize::new(0);

    /// Charges a card.
    #[tool]
    async fn charge() -> ToolResult<String> {
        Err(ToolError::unknown(
            "the payment service timed out after accepting the request",
        ))
    }

    /// Pings the warehouse.
    #[tool(idempotent)]
    async fn ping() -> ToolResult<String> {
        if PINGS.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(ToolError::unknown(
                "the connection dropped before the answer",
            ));
        }
        Ok("pong".into())
    }

    /// Wires money; asks first.
    #[tool(approval)]
    async fn wire() -> ToolResult<String> {
        WIRES.fetch_add(1, Ordering::SeqCst);
        Err(ToolError::unknown("the bank did not answer in time"))
    }

    async fn runtime(model: &ScriptedProvider) -> anyhow::Result<Runtime> {
        Ok(Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(
                Agent::builder("ops")
                    .model("scripted")
                    .tools([charge(), ping(), wire()])
                    .build()?,
            )
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?)
    }

    #[tokio::test]
    async fn r2_tool_error_unknown_follows_the_unknown_rules() -> anyhow::Result<()> {
        // A gate-opened, non-idempotent call: the model reads that the result is unknown.
        let model = ScriptedProvider::new()
            .then_call("charge", json!({}))
            .then_text("unknown, noted");
        let rt = runtime(&model).await?;
        let t = ThreadId::generate();
        rt.run(RunRequest::new(&t, "ops").message(Message::user("charge").author("user:a")))
            .await?
            .wait()
            .await?;
        let read = model.requests()[1]
            .messages()
            .last()
            .map(|m| m.text().to_owned())
            .unwrap_or_default();
        println!("charge: the model read {read:?}");
        assert!(read.to_lowercase().contains("unknown"), "{read}");
        rt.shutdown().await;

        // An idempotent call: run once more; the model reads the second result.
        let model = ScriptedProvider::new()
            .then_call("ping", json!({}))
            .then_text("pong, noted");
        let rt = runtime(&model).await?;
        let t = ThreadId::generate();
        rt.run(RunRequest::new(&t, "ops").message(Message::user("ping").author("user:a")))
            .await?
            .wait()
            .await?;
        let read = model.requests()[1]
            .messages()
            .last()
            .map(|m| m.text().to_owned())
            .unwrap_or_default();
        println!(
            "ping: ran {} times, the model read {read:?}",
            PINGS.load(Ordering::SeqCst)
        );
        assert_eq!(PINGS.load(Ordering::SeqCst), 2);
        assert_eq!(read, "pong");
        rt.shutdown().await;

        // An approved call: a retry question to the person who approved.
        let model = ScriptedProvider::new()
            .then_call("wire", json!({}))
            .then_text("asked");
        let rt = runtime(&model).await?;
        let t = ThreadId::generate();
        let a = Author::user("a");
        let result = rt
            .run(RunRequest::new(&t, "ops").message(Message::user("wire").author(a.clone())))
            .await?
            .wait()
            .await?;
        let Outcome::Interrupted(asks) = &result.outcome else {
            panic!("{:?}", result.outcome)
        };
        let carried = rt
            .answer(&t, [Answer::approve(&asks[0].id)], &a)
            .await?
            .wait()
            .await?;
        let open = stonetread::agui::snapshot(&rt, &t).await?.pending_questions;
        println!(
            "wire: ran {} times; outcome {:?}; open: {:?}",
            WIRES.load(Ordering::SeqCst),
            carried.outcome,
            open.iter()
                .map(|q| (q.kind, q.message.clone()))
                .collect::<Vec<_>>()
        );
        assert_eq!(WIRES.load(Ordering::SeqCst), 1);
        assert!(
            open.iter().any(|q| q.kind == QuestionKind::Retry),
            "no retry question: {open:?}"
        );
        rt.shutdown().await;
        Ok(())
    }
}

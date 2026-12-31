//! Runtime data belongs to the application and must never become a model argument.
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, tool_context};
use stonetread::{ErrorCode, Outcome, ResolveError, RunStart, callbacks::agent_resolver_fn};

// Neither Clone nor serializable.
#[derive(Default)]
struct Shop {
    visits: AtomicUsize,
}

struct Currency(&'static str);

/// Look up a price.
#[tool(idempotent)]
async fn price(
    cx: &ToolContext,
    shop: Data<Shop>,
    currency: Data<Currency>,
    item: String,
) -> ToolResult<String> {
    let shared = shop.clone();
    tokio::task::yield_now().await;
    assert!(cx.try_data::<bool>().is_none());
    let visit = shared.visits.fetch_add(1, Ordering::SeqCst) + 1;
    assert_eq!(cx.data::<Shop>().visits.load(Ordering::SeqCst), visit);
    Ok(format!("{item} {} {visit}", currency.0))
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Order {
    number: u8,
}

/// Find an order.
#[tool(factory = find_order_tool)]
async fn find_order(shop: Data<Shop>, Input(order): Input<Order>) -> ToolResult<String> {
    shop.visits.fetch_add(1, Ordering::SeqCst);
    Ok(order.number.to_string())
}

#[tokio::test]
async fn a_preserved_function_accepts_data_without_a_runtime_or_tool_context() -> ToolResult<()> {
    let shop = Data::new(Shop::default());
    let answer = find_order(shop.clone(), Input(Order { number: 7 })).await?;
    assert_eq!(answer, "7");
    assert_eq!(shop.visits.load(Ordering::SeqCst), 1);
    assert_eq!(find_order_tool().name(), "find_order");
    Ok(())
}

#[tokio::test]
async fn injected_values_share_the_runtime_and_never_enter_the_schema() -> ToolResult<()> {
    let tool = price();
    assert_eq!(tool.input_schema()["required"], json!(["item"]));
    assert_eq!(
        tool.input_schema()["properties"],
        json!({"item": {"type": "string"}})
    );
    let cx = tool_context("a")
        .data(Shop::default())
        .data(Currency("EUR"))
        .data(Currency("KRW"))
        .build();
    for expected in ["tea KRW 1", "tea KRW 2"] {
        let result = tool.call(cx.clone(), json!({"item":"tea"})).await?;
        assert_eq!(result.content, expected);
    }
    let missing = tool
        .call(tool_context("a").build(), json!({"item":"tea"}))
        .await;
    assert!(
        missing
            .expect_err("missing data")
            .message()
            .contains("Shop")
    );
    let order = find_order_tool();
    assert_eq!(order.input_schema()["required"], json!(["number"]));
    assert_eq!(
        order.call(cx.clone(), json!({"number": 7})).await?.content,
        "7"
    );
    assert_eq!(cx.data::<Shop>().visits.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn an_injected_only_tool_exposes_no_arguments_to_the_approver() -> ToolResult<()> {
    /// Count visits.
    #[tool(approval)]
    async fn visits(shop: Data<Shop>) -> ToolResult<String> {
        Ok(shop.visits.load(Ordering::SeqCst).to_string())
    }

    let tool = visits();
    let cx = tool_context("a").data(Shop::default()).build();
    assert_eq!(tool.input_schema()["properties"], json!({}));
    assert_eq!(
        tool.check(&json!({}), &cx),
        PermissionDecision::approval("Count visits")
    );
    assert_eq!(tool.call(cx, json!({})).await?.content, "0");
    Ok(())
}

fn assistant() -> stonetread::Result<Agent> {
    Agent::builder("assistant")
        .model("scripted")
        .tool(price)
        .build()
}

async fn resolve(_start: &RunStart) -> Result<Agent, ResolveError> {
    tokio::task::yield_now().await;
    Ok(assistant()?)
}

#[tokio::test]
async fn a_fixed_agent_requires_every_declared_type_at_startup() -> stonetread::Result<()> {
    let error = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new())
        .agent(assistant()?)
        .data(Shop::default())
        .build()
        .await
        .expect_err("missing currency");
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    for part in ["assistant", "price", "Currency"] {
        assert!(error.message().contains(part), "{error}");
    }
    Ok(())
}

#[tokio::test]
async fn a_resolved_agent_fails_before_the_first_model_request() -> stonetread::Result<()> {
    let model = ScriptedProvider::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_resolver(agent_resolver_fn(resolve))
        .data(Currency("KRW"))
        .build()
        .await?;
    let run = rt
        .run(RunRequest::new("order", "assistant").message(Message::user("price")))
        .await?;
    let result = run.wait().await?;
    assert!(matches!(result.outcome, Outcome::Failed(error)
        if error.code() == ErrorCode::AgentSetupFailed && error.message().contains("Shop")));
    model.assert_done();
    assert_eq!(model.requests().len(), 0);
    rt.shutdown().await;
    Ok(())
}

#[cfg(feature = "testing")]
#[tokio::test]
async fn takeover_checks_only_dependencies_of_the_stored_tools() -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::{
        ClockOffset, Store,
        testing::{Pause, Reply},
    };

    for (offered, strict) in [(false, false), (true, false), (false, true), (true, true)] {
        let paused = Pause::new();
        let mut model =
            ScriptedProvider::new().then(Reply::text("partial").pause_after(1, paused.clone()));
        if !offered {
            model = model.then_text("resumed");
        }
        let clock = ClockOffset::new();
        let store = MemoryStore::with_clock(clock.clone());
        let build = || {
            Runtime::builder()
                .store(store.clone())
                .model_provider(model.clone())
                .clock(clock.clone())
                .manual_ticks()
        };
        let agent = if offered {
            assistant()?
        } else {
            Agent::builder("assistant").model("scripted").build()?
        };
        let first = build()
            .agent(agent)
            .data(Shop::default())
            .data(Currency("KRW"))
            .build()
            .await?;
        // The replacement either needs an explicit policy or lacks the Shop.
        let worker = if strict {
            build()
                .data(Shop::default())
                .data(Currency("KRW"))
                .require_declared_permissions()
        } else {
            build()
        };
        let second = worker
            .agent_resolver(agent_resolver_fn(resolve))
            .build()
            .await?;
        second.test_control().tick_sweep().await;
        let run = first
            .run(RunRequest::new("t", "assistant").message(Message::user("price")))
            .await?;
        tokio::time::timeout(Duration::from_secs(10), paused.entered()).await?;
        first.test_control().tick_flush().await;
        first.test_control().kill().await;
        paused.release();
        clock.advance(Duration::from_secs(17));
        second.test_control().tick_sweep().await;
        let result = tokio::time::timeout(Duration::from_secs(10), run.wait()).await??;
        assert_eq!(store.run(&run.run_ref()).await?.expect("run").attempt, 2);
        if offered {
            let detail = if strict { "declare" } else { "Shop" };
            assert!(matches!(result.outcome, Outcome::Failed(error)
                if error.code() == ErrorCode::AgentSetupFailed && error.message().contains(detail)));
            assert_eq!(model.requests().len(), 1);
        } else {
            assert_eq!(result.outcome, Outcome::Succeeded);
            assert_eq!(model.requests()[1].tool_names().len(), 0);
        }
        model.assert_done();
        second.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn strict_permissions_check_static_and_resolved_agents_before_the_model()
-> stonetread::Result<()> {
    let model = ScriptedProvider::new();
    let build = || {
        Runtime::builder()
            .require_declared_permissions()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .data(Shop::default())
            .data(Currency("KRW"))
    };
    let error = build()
        .agent(assistant()?)
        .build()
        .await
        .expect_err("undeclared");
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert!(error.message().contains("price"));
    let candidate = Agent::builder("a")
        .model("scripted")
        .tool(price)
        .skill_only("price")
        .build()?;
    assert_eq!(
        build()
            .agent(candidate)
            .build()
            .await
            .expect_err("skill candidate")
            .code(),
        ErrorCode::InvalidArgument
    );
    let rt = build()
        .agent_resolver(agent_resolver_fn(resolve))
        .build()
        .await?;
    let result = rt
        .run(RunRequest::new("t", "assistant"))
        .await?
        .wait()
        .await?;
    assert!(
        matches!(result.outcome, Outcome::Failed(error) if error.code()==ErrorCode::AgentSetupFailed && error.message().contains("price"))
    );
    rt.shutdown().await;

    let declared = Agent::builder("assistant")
        .model("scripted")
        .tool(price().open())
        .tool(stonetread::tools::ask_user())
        .build()?;
    build().agent(declared).build().await?.shutdown().await;
    assert_eq!(model.requests().len(), 0);
    model.assert_done();
    Ok(())
}

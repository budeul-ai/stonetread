//! Use GEMINI_API_KEY for a live test. Only a local test ledger changes.
use anyhow::{Context, ensure};
use serde_json::json;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use stonetread::Outcome;
use stonetread::prelude::*;
use stonetread::{ModelParams, Store};

struct Ledger {
    slot: String,
    receipt: OnceLock<String>,
}

/// Return the current synthetic room slot ID.
#[tool(open)]
async fn lookup_slot(data: Data<Arc<Ledger>>) -> ToolResult<String> {
    Ok(data.slot.clone())
}

/// Record a slot in the local test ledger and return its receipt.
#[tool(approval)]
async fn reserve_slot(data: Data<Arc<Ledger>>, slot_id: String) -> ToolResult<String> {
    if slot_id != data.slot {
        return Err(ToolError::new("unexpected slot"));
    }
    // Like the Python example, use a fresh 12-digit hexadecimal test receipt.
    let id = RunId::generate();
    let receipt = id
        .as_str()
        .rsplit('-')
        .next()
        .expect("UUID suffix")
        .to_owned();
    data.receipt
        .set(receipt.clone())
        .map_err(|_| ToolError::new("already recorded"))?;
    Ok(json!({"receipt":receipt}).to_string())
}

async fn host(
    store: &MemoryStore,
    ledger: &Arc<Ledger>,
    model: &str,
) -> stonetread::Result<Runtime> {
    let desk = Agent::builder("desk")
        .model(format!("gemini:{model}"))
        .instructions(concat!(
            "Call lookup_slot once, then reserve_slot with the returned slot ID. ",
            "Return a JSON object with the exact receipt from reserve_slot. ",
            "Do not add any prefix or invent a value."
        ))
        .max_steps(5)
        .params(
            ModelParams::new()
                .max_tokens(1024)
                .extra("thinkingConfig", json!({"thinkingLevel": "LOW"}))
                .extra("responseMimeType", "application/json")
                .extra("responseJsonSchema", json!({
                    "type": "object",
                    "properties": {"receipt": {"type": "string", "description": "12 lowercase hex digits"}},
                    "required": ["receipt"],
                    "additionalProperties": false
                })),
        )
        .tool(lookup_slot)
        .tool(reserve_slot)
        .build()?;
    Runtime::builder()
        .store(store.clone())
        .model_provider(gemini()?.max_retries(1))
        .agent(desk)
        .data(ledger.clone())
        .limits(stonetread::ExecutionLimits {
            operation_max_model_calls: Some(5),
            operation_timeout: Some(Duration::from_secs(90)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = std::env::var("STONETREAD_GEMINI_MODEL")
        .unwrap_or_else(|_| "gemini-3.5-flash-lite".to_owned());
    let store = MemoryStore::new();
    let ledger = Arc::new(Ledger {
        slot: RunId::generate().to_string(),
        receipt: OnceLock::new(),
    });
    let owner = Author::user("qa");
    let thread = ThreadId::generate();
    let rt = host(&store, &ledger, &model).await?;
    let run = rt
        .run(
            RunRequest::new(&thread, "desk")
                .message(Message::user("Reserve the current test slot.").author(&owner)),
        )
        .await?;
    let first = run.wait().await?;
    let Outcome::Interrupted(questions) = first.outcome else {
        anyhow::bail!("expected an approval, got {:?}", first.outcome);
    };
    ensure!(questions.len() == 1 && ledger.receipt.get().is_none());
    ensure!(questions[0].tool.as_deref() == Some("reserve_slot"));
    let args: serde_json::Value =
        serde_json::from_str(questions[0].arguments.as_deref().unwrap_or("{}"))?;
    ensure!(args == json!({"slot_id": ledger.slot}));
    let calls = store.model_calls(&run.run_ref()).await?;
    ensure!(
        calls.len() == 2
            && calls.iter().all(|c| !c.usage_estimated
                && c.detail
                    .as_ref()
                    .is_some_and(|d| d["tool_history_v1"]["output"].is_object()))
    );
    println!(
        "{model} before approval: 0 reservations, {} stored tool turns",
        calls.len()
    );
    rt.shutdown().await;

    // The new Runtime has to restore the signed turns from the store.
    let rt = host(&store, &ledger, &model).await?;
    let next = rt
        .answer(&thread, [Answer::approve(&questions[0].id)], &owner)
        .await?;
    let result = next.wait().await?;
    ensure!(result.outcome == Outcome::Succeeded, "{:?}", result.outcome);
    ensure!(next.run_id != run.run_id);
    let text = result.text();
    let receipt = ledger
        .receipt
        .get()
        .context("approved reservation was not recorded")?;
    let answer: serde_json::Value = serde_json::from_str(&text)
        .context("reservation recorded but the model reply was not JSON")?;
    ensure!(
        answer == json!({"receipt": receipt}),
        "already reserved once with receipt {receipt:?}, but the model replied {text:?}"
    );
    println!("after approval: 1 reservation, receipt {receipt}");
    rt.shutdown().await;
    Ok(())
}

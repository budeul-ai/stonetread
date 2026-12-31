//! A ticket desk normally accepts retries for the same visitor and slot.
//! If a receipt identifies two different tickets, query the desk instead.
use anyhow::ensure;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::prelude::*;
use stonetread::store::ToolCallQuery;
use stonetread::testing::ScriptedProvider;
use stonetread::{Outcome, RunStart, ToolEffect, callbacks::BoxFuture};
use stonetread::{
    Store, ToolCallStatus, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput,
    ToolsetTool,
};

struct Desk {
    visitor: Author,
    requests: AtomicUsize,
    lookups: AtomicUsize,
}

impl Toolset for Desk {
    fn name(&self) -> &'static str {
        "desk"
    }

    fn list_tools<'a>(
        &'a self,
        _: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            let offer = |name, effect| {
                ToolsetTool::builder(name)
                    .description("The visitor's 10:00 gallery pass")
                    .effect(effect)
                    .build()
                    .idempotent(true)
            };
            Ok(ToolsetListing::new([
                offer("reserve", ToolEffect::ExternalChange),
                offer("lookup", ToolEffect::ReadOnly),
            ]))
        })
    }

    fn gate(&self, _: &ToolsetTool, args: &Value, cx: &ToolContext) -> PermissionDecision {
        if cx.requested_by() == Some(&self.visitor) && args == &json!({}) {
            PermissionDecision::Open
        } else {
            PermissionDecision::deny("Only the visitor can access this pass.")
        }
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            if cx.requested_by() != Some(&self.visitor) || call.arguments != json!({}) {
                return Err(ToolsetCallError::NotSent("Visitor mismatch".into()));
            }
            match call.tool.as_str() {
                "reserve" => {
                    self.requests.fetch_add(1, Ordering::SeqCst);
                    // The local fixture mimics a malformed receipt after reservation.
                    // Only this attempt becomes ineligible for another dispatch.
                    cx.forbid_unknown_retry();
                    Err(ToolsetCallError::Unknown(
                        "Conflicting ticket numbers".into(),
                    ))
                }
                "lookup" if self.lookups.fetch_add(1, Ordering::SeqCst) == 0 => {
                    // A temporary interruption retains the normal retry policy.
                    Err(ToolsetCallError::Unknown("Reader offline".into()))
                }
                "lookup" if self.requests.load(Ordering::SeqCst) > 0 => {
                    Ok(ToolsetOutput::new("Ticket 42 is reserved."))
                }
                _ => Err(ToolsetCallError::NotSent("No matching ticket".into())),
            }
        })
    }
}

async fn example() -> anyhow::Result<()> {
    let visitor = Author::user("visitor");
    let desk = Arc::new(Desk {
        visitor: visitor.clone(),
        requests: 0.into(),
        lookups: 0.into(),
    });
    let agent = Agent::builder("guide")
        .model("scripted")
        .toolset(desk.clone())
        .build()?;
    let script = ScriptedProvider::new()
        .then_call("desk__reserve", json!({}))
        .then_call("desk__lookup", json!({}))
        .then_text("Your ticket number is 42.");
    let store = MemoryStore::new();
    let runtime = Runtime::builder()
        .store(store.clone())
        .agent(agent)
        .model_provider(script.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let request = RunRequest::new(&thread, "guide")
        .requested_by(&visitor)
        .message(Message::user("Reserve a gallery pass and verify its number.").author(&visitor));
    let result = runtime.run(request).await?.wait().await?;
    ensure!(result.outcome == Outcome::Succeeded);
    let calls = store.tool_calls(&ToolCallQuery::new(&thread)).await?;
    ensure!(calls.len() == 2);
    ensure!(calls.iter().any(|c| c.name == "desk__reserve"
        && c.status == ToolCallStatus::Unknown
        && c.retries == 0
        && c.result_seq.is_some()));
    ensure!(calls.iter().any(|c| c.name == "desk__lookup"
        && c.status == ToolCallStatus::Succeeded
        && c.retries == 1));
    ensure!(desk.requests.load(Ordering::SeqCst) == 1 && desk.lookups.load(Ordering::SeqCst) == 2);
    script.assert_done();
    runtime.shutdown().await;
    println!(
        "Reservation outcome unknown. Ticket 42 confirmed by lookup. One reservation request, two reads."
    );
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    example().await
}

#[tokio::test]
async fn only_the_lookup_retries() -> anyhow::Result<()> {
    example().await
}

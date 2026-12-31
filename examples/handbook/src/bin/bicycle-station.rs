//! A bike station dispenses one key, then loses the receipt. A second
//! model-generated call for the same bike should trigger a manual check.
use anyhow::ensure;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::{AllowedBy, prelude::*, testing::ScriptedProvider};
use stonetread::{Outcome, QuestionKind, ToolEffect, ToolTarget};

async fn example() -> anyhow::Result<()> {
    let rider = Author::user("rider");
    let station = ToolTarget::new("bikes", "south")?;
    let releases = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let (sent, held) = (releases.clone(), checks.clone());
    let displays = Arc::new(AtomicUsize::new(0));
    let viewed = displays.clone();
    let indicator = Tool::builder("tray_light")
        .description("Read the station's public key tray indicator")
        .input_schema(json!({"type":"object"}))
        .effect(ToolEffect::ReadOnly)
        .function(move |cx, args| {
            let viewed = viewed.clone();
            async move {
                // Only the start of this read matters for the display counter.
                let start = cx.inspect_admission("tray_light", &args).await?;
                if start.retries == 0 {
                    viewed.fetch_add(1, Ordering::SeqCst);
                }
                Ok::<_, ToolError>("The light is amber.")
            }
        })
        .open();
    let release = Tool::builder("release_key")
        .description("Dispense the key to a reserved bike")
        .input_schema(json!({
            "type":"object", "properties":{"bike":{"type":"integer"}}, "required":["bike"]
        }))
        .effect(ToolEffect::ExternalChange)
        .function(move |cx, args| {
            let (sent, held) = (sent.clone(), held.clone());
            async move {
                // The station still checks the rider, the bike and the approval.
                if cx.requested_by() != Some(&Author::user("rider"))
                    || cx.approved_by() != cx.requested_by()
                    || args != json!({"bike":7})
                {
                    return Err(ToolError::new("The reservation does not match."));
                }
                let attempt = cx.inspect_attempt("release_key", &args).await?;
                if attempt.admission.allowed_by != AllowedBy::Approval {
                    return Err(ToolError::new("A one-time approval is required."));
                }
                if attempt.admission.retries != 0 || attempt.prior_unknown {
                    held.fetch_add(1, Ordering::SeqCst);
                    return Err(ToolError::new("Check the key tray before trying again."));
                }
                sent.fetch_add(1, Ordering::SeqCst);
                cx.forbid_unknown_retry();
                Err::<String, _>(ToolError::unknown("The key tray did not reply."))
            }
        })
        .with_target(station)
        .approval();
    let model = ScriptedProvider::new()
        .then_call("release_key", json!({"bike":7}))
        .then_call("release_key", json!({"bike":7}))
        .then_call("tray_light", json!({}))
        .then_text("Please check the key tray.");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .tool(release)
                .tool(indicator)
                .build()?,
        )
        .model_provider(model.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let mut result = rt
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(&rider)
                .message(Message::user("Collect the key to bike 7.").author(&rider)),
        )
        .await?
        .wait()
        .await?;
    // The fixture approves both distinct calls. The second approval alone
    // says nothing about whether the previous request released a key.
    for _ in 0..2 {
        let Outcome::Interrupted(asks) = result.outcome else {
            anyhow::bail!("expected an approval")
        };
        ensure!(asks.len() == 1 && asks[0].kind == QuestionKind::Approval);
        result = rt
            .answer(&thread, [Answer::approve(&asks[0].id)], &rider)
            .await?
            .wait()
            .await?;
    }
    ensure!(result.outcome == Outcome::Succeeded);
    ensure!(releases.load(Ordering::SeqCst) == 1);
    ensure!(checks.load(Ordering::SeqCst) == 1);
    ensure!(displays.load(Ordering::SeqCst) == 1);
    println!("Two approved calls, one key request. {}", result.text());
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    example().await
}

#[tokio::test]
async fn another_approval_does_not_dispense_a_second_key() -> anyhow::Result<()> {
    example().await
}

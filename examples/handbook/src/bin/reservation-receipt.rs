//! A visitor asks for a meeting room. A calendar owner approves once.
//! The calendar stores the booking but its reply never reaches the client.
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{
    CallOrigin, QuestionKind, RunStart, TaskStatus, ToolCallId, ToolEffect, ToolTarget,
    callbacks::BoxFuture, store::MysqlStore,
};
use stonetread::{
    RetryAccess, Store, ToolCallStatus, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing,
    ToolsetOutput, ToolsetTool, store::RetryTarget, store::ToolObservation,
};

const CALENDAR: &str = "gallery-calendar";
const TOOL: &str = "calendar__reserve";
const ROOM: &str = "Maple";

struct Calendar {
    visitor: Author,
    owner: Author,
    venue: ToolTarget,
    // A stand-in for the independent service's one available time slot.
    receipt: OnceLock<(CallOrigin, ToolCallId)>,
}

impl Toolset for Calendar {
    fn name(&self) -> &'static str {
        "calendar"
    }
    fn account(&self) -> Option<&'static str> {
        Some(CALENDAR)
    }
    fn account_owner(&self) -> Option<&Author> {
        Some(&self.owner)
    }
    fn target(&self) -> Option<&ToolTarget> {
        Some(&self.venue)
    }
    fn allows_unknown_retry(&self) -> bool {
        false
    }
    fn list_tools<'a>(
        &'a self,
        _: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            Ok(ToolsetListing::new([ToolsetTool::builder("reserve")
                .description("Reserve this week's meeting room")
                .input_schema(json!({"type":"object","required":["room"],
                    "properties":{"room":{"type":"string"}},"additionalProperties":false}))
                .effect(ToolEffect::ExternalChange)
                .observe_only_on_unknown()
                .build()]))
        })
    }
    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            if call.tool != "reserve"
                || call.arguments != json!({"room":ROOM})
                || cx.requested_by() != Some(&self.visitor)
                || cx.approved_by() != Some(&self.owner)
                || cx.target() != Some(&self.venue)
                || cx.is_cancelled()
                || self
                    .receipt
                    .set((cx.origin().clone(), cx.tool_call_id().clone()))
                    .is_err()
            {
                return Err(ToolsetCallError::NotSent("Booking refused".into()));
            }
            Err(ToolsetCallError::Unknown("Reply lost".into()))
        })
    }
}

impl Calendar {
    fn access(&self) -> RetryAccess<'_> {
        // In production, reauthenticate and resolve the current binding here.
        RetryAccess::delegated(&self.visitor, &self.owner, CALENDAR).target(&self.venue)
    }

    fn check(&self, target: &RetryTarget) -> Result<ToolObservation> {
        let (origin, call) = self.receipt.get().context("No booking found")?;
        let request = &target.approval;
        ensure!(request.origin == *origin && request.tool_call_id.as_ref() == Some(call));
        ensure!(request.requested_by.as_ref() == Some(&self.visitor));
        ensure!(target.approved_by == self.owner && request.account.as_deref() == self.account());
        ensure!(request.tool.as_deref() == Some(TOOL));
        let room = serde_json::from_str::<serde_json::Value>(
            request.arguments.as_deref().context("Missing booking")?,
        )?;
        ensure!(room == json!({"room":ROOM}));
        Ok(ToolObservation::new("booking-1", "Room reserved")?)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let store: Arc<dyn Store> = if let Ok(url) = std::env::var("STONETREAD_HANDBOOK_MYSQL_URL") {
        let db = MysqlStore::connect(&url).await?;
        db.migrate().await?;
        Arc::new(db)
    } else {
        Arc::new(MemoryStore::new())
    };
    let calendar = Arc::new(Calendar {
        visitor: Author::user("visitor"),
        owner: Author::user("curator"),
        venue: ToolTarget::new("gallery", "north")?,
        receipt: OnceLock::new(),
    });
    let thread = ThreadId::generate();
    let model = ScriptedProvider::new()
        .then_call(TOOL, json!({"room":ROOM}))
        .then_text("Consult the booking desk for confirmation.");
    let rt = Runtime::builder()
        .model_provider(model)
        .store(store)
        .delegated_approvals(true)
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .collaboration(Collaboration::new())
                .toolset(calendar.clone())
                .build()?,
        )
        .build()
        .await?;
    let task = rt
        .start_task(TaskRequest::new(
            &thread,
            "desk",
            &calendar.visitor,
            "visit",
            "Reserve Maple",
        ))
        .await?;
    let q = task
        .wait_for_questions(&calendar.owner)
        .await?
        .context("Expected approval")?
        .remove(0);
    ensure!(q.kind == QuestionKind::Approval);
    rt.answer(&thread, [Answer::approve(q.id)], &calendar.owner)
        .await?;

    let retry = task
        .wait_for_questions(&calendar.owner)
        .await?
        .context("Expected receipt check")?
        .remove(0);
    ensure!(retry.is_observation_only());
    ensure!(
        task.retry_target(&calendar.visitor, &retry)
            .await?
            .is_none()
    );
    let target = task
        .retry_target(calendar.access(), &retry)
        .await?
        .context("Access changed")?;
    let receipt = calendar.check(&target)?;
    ensure!(
        task.reconcile_retry(calendar.access(), &target, &receipt)
            .await?
    );
    ensure!(task.wait().await?.status == TaskStatus::Completed);
    let calls = task.tool_outcomes(&calendar.visitor).await?;
    ensure!(calls.len() == 1 && calls[0].status == ToolCallStatus::Unknown);
    let verified = task
        .tool_observation(calendar.access(), &calls[0])
        .await?
        .context("Check missing")?;
    ensure!(verified.observation == receipt);
    println!("Calendar confirmed one reservation. The original reply is still unknown.");
    rt.shutdown().await;
    Ok(())
}

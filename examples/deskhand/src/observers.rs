//! What the help desk does with finished runs, and who may answer what.

use stonetread::prelude::*;
use stonetread::{
    FinishedRun, ObserverError, Outcome, PendingQuestion, QuestionKind, RunObserver, ToolCall,
    callbacks::BoxFuture,
};

use crate::shop::{FeedItem, Shop};

/// Writes a finished run to the requester's feed, once per run.
#[derive(Clone)]
pub struct Feed {
    pub shop: Shop,
}

impl Feed {
    async fn write(&self, run: &FinishedRun) -> Result<(), ObserverError> {
        let Some(thread) = run.scope.conversation_id() else {
            return Ok(());
        };
        if !matches!(run.outcome, Outcome::Succeeded) {
            return Ok(());
        }
        let (Some(to), Some(summary)) = (&run.requested_by, &run.run_summary) else {
            return Ok(());
        };
        self.shop
            .insert_feed_once(FeedItem {
                thread_id: thread.to_string(),
                run_id: run.run_id.to_string(),
                to: to.id().to_owned(),
                agent: run.agent.to_string(),
                request: summary.request.clone(),
                response: summary.response.clone(),
            })
            .await?;
        Ok(())
    }
}

impl RunObserver for Feed {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(self.write(run))
    }
}

/// An audit sink that is down: it fails every time unless the switch `audit_ok` is on.
#[derive(Clone)]
pub struct Audit {
    pub shop: Shop,
}

impl RunObserver for Audit {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            if self.shop.flag_on("audit_ok").await {
                tracing::info!(run = %run.run_id, "audit: recorded");
                return Ok(());
            }
            Err(ObserverError::new(format!(
                "the audit service refused run {} (HTTP 503)",
                run.run_id
            )))
        })
    }
}

/// When support's finished answer calls `@ops`, start ops' run for the same person.
#[derive(Clone)]
pub struct Handoff {
    pub shop: Shop,
}

impl Handoff {
    async fn pass(&self, runtime: &Runtime, run: &FinishedRun) -> Result<(), ObserverError> {
        let Some(thread) = run.scope.conversation_id() else {
            return Ok(());
        };
        if !matches!(run.outcome, Outcome::Succeeded) || run.agent.as_str() != "support" {
            return Ok(());
        }
        if self.shop.flag_on("handoff_off").await || !run.text().contains("@ops") {
            return Ok(());
        }
        // A user who explicitly requested both agents already owns an ops step.
        // This applies even when support just resumed from a client tool call.
        if let Some(plan) = runtime
            .run_handle(&RunRef::new(thread, run.run_id.clone()))
            .await
            .map_err(ObserverError::from_error)?
            .dispatch()
            .await
            .map_err(ObserverError::from_error)?
            && plan
                .snapshot()
                .await
                .map_err(ObserverError::from_error)?
                .steps
                .iter()
                .any(|step| step.agent.as_str() == "ops")
        {
            return Ok(());
        }
        let mut request = RunRequest::new(thread, "ops").run_id(format!("{}-ops", run.run_id));
        if let Some(who) = &run.requested_by {
            request = request.requested_by(who.clone());
        }
        runtime
            .run(request)
            .await
            .map_err(ObserverError::from_error)?;
        Ok(())
    }
}

impl RunObserver for Handoff {
    fn run_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(self.pass(runtime, run))
    }
}

/// Who may answer a question. A refund approval only the order's owner (the customer) may give;
/// a carrier write, the account's owner; a client tool's result, the person who asked for the
/// run; any other approval, the requester (the default rule); questions that run nothing,
/// anyone the app let in.
pub async fn may_answer(
    shop: Shop,
    question: PendingQuestion,
    _answer: Answer,
    by: Author,
) -> bool {
    if question.tool.as_deref() == Some("refund_order") {
        // Never consult a different shop to authorize a pending refund.
        if question.target.as_ref() != Some(shop.target()) {
            return false;
        }
        let order_id = question
            .arguments
            .as_deref()
            .and_then(|a| serde_json::from_str::<serde_json::Value>(a).ok())
            .and_then(|v| {
                v.get("order_id")
                    .and_then(|o| o.as_str())
                    .map(str::to_owned)
            });
        let Some(order_id) = order_id else {
            return false;
        };
        return match shop.order(&order_id).await {
            Ok(Some(order)) => order.owner == by.id(),
            _ => false,
        };
    }
    if matches!(question.kind, QuestionKind::ClientTool) {
        return question.requested_by.as_ref() == Some(&by);
    }
    if question.gates_call {
        return match &question.account_owner {
            Some(owner) => owner == &by,
            None => question.requested_by.as_ref() == Some(&by),
        };
    }
    true
}

/// The application's gate: only work someone in the thread asked for may use tools.
pub async fn app_gate(shop: Shop, _call: ToolCall, cx: ToolContext) -> PermissionDecision {
    // S15: a gate whose backend hangs (the switch `gate_hang`).
    if shop.flag_on("gate_hang").await {
        std::future::pending::<()>().await;
    }
    match (cx.conversation_id(), cx.requested_by()) {
        (Some(thread), Some(who)) if shop.is_member(thread.as_str(), who.id()).await => {
            PermissionDecision::Open
        }
        (Some(_), Some(_)) => {
            PermissionDecision::deny("the person who asked for this is not in the thread")
        }
        (Some(_), None) => PermissionDecision::deny("nobody asked for this run"),
        (None, _) => PermissionDecision::deny("Deskhand tools require a conversation"),
    }
}

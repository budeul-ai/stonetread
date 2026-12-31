//! A map archive checks the reader's grant before requesting a scan and
//! before showing it. The scanner and the model are both local test doubles.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{
    Ask, RememberOffer, ToolCallStatus, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing,
    ToolsetOutput, ToolsetTool,
};
use stonetread::{GrantQuery, Remember, RunStart, TaskStatus, callbacks::BoxFuture};
use tokio::sync::Notify;

#[derive(Clone, Copy, PartialEq)]
enum Revoke {
    Never,
    BeforeScan,
    BeforeDisplay,
}

struct Archive {
    reader: Author,
    offer: RememberOffer,
    attempts: AtomicUsize,
    scans: AtomicUsize,
    revoke: Revoke,
    waiting: Notify,
    resume: Notify,
}

impl Archive {
    // Reproduce a slow preparation or a slow scanner without fixed sleeps.
    async fn pause(&self, point: Revoke, follow_up: bool) {
        if follow_up && self.revoke == point {
            self.waiting.notify_one();
            self.resume.notified().await;
        }
    }
}

impl Toolset for Archive {
    fn name(&self) -> &'static str {
        "archive"
    }

    fn account(&self) -> Option<&'static str> {
        Some("map-room")
    }

    fn account_owner(&self) -> Option<&Author> {
        Some(&self.reader)
    }

    fn allows_unknown_retry(&self) -> bool {
        false
    }

    fn list_tools<'a>(
        &'a self,
        _: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        let preview = ToolsetTool::builder("preview")
            .description("View the selected 1932 map.")
            .build();
        Box::pin(async move { Ok(ToolsetListing::new([preview])) })
    }

    fn gate(&self, _: &ToolsetTool, args: &Value, cx: &ToolContext) -> PermissionDecision {
        if cx.requested_by() != Some(&self.reader) || args != &json!({}) {
            return PermissionDecision::deny("Map access denied");
        }
        PermissionDecision::Approval(Ask::new("View the 1932 map?").remember(self.offer.clone()))
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            let refused = || ToolsetCallError::NotSent("Map access withdrawn".into());
            if cx.requested_by() != Some(&self.reader)
                || cx.approved_by() != Some(&self.reader)
                || call.tool != "preview"
                || call.arguments != json!({})
            {
                return Err(refused());
            }
            let second = self.attempts.fetch_add(1, Ordering::SeqCst) == 1;
            self.pause(Revoke::BeforeScan, second).await;
            cx.recheck_grant().await.map_err(|_| refused())?;

            // The scanner charges once per request. Never send again if
            // authorization changes after this point.
            let scan = self.scans.fetch_add(1, Ordering::SeqCst) + 1;
            self.pause(Revoke::BeforeDisplay, second).await;
            cx.recheck_grant()
                .await
                .map_err(|_| ToolsetCallError::Unknown("Scan result withheld".into()))?;
            Ok(ToolsetOutput::new(format!("Private map preview {scan}")))
        })
    }
}

async fn read(revoke: Revoke) -> anyhow::Result<()> {
    let thread = ThreadId::generate();
    let reader = Author::user("reader");
    let archive = Arc::new(Archive {
        reader: reader.clone(),
        offer: RememberOffer::for_resource(
            "preview",
            "maps/harbor/edition-1932",
            Duration::from_secs(120),
        )?,
        attempts: AtomicUsize::new(0),
        scans: AtomicUsize::new(0),
        revoke,
        waiting: Notify::new(),
        resume: Notify::new(),
    });
    let model = ScriptedProvider::new()
        .then_call("archive__preview", json!({}))
        .then_text("First visit complete")
        .then_call("archive__preview", json!({}))
        .then_text("Second visit complete");
    let guide = Agent::builder("guide")
        .model("scripted")
        .collaboration(Collaboration::new())
        .toolset(archive.clone())
        .build()?;
    let runtime = Runtime::builder()
        .agent(guide)
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .delegated_approvals(true)
        .build()
        .await?;
    let options = TaskOptions::new().reuse_resource_grants(true);
    let first = runtime
        .start_task(
            TaskRequest::new(&thread, "guide", &reader, "visit-1", "Show the map")
                .options(options.clone()),
        )
        .await?;
    let questions = first
        .wait_for_questions(&reader)
        .await?
        .context("missing approval")?;
    let [ask] = questions.as_slice() else {
        anyhow::bail!("expected one approval");
    };
    ensure!(
        ask.remember
            .as_ref()
            .is_some_and(RememberOffer::is_resource)
    );
    let answer = Answer::approve(&ask.id).remember(Remember::Thread);
    runtime.answer(&thread, [answer], &reader).await?;
    ensure!(first.wait().await?.status == TaskStatus::Completed);
    let granted = runtime.grants(GrantQuery::new().thread(&thread)).await?;
    let [grant] = granted.as_slice() else {
        anyhow::bail!("expected one saved grant");
    };

    let second = runtime
        .start_task(
            TaskRequest::new(&thread, "guide", &reader, "visit-2", "Show the same map")
                .options(options),
        )
        .await?;
    if revoke != Revoke::Never {
        archive.waiting.notified().await;
        runtime.revoke_grant(grant.id, &reader).await?;
        archive.resume.notify_one();
    }
    ensure!(second.wait().await?.status == TaskStatus::Completed);
    let outcomes = second.tool_outcomes(&reader).await?;
    let [outcome] = outcomes.as_slice() else {
        anyhow::bail!("expected one follow-up attempt");
    };
    let (status, scans) = match revoke {
        Revoke::Never => (ToolCallStatus::Succeeded, 2),
        Revoke::BeforeScan => (ToolCallStatus::Failed, 1),
        Revoke::BeforeDisplay => (ToolCallStatus::Unknown, 2),
    };
    ensure!(outcome.status == status);
    ensure!(archive.scans.load(Ordering::SeqCst) == scans);
    ensure!(archive.attempts.load(Ordering::SeqCst) == 2);
    ensure!(runtime.questions_for(&thread, &reader).await?.is_empty());
    let disclosed = model
        .requests()
        .iter()
        .flat_map(|r| r.messages())
        .any(|message| message.text().contains("Private map preview 2"));
    ensure!(disclosed == (revoke == Revoke::Never));
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

async fn example() -> anyhow::Result<()> {
    for change in [Revoke::Never, Revoke::BeforeScan, Revoke::BeforeDisplay] {
        tokio::time::timeout(Duration::from_secs(10), read(change)).await??;
    }
    println!(
        "Map preview granted. Early revocation stopped the scan. Late revocation withheld one result. No replay."
    );
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    example().await
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn map_grant_is_checked_before_scan_and_before_display() {
        super::example().await.unwrap();
    }
}

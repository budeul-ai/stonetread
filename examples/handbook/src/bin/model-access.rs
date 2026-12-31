//! A library checks access before every model request, even after a tool runs.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::ensure;
use stonetread::ModelProvider;
use stonetread::model::{ModelError, ModelRequest, ModelStream, ModelToolContext};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ErrorCode, Outcome, callbacks::BoxFuture};

struct LoanDesk {
    reader: Author,
    room: ThreadId,
    active: AtomicBool,
    provider: ScriptedProvider,
}

/// Read a sample loan. The reader revokes access before the result is returned.
#[tool]
async fn lookup(desk: Data<Arc<LoanDesk>>) -> ToolResult<String> {
    desk.active.store(false, Ordering::Release);
    Ok("The loan is due Friday.".into())
}

struct Checked(Arc<LoanDesk>);

impl ModelProvider for Checked {
    fn name(&self) -> &str {
        "library"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.stream_with_tools(request, ModelToolContext::new())
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            let desk = &self.0;
            let allowed = context.run_start().is_some_and(|start| {
                start.conversation_id() == Some(&desk.room)
                    && start.requested_by() == Some(&desk.reader)
                    && start.agent().as_str() == "librarian"
                    && desk.active.load(Ordering::Acquire)
            });
            if !allowed {
                return Err(ModelError::Other("access unavailable".into()));
            }
            desk.provider.stream_with_tools(request, context).await
        })
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let desk = Arc::new(LoanDesk {
        reader: Author::user("reader"),
        room: ThreadId::generate(),
        active: AtomicBool::new(true),
        provider: ScriptedProvider::new().then_call("lookup", serde_json::json!({})),
    });
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .data(desk.clone())
        .model_provider(Checked(desk.clone()))
        .agent(
            Agent::builder("librarian")
                .model("library:desk")
                .tool(lookup)
                .build()?,
        )
        .build()
        .await?;
    let result = runtime
        .run(
            RunRequest::new(&desk.room, "librarian")
                .requested_by(&desk.reader)
                .message(Message::user("When is my loan due?")),
        )
        .await?
        .wait()
        .await?;
    ensure!(!desk.active.load(Ordering::Acquire));
    ensure!(
        matches!(result.outcome, Outcome::Failed(error) if error.code() == ErrorCode::ModelFailed)
    );
    ensure!(desk.provider.requests().len() == 1);
    desk.provider.assert_done();
    runtime.shutdown().await;
    println!("Access revoked. The tool result was never sent to the model.");
    Ok(())
}

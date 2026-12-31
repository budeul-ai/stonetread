//! A registrar requests a reproduction from a curator's catalogue.
//! All accounts and artifacts are synthetic. No model or network is needed.
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use stonetread::{
    Agent, Answer, Author, MemoryStore, PermissionDecision, RunStart, Runtime, ToolCallStatus,
    ToolContext, ToolEffect, ToolInvocation, Toolset, ToolsetCall, ToolsetCallError,
    ToolsetListing, ToolsetOutput, ToolsetTool,
};

const CATALOGUE: &str = "museum-1";
const ARTIFACT: &str = "folio-18";

#[derive(Clone)]
struct Collection {
    curator: Author,
    // The real adapter would perform the version check and copy in one transaction.
    record: Arc<Mutex<(u64, Vec<String>)>>,
}

impl Toolset for Collection {
    fn name(&self) -> &'static str {
        "archive"
    }
    fn account(&self) -> Option<&str> {
        Some(CATALOGUE)
    }
    fn account_owner(&self) -> Option<&Author> {
        Some(&self.curator)
    }
    fn list_tools<'a>(
        &'a self,
        _: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            Ok(ToolsetListing::new([ToolsetTool::builder("copy")
                .description("Make a copy of a specific edition")
                .input_schema(json!({"type":"object","properties":{
                    "artifact":{"const":ARTIFACT}, "edition":{"type":"integer","minimum":1}
                },"required":["artifact","edition"],"additionalProperties":false}))
                .effect(ToolEffect::ExternalChange)
                .build()]))
        })
    }
    fn gate(&self, tool: &ToolsetTool, args: &Value, cx: &ToolContext) -> PermissionDecision {
        if tool.name() != "copy"
            || cx.requested_by() != Some(&Author::user("registrar"))
            || args["artifact"] != ARTIFACT
            || args["edition"] != self.record.lock().unwrap().0
        {
            return PermissionDecision::deny("Check the registrar and edition");
        }
        PermissionDecision::approval("Allow one reproduction of the displayed edition?")
    }
    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            let mut row = self.record.lock().unwrap();
            if cx.is_cancelled()
                || cx.approved_by() != Some(&self.curator)
                || cx.requested_by() != Some(&Author::user("registrar"))
                || call.tool != "copy"
                || call.arguments["artifact"] != ARTIFACT
                || call.arguments["edition"] != row.0
            {
                return Err(ToolsetCallError::NotSent("Cannot copy this edition".into()));
            }
            row.1.push(cx.tool_call_id().to_string());
            Ok(ToolsetOutput::new("Reproduction filed"))
        })
    }
}

fn request(key: &str, by: &Author, curator: &Author) -> stonetread::Result<ToolInvocation> {
    Ok(ToolInvocation::new(
        key,
        "catalogue",
        by.clone(),
        "archive__copy",
        json!({"artifact":ARTIFACT,"edition":1}),
    )?
    .for_account(CATALOGUE, curator.clone())
    .binding("policy-1"))
}

async fn open(store: MemoryStore, catalogue: Collection) -> stonetread::Result<Runtime> {
    let agent = Agent::builder("catalogue")
        .tool_only()
        .definition_revision("policy-1")
        .toolset(catalogue)
        .build()?;
    Runtime::builder().store(store).agent(agent).build().await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> stonetread::Result<()> {
    let by = Author::user("registrar");
    let curator = Author::user("curator");
    let collection = Collection {
        curator: curator.clone(),
        record: Arc::new(Mutex::new((1, vec![]))),
    };
    let store = MemoryStore::new();
    let first = open(store.clone(), collection.clone()).await?;
    let order = request("copy-1", &by, &curator)?;
    let handle = first.invoke_tool(order.clone()).await?;
    let status = handle.wait().await?;
    assert!(status.messages.is_empty() && status.pending_questions.is_empty());
    assert!(
        first
            .run_handle(&handle.run_ref())
            .await?
            .messages()
            .await
            .is_err()
    );
    assert!(first.tool_invocation(order.root_id(), &by).await.is_err());
    first.shutdown().await;

    let runtime = open(store, collection.clone()).await?;
    let pending = runtime.tool_invocation(order.root_id(), &curator).await?;
    let question = pending.question.expect("curator approval");
    assert!(
        runtime
            .run_handle(&pending.run)
            .await?
            .answer([Answer::approve(&question.id)], &by)
            .await
            .is_err()
    );
    runtime
        .run_handle(&pending.run)
        .await?
        .answer([Answer::approve(question.id)], &curator)
        .await?
        .wait()
        .await?;
    let issued = runtime.tool_invocation(order.root_id(), &curator).await?;
    assert_eq!(issued.result.as_deref(), Some("Reproduction filed"));
    runtime.invoke_tool(order).await?.wait().await?;

    let old = request("copy-2", &by, &curator)?;
    runtime.invoke_tool(old.clone()).await?.wait().await?;
    let pending = runtime.tool_invocation(old.root_id(), &curator).await?;
    collection.record.lock().unwrap().0 = 2;
    runtime
        .run_handle(&pending.run)
        .await?
        .answer(
            [Answer::approve(
                pending.question.expect("pending edition").id,
            )],
            &curator,
        )
        .await?
        .wait()
        .await?;
    let blocked = runtime.tool_invocation(old.root_id(), &curator).await?;
    assert_eq!(
        blocked.call.expect("recorded call").status,
        ToolCallStatus::Denied
    );
    assert_eq!(collection.record.lock().unwrap().1.len(), 1);
    println!("One approved copy. A duplicate and a stale edition created no copies.");
    runtime.shutdown().await;
    Ok(())
}

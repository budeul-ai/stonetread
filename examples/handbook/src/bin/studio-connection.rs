//! Request a single rehearsal-room booking. The studio card owner approves,
//! while the account, fixed studio and selected rehearsal slot stay distinct.
use anyhow::{Context, ensure};
use serde_json::json;
use stonetread::prelude::*;
use stonetread::{ToolConnection, ToolInvocation, ToolTarget};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let musician = Author::user("sam");
    let manager = Author::user("lee");
    let card = ToolConnection::new("studio-pass-8", manager.clone())?;
    let room = ToolTarget::new("studio", "west/room-2")?;
    let studio = room.clone();
    let pass = card.clone();
    let book = Tool::builder("book")
        .description("Record a rehearsal")
        .input_schema(
            json!({"type":"object","properties":{"slot":{"type":"integer"}},"required":["slot"]}),
        )
        .function(move |cx, args| {
            let same = cx.target() == Some(&studio) && cx.connection() == Some(&pass);
            async move {
                if !same {
                    return Err(ToolError::new("studio binding changed"));
                }
                cx.recheck_grant().await?;
                Ok(format!("reserved slot {}", args["slot"]))
            }
        })
        .with_connection(card.clone())
        .with_target(room.clone())
        .approval();

    let agent = Agent::builder("studio").tool_only().tool(book).build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(agent)
        .build()
        .await?;
    let request = ToolInvocation::new(
        "rehearsal-42",
        "studio",
        musician,
        "book",
        json!({"slot":3}),
    )?
    .target(&room)
    .with_connection(&card);
    let handle = rt.invoke_tool(request.clone()).await?;
    handle.wait().await?;
    let q = rt
        .tool_invocation(request.root_id(), &manager)
        .await?
        .question
        .context("an approval was expected")?;
    ensure!(q.connection().as_ref() == Some(&card) && q.target.as_ref() == Some(&room));
    handle
        .answer([Answer::approve(q.id)], &manager)
        .await?
        .wait()
        .await?;
    let done = rt.tool_invocation(request.root_id(), &manager).await?;
    ensure!(done.approved_by.as_ref() == Some(&manager));
    let result = done.result.context("missing booking result")?;
    ensure!(result == "reserved slot 3");
    println!("Booked room 2 for slot 3 with the manager's approval.");
    rt.shutdown().await;
    Ok(())
}

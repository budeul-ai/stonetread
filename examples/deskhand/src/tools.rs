//! The help desk's server tools. Every one of them is an `#[tool]`.

use std::time::Duration;

use stonetread::prelude::*;

use crate::shop::{Effect, Shop};

/// The name of the process a tool ran in, for the effects log.
#[derive(Clone, Debug)]
pub struct WorkerName(pub String);

fn worker(cx: &ToolContext) -> String {
    cx.try_data::<WorkerName>()
        .map_or_else(|| "test".to_owned(), |w| w.0.clone())
}

fn shop(cx: &ToolContext) -> &Shop {
    cx.data::<Shop>()
}

fn db_error(e: sqlx::Error) -> ToolError {
    ToolError::new(format!("the shop database failed: {e}"))
}

fn effect(
    cx: &ToolContext,
    kind: &str,
    order_id: &str,
    detail: impl Into<String>,
) -> ToolResult<Effect> {
    let thread = cx
        .conversation_id()
        .ok_or_else(|| ToolError::new("Deskhand tools require a conversation"))?;
    Ok(Effect {
        thread_id: thread.to_string(),
        kind: kind.into(),
        order_id: order_id.into(),
        tool_call_id: cx.tool_call_id().to_string(),
        worker: worker(cx),
        detail: detail.into(),
    })
}

/// Looks up one order of the shop by its id (for example A-1001): items, total, status and
/// shipping address.
#[tool(idempotent)]
pub async fn lookup_order(cx: &ToolContext, order_id: String) -> ToolResult<String> {
    match shop(cx).order(&order_id).await.map_err(db_error)? {
        Some(o) => Ok(serde_json::to_string(&o).unwrap_or_default()),
        None => Err(ToolError::new(format!("there is no order {order_id}"))),
    }
}

/// Lists the orders of one customer. `customer` is the customer's user id, such as
/// user:alice.
#[tool(idempotent)]
pub async fn list_orders(cx: &ToolContext, customer: String) -> ToolResult<String> {
    let orders = shop(cx).orders_of(&customer).await.map_err(db_error)?;
    Ok(serde_json::to_string(&orders).unwrap_or_default())
}

/// Refunds part or all of an order. `amount_cents` is the amount in cents. Needs the order
/// owner's approval; refunds above 500.00 are not allowed at all.
#[tool(gate = refund_gate)]
pub async fn refund_order(
    cx: &ToolContext,
    order_id: String,
    amount_cents: u32,
    reason: String,
) -> ToolResult<String> {
    let shop = shop(cx);
    let Some(order) = shop.order(&order_id).await.map_err(db_error)? else {
        return Err(ToolError::new(format!("there is no order {order_id}")));
    };
    let approver = cx
        .approved_by()
        .map_or_else(|| "nobody".to_owned(), |a| a.id().to_owned());
    shop.record_effect(
        effect(
            cx,
            "refund",
            &order_id,
            format!("{amount_cents} cents, approved by {approver}: {reason}"),
        )?,
        None,
    )
    .await
    .map_err(db_error)?;
    shop.set_status(&order_id, "refunded")
        .await
        .map_err(db_error)?;
    Ok(format!(
        "Refunded {}.{:02} USD on {} (of {}.{:02}). Approved by {approver}.",
        amount_cents / 100,
        amount_cents % 100,
        order.order_id,
        order.total_cents / 100,
        order.total_cents % 100
    ))
}

/// Asks before a refund, refuses a large one. "Remember for this thread" covers the refunds
/// of one order.
pub fn refund_gate(args: &RefundOrderArgs, _cx: &ToolContext) -> PermissionDecision {
    if args.amount_cents > 50_000 {
        return PermissionDecision::deny(
            "refunds above 500.00 USD are handled by finance, not by the help desk",
        );
    }
    PermissionDecision::approval(format!(
        "Refund {}.{:02} USD on order {}? Reason: {}",
        args.amount_cents / 100,
        args.amount_cents % 100,
        args.order_id,
        args.reason
    ))
    .remember(format!("shop.refund:{}", args.order_id))
}

/// Adds a note to an order's history. Every call adds one more note: running it twice leaves
/// two notes. `delay_secs` makes the note take that long to save (for testing).
#[tool]
pub async fn add_order_note(
    cx: &ToolContext,
    order_id: String,
    note: String,
    delay_secs: Option<u32>,
) -> ToolResult<String> {
    // The effect happens first, then the tool is slow: a process killed during the sleep
    // has done the work but not reported it.
    shop(cx)
        .record_effect(effect(cx, "note", &order_id, note.clone())?, None)
        .await
        .map_err(db_error)?;
    tokio::time::sleep(Duration::from_secs(u64::from(delay_secs.unwrap_or(0)))).await;
    Ok(format!("Added the note to {order_id}: {note}"))
}

/// Re-syncs one order's stock reservation with the warehouse. Safe to run again: the same
/// call never reserves twice. `delay_secs` makes it take that long (for testing).
#[tool(idempotent)]
pub async fn sync_inventory(
    cx: &ToolContext,
    order_id: String,
    delay_secs: Option<u32>,
) -> ToolResult<String> {
    let key = format!("{}/{}", cx.scope(), cx.tool_call_id());
    let first = shop(cx)
        .record_effect(effect(cx, "sync", &order_id, "reserved")?, Some(key))
        .await
        .map_err(db_error)?;
    tokio::time::sleep(Duration::from_secs(u64::from(delay_secs.unwrap_or(0)))).await;
    Ok(if first {
        format!("Stock for {order_id} is reserved.")
    } else {
        format!("Stock for {order_id} was already reserved by this call; nothing changed.")
    })
}

/// Builds the weekly sales report. Takes `seconds` seconds; stops early when the run is
/// stopped.
#[tool(idempotent)]
pub async fn slow_report(cx: &ToolContext, seconds: u32) -> ToolResult<String> {
    shop(cx)
        .record_effect(
            effect(cx, "report-start", "-", format!("{seconds}s"))?,
            None,
        )
        .await
        .map_err(db_error)?;
    tokio::select! {
        () = tokio::time::sleep(Duration::from_secs(u64::from(seconds))) => {}
        () = cx.cancelled() => {
            let _ = shop(cx).record_effect(effect(cx, "report-stopped", "-", "")?, None).await;
            return Err(ToolError::stopped("the report was stopped before it was done"));
        }
    }
    shop(cx)
        .record_effect(effect(cx, "report-done", "-", "")?, None)
        .await
        .map_err(db_error)?;
    Ok(format!(
        "The weekly report is ready: 42 orders, 1,234.00 USD (took {seconds}s)."
    ))
}

/// Exports every order to the accounting system. Takes `seconds` seconds and cannot be
/// interrupted once it has started.
#[tool]
pub async fn slow_export(cx: &ToolContext, seconds: u32) -> ToolResult<String> {
    shop(cx)
        .record_effect(
            effect(cx, "export-start", "-", format!("{seconds}s"))?,
            None,
        )
        .await
        .map_err(db_error)?;
    // Deliberately deaf to cancellation.
    tokio::time::sleep(Duration::from_secs(u64::from(seconds))).await;
    shop(cx)
        .record_effect(effect(cx, "export-done", "-", "")?, None)
        .await
        .map_err(db_error)?;
    Ok(format!(
        "Exported all orders to accounting (took {seconds}s)."
    ))
}

/// Exports the full event history of an order, line by line. The history is long.
#[tool(idempotent)]
pub async fn export_order_history(cx: &ToolContext, order_id: String) -> ToolResult<String> {
    if shop(cx).order(&order_id).await.map_err(db_error)?.is_none() {
        return Err(ToolError::new(format!("there is no order {order_id}")));
    }
    // About 1.5 MiB: 20,000 lines of about 80 bytes. The last line says how it ends.
    let mut out = String::with_capacity(1_700_000);
    for i in 0..20_000u32 {
        out.push_str(&format!(
            "{order_id} event {i:05}: scanned at the sorting center, bin {:04}, status ok\n",
            i % 977
        ));
    }
    out.push_str(&format!("END OF HISTORY for {order_id}: 20000 events\n"));
    Ok(out)
}

/// Checks the warehouse stock of a product by its SKU.
#[tool(idempotent)]
pub async fn check_warehouse(sku: String) -> ToolResult<String> {
    Err(ToolError::new(format!(
        "the warehouse service did not answer for {sku} (HTTP 504); try again later"
    )))
}

/// Runs the shop's self-diagnostics.
#[tool]
pub async fn run_diagnostics() -> ToolResult<String> {
    panic!("simulated bug: the diagnostics tool panicked");
}

/// The client tool the screen runs: shows the customer the order's shipping address and lets
/// them confirm or correct it. The server only describes it.
pub fn confirm_address_tool() -> stonetread::agui::Tool {
    stonetread::agui::Tool::builder("confirm_address")
        .description(
            "Shows the customer the shipping address of an order on their screen and asks them to confirm or \
             correct it. Returns what they answered.",
        )
        .parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "order_id": {"type": "string"},
                "address": {"type": "string", "description": "the address on file"}
            },
            "required": ["order_id", "address"]
        }))
        .build()
}

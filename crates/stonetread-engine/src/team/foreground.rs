//! A normal conversation can launch a preconfigured, independent team. Only
//! addresses and status cross into the public transcript. In particular, an
//! instruction from the team's private inbox never becomes a tool result.
use super::{Engine, commands::spec, decode, load, root_of, state::invalid};
use crate::run_loop::Live;
use crate::tools::Exec;
use serde_json::json;
use sha2::{Digest, Sha256};
use stonetread_core::{Error, Result, ToolSpec};

pub(crate) fn foreground_specs() -> Vec<ToolSpec> {
    let text = json!({"type":"string","minLength":1,"maxLength":16384});
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    vec![
        spec(
            "start_task",
            "Launch the configured background team. Pass a self-contained instruction. Returns immediately. The requester sees progress and results separately. Do not poll, repeat the launch or claim completion.",
            json!({"instruction":text}),
            &["instruction"],
        ),
        spec(
            "list_tasks",
            "List up to 64 background tasks belonging to this requester and lead, active first. Use their task_id to update or stop one. Private results remain in the task view.",
            json!({}),
            &[],
        ),
        spec(
            "steer_task",
            "Send an update to an active background task in this conversation. It will read the instruction at its next opportunity.",
            json!({"task_id":id,"message":text}),
            &["task_id", "message"],
        ),
        spec(
            "cancel_task",
            "Cancel one of the requester's background tasks and its descendants. Only do this when requested.",
            json!({"task_id":id}),
            &["task_id"],
        ),
    ]
}

pub(super) async fn execute(live: &Live, exec: &Exec) -> Result<String> {
    let record = &live.owned.record;
    let thread = record.scope.validate_conversation()?;
    let owner = record
        .requested_by
        .as_ref()
        .ok_or_else(|| invalid("a requester is required"))?;
    let lead = live
        .snapshot
        .background_agent
        .as_ref()
        .ok_or_else(|| invalid("no background agent"))?;
    let engine = Engine {
        inner: live.owned.engine.upgrade().ok_or_else(Error::shut_down)?,
    };
    // Both IDs are engine-generated or pinned before executing the first attempt.
    // The separator prevents ambiguous concatenation of two opaque IDs.
    let key = format!(
        "chat-{}",
        hex::encode(Sha256::digest(format!("{}\0{}", record.run_id, exec.key)))
    );
    let reference = record.run_ref();
    let origin = Some((&reference, record.attempt));
    let result = match exec.name.as_str() {
        "start_task" => {
            let task = engine
                .start_task_from(
                    thread,
                    lead.clone(),
                    owner,
                    super::conversation::TaskInput::Instruction {
                        request_id: &key,
                        launcher: Some(&record.agent),
                        text: exec.args["instruction"].as_str().unwrap_or_default(),
                    },
                    super::TaskOptions::default(),
                    origin,
                )
                .await?;
            json!({"task_id":task.id(),"accepted":true})
        }
        "list_tasks" => {
            let mut views = engine.tasks(thread).await?;
            let roots: std::collections::HashSet<_> = views
                .iter()
                .filter(|v| {
                    v.parent_id.is_none()
                        && v.agent == lead.as_str()
                        && v.requested_by.as_deref() == Some(owner.id())
                })
                .map(|v| v.id.clone())
                .collect();
            views.retain(|v| roots.contains(&v.root_id));
            views.sort_by_key(|v| v.status.is_terminal());
            let rows: Vec<_> = views
                .iter()
                .take(64)
                .map(|v| {
                    json!({
                        "task_id":v.id, "root_id":v.root_id,"agent":v.agent,"status":v.status
                    })
                })
                .collect();
            json!({"tasks":rows,"more":views.len()>rows.len()})
        }
        "steer_task" | "cancel_task" => {
            let id = exec.args["task_id"].as_str().unwrap_or_default();
            let root = root_of(id);
            let row = load(&engine.inner, root).await?;
            let team = decode(&row)?;
            if row.thread != *thread
                || team.by.id() != owner.id()
                || team.job(root)?.view.agent != lead.as_str()
            {
                return Err(invalid("unknown task"));
            }
            let handle = engine.task_handle(thread, id).await?;
            if exec.name == "steer_task" {
                handle
                    .steer_from(
                        owner,
                        &key,
                        exec.args["message"].as_str().unwrap_or_default(),
                        origin,
                    )
                    .await?;
            } else {
                handle.cancel_from(origin).await?;
            }
            json!({"task_id":id,"accepted":true})
        }
        _ => return Err(invalid("unknown background command")),
    };
    Ok(result.to_string())
}

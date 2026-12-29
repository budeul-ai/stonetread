//! Provider replay is stored with the same step as its calls, never in public messages.
//! Only restore assistant turns selected by the current context window.
use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use stonetread_core::model::{ChatMessage, ModelToolContext};
use stonetread_core::{ModelRequest, RunId, RunRef};

use super::{Exit, Live, Window, read};

const KEY: &str = "tool_history_v1";

// Keep the actor and local targets private even from the model provider. Changing
// either invalidates the entire hosted search, including tools not ultimately called.
fn scope(live: &Live) -> String {
    let actor = live
        .owned
        .record
        .requested_by
        .as_ref()
        .map(stonetread_core::Author::id);
    let keys = (
        &live.snapshot.key,
        actor,
        &live.snapshot.tool_targets,
        &live.snapshot.tool_connections,
        live.snapshot
            .toolsets
            .iter()
            .map(|set| (&set.name, &set.account, &set.owner_id, &set.target))
            .collect::<Vec<_>>(),
        &live.snapshot.tool_members,
    );
    let data = serde_json::to_vec(&keys).expect("tool identity is a map of strings");
    hex::encode(Sha256::digest(data))
}

/// One cache per attempt. Requests within a run reuse immutable completed turns.
/// The first tool ID is generated locally; providers may recycle their call IDs.
#[derive(Default)]
pub(super) struct ToolHistory {
    loaded: HashSet<RunId>,
    turns: HashMap<String, Value>,
}

impl ToolHistory {
    pub(super) async fn context(
        &mut self,
        live: &Live,
        window: &Window,
        request: &ModelRequest,
        mut context: ModelToolContext,
    ) -> Result<ModelToolContext, Exit> {
        let members = &live.snapshot.tool_members;
        for tool in &request.tools {
            if let Some(member) = members.get(&tool.name) {
                context.members.insert(tool.name.clone(), member.clone());
            }
        }
        let provider = &live.model().provider;
        // A provider may need replay data for ordinary functions too (Gemini
        // thought signatures). Tool groups are independent of this requirement.
        if !provider.uses_tool_history(&request.model) {
            return Ok(context);
        }
        let current_scope = std::cell::OnceCell::new();
        for message in &request.messages {
            let ChatMessage::Assistant { tool_calls, .. } = message else {
                continue;
            };
            let Some(first) = tool_calls.first() else {
                continue;
            };
            let Some(call) = window
                .calls
                .get(&stonetread_core::ToolCallId::from(first.id.clone()))
            else {
                continue;
            };
            if !self.turns.contains_key(&first.id) && self.loaded.insert(call.run_id.clone()) {
                let run = RunRef::new(&live.owned.record.scope, call.run_id.clone());
                for turn in read(|| live.store().model_calls(&run)).await? {
                    if turn.provider != provider.name() || turn.model != request.model {
                        continue;
                    }
                    if let Some(detail) = turn.detail
                        && let Some(data) = detail.get(KEY)
                        && data["scope"].as_str()
                            == Some(current_scope.get_or_init(|| scope(live)).as_str())
                        && let Some(id) = data["first_call"].as_str()
                        && let Some(value) = data.get("output")
                    {
                        self.turns.insert(id.to_owned(), value.clone());
                    }
                }
            }
            if let Some(turn) = self.turns.get(&first.id) {
                context.history.insert(first.id.clone(), turn.clone());
            }
        }
        // Once compacted, a turn will never re-enter this attempt's window.
        self.turns
            .retain(|key, _| context.history.contains_key(key));
        Ok(context)
    }

    pub(super) fn finish(
        &mut self,
        live: &Live,
        reason: &str,
        first: Option<&crate::tools::StoredCall>,
        context: &ModelToolContext,
    ) -> Result<Value, Exit> {
        let mut detail = json!({"finish_reason": reason});
        if let (Some(call), Some(value)) = (first, context.recorded()) {
            let id = call.key.to_string();
            detail[KEY] = json!({"first_call": id, "scope": scope(live), "output": value});
            stonetread_core::limits::check_json("model call detail", &detail)
                .map_err(Exit::Failed)?;
            self.turns.insert(id, value.clone());
        }
        Ok(detail)
    }
}

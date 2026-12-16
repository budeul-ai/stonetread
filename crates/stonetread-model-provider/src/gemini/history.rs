//! A Gemini signature belongs to a specific part. Preserve the part layout and
//! provider call IDs separately from application-visible text and arguments.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stonetread_core::model::{ModelError, ModelToolContext, ToolCallRequest};

use super::protocol;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Part {
    Text {
        bytes: usize,
        signature: Option<String>,
    },
    Call {
        name: String,
        id: Option<String>,
        signature: Option<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Turn {
    endpoint: String,
    gemini_parts_v1: Vec<Part>,
}

impl Turn {
    pub fn new(endpoint: String) -> Self {
        Self {
            endpoint,
            gemini_parts_v1: Vec::new(),
        }
    }

    pub fn push(&mut self, part: Part) -> Result<(), ModelError> {
        // The stream reader bounds individual frames. Also bound the number
        // of fragments kept while waiting for a possible function call.
        if self.gemini_parts_v1.len() >= 65_536 {
            return Err(protocol("too many Gemini parts in a turn"));
        }
        self.gemini_parts_v1.push(part);
        Ok(())
    }

    pub fn record(&self, context: &ModelToolContext) -> Result<(), ModelError> {
        context.record(serde_json::to_value(self).map_err(|_| protocol("invalid Gemini turn"))?)
    }
}

/// Rebuild each function call using its current framework arguments. Only
/// signed positions and the remote IDs come from private provider history.
pub(super) fn restore(
    recorded: &Value,
    text: &str,
    calls: &[ToolCallRequest],
) -> Result<(Vec<Value>, Vec<Option<String>>), ModelError> {
    let turn: Turn = serde_json::from_value(recorded.clone())
        .map_err(|_| protocol("invalid Gemini replay data"))?;
    // The engine can remove an echoed "[speaker] " across several initial
    // text deltas. Use the stored transcript for those unsigned words and
    // keep the boundaries of all subsequent signed parts intact.
    let bytes = turn
        .gemini_parts_v1
        .iter()
        .try_fold(0usize, |n, part| match part {
            Part::Text { bytes, .. } => n.checked_add(*bytes),
            Part::Call { .. } => Some(n),
        })
        .ok_or_else(|| protocol("invalid Gemini text length"))?;
    let mut removed = bytes.saturating_sub(text.len());
    let mut remaining = text;
    let mut parts = Vec::new();
    let mut ids = Vec::new();
    for part in turn.gemini_parts_v1 {
        let (mut wire, signature) = match part {
            Part::Text { bytes, signature } => {
                if removed > 0 && (text.is_empty() || signature.is_some() || !ids.is_empty()) {
                    return Err(protocol("Gemini signed replay text changed"));
                }
                let skipped = removed.min(bytes);
                removed -= skipped;
                if skipped > 0 && skipped == bytes {
                    continue;
                }
                let (piece, tail) = remaining
                    .split_at_checked(bytes - skipped)
                    .ok_or_else(|| protocol("Gemini replay text changed"))?;
                remaining = tail;
                (json!({"text":piece}), signature)
            }
            Part::Call {
                name,
                id,
                signature,
            } => {
                let call = calls
                    .get(ids.len())
                    .filter(|c| c.name == name)
                    .ok_or_else(|| protocol("Gemini replay call order changed"))?;
                let args: Value = serde_json::from_str(&call.arguments)
                    .map_err(|_| protocol("invalid Gemini function arguments in history"))?;
                if !args.is_object() {
                    return Err(protocol("expected a Gemini argument object"));
                }
                let mut function = json!({"name":name, "args":args});
                if let Some(remote) = &id {
                    function["id"] = json!(remote);
                }
                ids.push(id);
                (json!({"functionCall":function}), signature)
            }
        };
        if let Some(signature) = signature {
            wire["thoughtSignature"] = json!(signature);
        }
        parts.push(wire);
    }
    if !remaining.is_empty() || ids.len() != calls.len() {
        return Err(protocol("incomplete Gemini replay data"));
    }
    Ok((parts, ids))
}

//! Normalize one JSON Chat Completion into the same event path as SSE.
//! A complete answer has explicit call identities and only one choice zero.
use super::{Choice, Chunk, Delta, FunctionDelta, OpenAiUsage, ToolCallDelta};
use crate::transport;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use stonetread_core::model::ModelError;

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    choices: Vec<Selection>,
    usage: Option<OpenAiUsage>,
    model: Option<Value>,
    error: Option<Value>,
    code: Option<Value>,
    message: Option<Value>,
}

#[derive(Deserialize)]
struct Selection {
    index: u32,
    finish_reason: String,
    message: Message,
}
#[derive(Deserialize)]
struct Message {
    role: String,
    content: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<Call>>,
}
#[derive(Deserialize)]
struct Call {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    function: Function,
}
#[derive(Deserialize)]
struct Function {
    name: String,
    arguments: String,
}

fn invalid() -> ModelError {
    ModelError::Protocol("invalid JSON Chat Completion".into())
}

pub(super) fn decode(payload: &str) -> Result<Chunk, ModelError> {
    let answer: Answer = serde_json::from_str(payload).map_err(|_| invalid())?;
    if answer.error.is_some()
        || (answer.choices.is_empty() && (answer.code.is_some() || answer.message.is_some()))
    {
        return Err(transport::stream_error(payload));
    }
    let mut zero = answer.choices.into_iter().filter(|c| c.index == 0);
    let selected = zero.next().ok_or_else(invalid)?;
    let message = selected.message;
    if zero.next().is_some() || message.role != "assistant" {
        return Err(invalid());
    }
    let calls = message.tool_calls.unwrap_or_default();
    let mut deltas = Vec::new();
    match selected.finish_reason.as_str() {
        "stop" if calls.is_empty() => {}
        "length" | "content_filter" => {} // An interrupted call must never be submitted.
        "tool_calls" if !calls.is_empty() => {
            let mut ids = HashSet::new();
            for (index, call) in calls.into_iter().enumerate() {
                if call.kind != "function"
                    || call.id.trim().is_empty()
                    || call.function.name.trim().is_empty()
                    || !ids.insert(call.id.clone())
                {
                    return Err(invalid());
                }
                deltas.push(ToolCallDelta {
                    index: Some(u32::try_from(index).map_err(|_| invalid())?),
                    id: Some(call.id),
                    function: Some(FunctionDelta {
                        name: Some(call.function.name),
                        arguments: Some(call.function.arguments),
                    }),
                });
            }
        }
        _ => return Err(invalid()),
    }
    Ok(Chunk {
        id: None,
        model: answer.model,
        usage: answer.usage,
        error: None,
        code: None,
        message: None,
        choices: vec![Choice {
            index: 0,
            finish_reason: Some(selected.finish_reason),
            delta: Some(Delta {
                content: message.content.filter(|text| !text.trim().is_empty()),
                reasoning_content: message.reasoning_content,
                tool_calls: Some(deltas),
            }),
        }],
    })
}

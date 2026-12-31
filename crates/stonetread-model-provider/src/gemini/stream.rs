//! A native stream contains one candidate across many SSE frames. Usage
//! snapshots are cumulative. Function parts are complete JSON objects.
use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Value, json};
use stonetread_core::{
    limits::MAX_PAYLOAD_BYTES,
    model::{FinishReason, ModelError, ModelEvent, ModelToolContext, Usage},
};

use super::{
    history::{Part, Turn, arguments_hash, digest},
    protocol,
};
use crate::transport::{self, EventReader};

#[derive(Clone)]
pub(super) struct Reader {
    context: ModelToolContext,
    files: crate::files::Output,
    parallel: bool,
    turn: Turn,
    calls: u32,
    ids: HashSet<String>,
    finish: Option<FinishReason>,
    response_model: Option<String>,
    replay_bytes: usize,
    usage: Option<Usage>,
}

impl Reader {
    pub fn new(mut context: ModelToolContext, parallel: bool, endpoint: String) -> Self {
        context.history.clear();
        context.members.clear();
        context.parts.clear();
        Self {
            context,
            files: crate::files::Output::default(),
            parallel,
            turn: Turn::new(endpoint),
            calls: 0,
            ids: HashSet::new(),
            finish: None,
            response_model: None,
            replay_bytes: 0,
            usage: None,
        }
    }

    fn signature(&mut self, part: &Value) -> Result<Option<String>, ModelError> {
        if part.get("thought").is_some_and(|v| !v.is_boolean()) {
            return Err(protocol("invalid Gemini thought marker"));
        }
        let signature = part
            .get("thoughtSignature")
            .map(|s| {
                s.as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| protocol("invalid Gemini thought signature"))
            })
            .transpose()?;
        self.replay_bytes = self
            .replay_bytes
            .saturating_add(signature.as_ref().map_or(0, String::len));
        if self.replay_bytes > MAX_PAYLOAD_BYTES {
            return Err(protocol("Gemini tool history too large"));
        }
        Ok(signature)
    }

    fn part(&mut self, part: &Value, events: &mut Vec<ModelEvent>) -> Result<(), ModelError> {
        let signature = self.signature(part)?;
        if let Some(blob) = part.get("inlineData") {
            if part.get("text").is_some() || part.get("functionCall").is_some() {
                return Err(protocol("ambiguous Gemini part"));
            }
            // A reasoning image is private, just like a thought signature.
            if part["thought"] != true {
                self.files.image(
                    blob["mimeType"]
                        .as_str()
                        .ok_or_else(|| protocol("missing Gemini media type"))?,
                    blob["data"]
                        .as_str()
                        .ok_or_else(|| protocol("missing Gemini image"))?,
                    events.len(),
                )?;
            }
        } else if let Some(call) = part.get("functionCall") {
            if part.get("text").is_some()
                || call.get("partialArgs").is_some()
                || call
                    .get("willContinue")
                    .is_some_and(|v| v.as_bool() != Some(false))
            {
                return Err(protocol("invalid or incomplete Gemini function call"));
            }
            if !self.parallel && self.calls != 0 {
                return Err(protocol(
                    "multiple Gemini calls with parallel_tool_calls disabled",
                ));
            }
            let name = call["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .ok_or_else(|| protocol("missing Gemini function name"))?;
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return Err(protocol("invalid Gemini arguments"));
            }
            let id = call
                .get("id")
                .map(|v| {
                    v.as_str()
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| protocol("invalid Gemini call id"))
                })
                .transpose()?;
            self.replay_bytes = self
                .replay_bytes
                .saturating_add(name.len())
                .saturating_add(id.as_ref().map_or(0, String::len));
            if self.replay_bytes > MAX_PAYLOAD_BYTES {
                return Err(protocol("Gemini tool history too large"));
            }
            if let Some(id) = &id
                && !self.ids.insert(id.clone())
            {
                return Err(protocol("duplicate Gemini call id"));
            }
            self.turn.push(Part::Call {
                name: name.to_owned(),
                id: id.clone(),
                // A single signature may cover several same-name calls.
                arguments_hash: Some(arguments_hash(&args)),
                signature,
            })?;
            events.push(ModelEvent::ToolCallStart {
                index: self.calls,
                id: id.unwrap_or_else(|| format!("call_{}", self.calls)),
                name: name.to_owned(),
            });
            events.push(ModelEvent::ToolCallArgs {
                index: self.calls,
                delta: args.to_string(),
            });
            self.calls += 1;
        } else if let Some(text) = part.get("text").and_then(Value::as_str) {
            if part["thought"] == true {
                if !text.is_empty() {
                    events.push(ModelEvent::Reasoning(text.into()));
                }
            } else {
                if !text.is_empty() {
                    events.push(ModelEvent::Text(text.into()));
                }
                if !text.is_empty() || signature.is_some() {
                    self.turn.push(Part::Text {
                        bytes: text.len(),
                        signed_text_hash: signature.as_ref().map(|_| digest(text.as_bytes())),
                        signature,
                    })?;
                }
            }
        } else {
            return Err(protocol("unsupported Gemini content part"));
        }
        Ok(())
    }

    fn complete(&mut self, reason: &str) -> Result<(), ModelError> {
        self.finish = Some(match reason {
            "STOP" if self.calls > 0 => FinishReason::ToolCalls,
            "STOP" => FinishReason::Stop,
            "MAX_TOKENS" => FinishReason::Length,
            "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
            | "IMAGE_SAFETY" => FinishReason::ContentFilter,
            _ => {
                return Err(protocol(&format!(
                    "Gemini stopped with {}",
                    transport::clip(reason)
                )));
            }
        });
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Counts {
    #[serde(rename = "promptTokenCount")]
    prompt: u64,
    #[serde(rename = "candidatesTokenCount")]
    candidates: u64,
    #[serde(rename = "thoughtsTokenCount")]
    thoughts: u64,
    #[serde(rename = "cachedContentTokenCount")]
    cached: Option<u64>,
    #[serde(rename = "toolUsePromptTokenCount")]
    tool_inputs: u64,
}

impl From<Counts> for Usage {
    fn from(c: Counts) -> Usage {
        let usage = Usage::new(
            c.prompt.saturating_add(c.tool_inputs),
            c.candidates.saturating_add(c.thoughts),
        )
        .reasoning_tokens(c.thoughts);
        c.cached.map_or(usage, |n| usage.cached_tokens(n))
    }
}

impl EventReader for Reader {
    fn observed(&self) -> bool {
        self.files.pending()
    }

    fn take_files(&mut self) -> Option<(ModelToolContext, crate::files::Output)> {
        self.files.pending().then(|| {
            (
                std::mem::take(&mut self.context),
                std::mem::take(&mut self.files),
            )
        })
    }

    fn response_model(&self) -> Option<&str> {
        self.response_model.as_deref()
    }

    fn read(&mut self, payload: &str) -> Result<Vec<ModelEvent>, ModelError> {
        let mut chunk: Value =
            serde_json::from_str(payload).map_err(|_| protocol("invalid Gemini stream JSON"))?;
        if chunk.get("error").is_some() {
            return Err(transport::stream_error(payload));
        }
        if self.response_model.is_none() {
            self.response_model = chunk
                .get("modelVersion")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        let mut events = Vec::new();
        if chunk
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .is_some_and(|reason| !reason.is_empty() && reason != "BLOCK_REASON_UNSPECIFIED")
        {
            self.complete("SAFETY")?;
        } else if let Some(candidates) = chunk.get("candidates") {
            let candidates = candidates
                .as_array()
                .ok_or_else(|| protocol("invalid Gemini candidates"))?;
            for candidate in candidates {
                if candidate.get("index").is_some_and(|i| i != 0) {
                    continue;
                }
                if self.finish.is_some() {
                    return Err(protocol("Gemini content after finish"));
                }
                if let Some(parts) = candidate.pointer("/content/parts") {
                    for part in parts
                        .as_array()
                        .ok_or_else(|| protocol("invalid Gemini parts"))?
                    {
                        self.part(part, &mut events)?;
                    }
                }
                if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
                    self.complete(reason)?;
                }
            }
        }
        if let Some(usage) = chunk.get_mut("usageMetadata") {
            let counts: Counts = serde_json::from_value(usage.take())
                .map_err(|_| protocol("invalid Gemini usage"))?;
            self.usage = Some(counts.into());
        }
        self.files.defer(&mut events)?;
        Ok(events)
    }

    fn finalize(&self) -> Result<Option<Usage>, ModelError> {
        if matches!(self.finish, Some(FinishReason::ToolCalls)) {
            if self.files.pending() {
                return Err(protocol(
                    "cannot replay a signed Gemini tool turn with images",
                ));
            }
            self.turn.record(&self.context)?;
        }
        Ok(self.finish.as_ref().and(self.usage))
    }

    fn done(&self) -> bool {
        false
    }
    fn finish(self) -> Option<FinishReason> {
        self.finish
    }
}

//! Responses uses a flat sequence of messages, calls and results. Use the SDK's
//! wire types and share the HTTP, retry and bounded SSE path with Chat Completions.

use std::collections::HashMap;

use async_openai::types::responses::{
    self as wire, CreateResponse, EasyInputMessage, FunctionCallOutput,
    FunctionCallOutputItemParam, FunctionTool, FunctionToolCall, InputItem, InputParam, Item,
    OutputItem, OutputMessageContent, ReasoningEffort, Response, Role, Status, Tool,
};
use serde_json::Value;
use stonetread_core::{
    limits::MAX_PAYLOAD_BYTES,
    model::{ChatMessage, FinishReason, ModelError, ModelEvent, ModelParams, ModelRequest, Usage},
};

use super::{EventReader, clip};

fn message(role: Role, content: &str) -> InputItem {
    EasyInputMessage {
        role,
        ..EasyInputMessage::from(content)
    }
    .into()
}

fn input(messages: &[ChatMessage]) -> InputParam {
    let mut items = Vec::with_capacity(messages.len());
    for msg in messages {
        match msg {
            ChatMessage::System { content } => items.push(message(Role::System, content)),
            ChatMessage::User { content, .. } => items.push(message(Role::User, content)),
            ChatMessage::Assistant {
                content,
                tool_calls,
            } => {
                if !content.is_empty() || tool_calls.is_empty() {
                    items.push(message(Role::Assistant, content));
                }
                for call in tool_calls {
                    items.push(
                        Item::FunctionCall(FunctionToolCall {
                            call_id: call.id.clone(),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                            ..FunctionToolCall::default()
                        })
                        .into(),
                    );
                }
            }
            ChatMessage::Tool {
                tool_call_id,
                content,
                ..
            } => {
                items.push(
                    Item::FunctionCallOutput(FunctionCallOutputItemParam {
                        call_id: Some(tool_call_id.clone()),
                        output: FunctionCallOutput::Text(content.clone()),
                        id: None,
                        status: None,
                        name: None,
                        namespace: None,
                        caller: None,
                    })
                    .into(),
                );
            }
        }
    }
    InputParam::Items(items)
}

pub(super) fn body(request: &ModelRequest, params: ModelParams) -> Result<Value, ModelError> {
    let tools = request
        .tools
        .iter()
        .map(|tool| {
            Tool::Function(FunctionTool {
                name: tool.name.clone(),
                description: Some(tool.description.clone()),
                parameters: Some(tool.parameters.clone()),
                // Keep optional fields optional, as in the original tool schema.
                strict: Some(false),
                ..FunctionTool::default()
            })
        })
        .collect::<Vec<_>>();
    let mut extra = params.extra;
    // The runtime chooses which tools to offer, even when the list is empty.
    extra.remove("tools");
    extra.entry("store").or_insert(Value::Bool(false));
    let reasoning = params
        .thinking
        .filter(|_| !extra.contains_key("reasoning"))
        .map(|think| {
            if think {
                ReasoningEffort::Medium
            } else {
                ReasoningEffort::None
            }
            .into()
        });
    let wire = CreateResponse {
        input: input(&request.messages),
        model: Some(request.model.clone()),
        stream: Some(true),
        tools: (!tools.is_empty()).then_some(tools),
        max_output_tokens: params.max_tokens,
        temperature: params.temperature,
        top_p: params.top_p,
        reasoning,
        ..CreateResponse::default()
    };
    let Value::Object(fields) =
        serde_json::to_value(wire).map_err(|error| ModelError::Config(error.to_string()))?
    else {
        return Err(ModelError::Config(
            "expected a Responses request object".into(),
        ));
    };
    extra.extend(fields);
    Ok(Value::Object(extra))
}

/// An output index is local to one response. A function's item ID labels deltas,
/// whereas its call ID connects that tool to its result in the next request.
#[derive(Default)]
pub(super) struct Reader {
    calls: HashMap<u32, FunctionToolCall>,
    text: HashMap<(u32, u32), String>,
    finish: Option<FinishReason>,
}

impl Reader {
    fn call(&mut self, index: u32, id: &str) -> Result<&mut FunctionToolCall, ModelError> {
        self.calls
            .get_mut(&index)
            .filter(|call| call.id.as_deref().is_none_or(|known| known == id))
            .ok_or_else(|| ModelError::Protocol("unmatched Responses function arguments".into()))
    }

    fn text_delta(
        &mut self,
        index: u32,
        part: u32,
        delta: String,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), ModelError> {
        append(self.text.entry((index, part)).or_default(), &delta)?;
        events.push(ModelEvent::Text(delta));
        Ok(())
    }

    fn text_done(
        &mut self,
        index: u32,
        part: u32,
        text: String,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), ModelError> {
        if let Some(delta) = supplement(self.text.entry((index, part)).or_default(), text)? {
            events.push(ModelEvent::Text(delta));
        }
        Ok(())
    }

    fn item(
        &mut self,
        index: u32,
        item: OutputItem,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), ModelError> {
        match item {
            OutputItem::FunctionCall(mut call) => {
                let arguments = std::mem::take(&mut call.arguments);
                let tracked = match self.calls.entry(index) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        events.push(ModelEvent::ToolCallStart {
                            index,
                            id: call.call_id.clone(),
                            name: call.name.clone(),
                        });
                        slot.insert(call)
                    }
                    std::collections::hash_map::Entry::Occupied(slot) => {
                        let prior = slot.into_mut();
                        if prior.call_id != call.call_id
                            || prior.name != call.name
                            || prior.id != call.id
                        {
                            return Err(ModelError::Protocol(
                                "conflicting Responses function identities".into(),
                            ));
                        }
                        prior
                    }
                };
                if let Some(delta) = supplement(&mut tracked.arguments, arguments)? {
                    events.push(ModelEvent::ToolCallArgs { index, delta });
                }
            }
            OutputItem::Message(msg) => {
                for (part, content) in msg.content.into_iter().enumerate() {
                    let text = match content {
                        OutputMessageContent::OutputText(value) => value.text,
                        OutputMessageContent::Refusal(value) => value.refusal,
                    };
                    let part = u32::try_from(part)
                        .map_err(|_| ModelError::Protocol("too many output parts".into()))?;
                    self.text_done(index, part, text, events)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn terminal(
        &mut self,
        response: Response,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), ModelError> {
        if let Some(error) = response.error {
            return Err(ModelError::Api {
                status: 200,
                code: serde_json::to_value(error.code)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned)),
                message: clip(&error.message),
                request_id: Some(response.id),
            });
        }
        for (index, item) in response.output.into_iter().enumerate() {
            self.item(
                u32::try_from(index)
                    .map_err(|_| ModelError::Protocol("too many response items".into()))?,
                item,
                events,
            )?;
        }
        self.finish = Some(match response.status {
            Status::Completed if !self.calls.is_empty() => FinishReason::ToolCalls,
            Status::Completed => FinishReason::Stop,
            Status::Incomplete => match response
                .incomplete_details
                .as_ref()
                .map(|d| d.reason.as_str())
            {
                Some("max_output_tokens") => FinishReason::Length,
                Some("content_filter") => FinishReason::ContentFilter,
                _ => return Err(ModelError::Protocol("incomplete Responses output".into())),
            },
            _ => {
                return Err(ModelError::Protocol(format!(
                    "unexpected terminal status {:?}",
                    response.status
                )));
            }
        });
        if let Some(usage) = response.usage {
            events.push(ModelEvent::Usage(
                Usage::new(usage.input_tokens.into(), usage.output_tokens.into())
                    .cached_tokens(usage.input_tokens_details.cached_tokens.into())
                    .reasoning_tokens(usage.output_tokens_details.reasoning_tokens.into()),
            ));
        }
        Ok(())
    }
}

/// The completed item repeats the text or arguments already streamed. Accept a
/// missing suffix from the snapshot but never publish a repeated or divergent piece.
fn supplement(seen: &mut String, full: String) -> Result<Option<String>, ModelError> {
    let tail = full
        .strip_prefix(seen.as_str())
        .ok_or_else(|| ModelError::Protocol("Responses output changed while streaming".into()))?;
    if tail.is_empty() {
        return Ok(None);
    }
    let delta = tail.to_owned();
    *seen = full;
    Ok(Some(delta))
}

fn append(seen: &mut String, piece: &str) -> Result<(), ModelError> {
    if seen.len().saturating_add(piece.len()) > MAX_PAYLOAD_BYTES {
        return Err(ModelError::Protocol(
            "Responses output exceeded the payload limit".into(),
        ));
    }
    seen.push_str(piece);
    Ok(())
}

// Accept new tags without masking malformed events we consume. The SDK’s
// closed enum rejects extensions, so use its payload types with an open tag.
#[derive(serde::Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "response.output_text.delta")]
    OutputTextDelta(wire::ResponseTextDeltaEvent),
    #[serde(rename = "response.refusal.delta")]
    RefusalDelta(wire::ResponseRefusalDeltaEvent),
    #[serde(rename = "response.output_text.done")]
    OutputTextDone(wire::ResponseTextDoneEvent),
    #[serde(rename = "response.refusal.done")]
    RefusalDone(wire::ResponseRefusalDoneEvent),
    #[serde(rename = "response.reasoning_summary_text.delta")]
    ReasoningSummaryTextDelta(wire::ResponseReasoningSummaryTextDeltaEvent),
    #[serde(rename = "response.reasoning_text.delta")]
    ReasoningTextDelta(wire::ResponseReasoningTextDeltaEvent),
    #[serde(rename = "response.output_item.added")]
    OutputItemAdded(wire::ResponseOutputItemAddedEvent),
    #[serde(rename = "response.output_item.done")]
    OutputItemDone(wire::ResponseOutputItemDoneEvent),
    #[serde(rename = "response.function_call_arguments.delta")]
    FunctionCallArgumentsDelta(wire::ResponseFunctionCallArgumentsDeltaEvent),
    #[serde(rename = "response.function_call_arguments.done")]
    FunctionCallArgumentsDone(wire::ResponseFunctionCallArgumentsDoneEvent),
    #[serde(rename = "response.completed")]
    Completed(wire::ResponseCompletedEvent),
    #[serde(rename = "response.incomplete")]
    Incomplete(wire::ResponseIncompleteEvent),
    #[serde(rename = "response.failed")]
    Failed(wire::ResponseFailedEvent),
    #[serde(rename = "error")]
    Error(wire::ResponseErrorEvent),
    #[serde(other)]
    Other,
}

impl EventReader for Reader {
    fn done(&self) -> bool {
        self.finish.is_some()
    }
    fn finish(self) -> Option<FinishReason> {
        self.finish
    }
    fn read(&mut self, payload: &str) -> Result<Vec<ModelEvent>, ModelError> {
        let event = serde_json::from_str::<Event>(payload)
            .map_err(|err| ModelError::Protocol(format!("invalid Responses event: {err}")))?;
        let mut out = Vec::new();
        match event {
            Event::OutputTextDelta(e) => {
                self.text_delta(e.output_index, e.content_index, e.delta, &mut out)?;
            }
            Event::RefusalDelta(e) => {
                self.text_delta(e.output_index, e.content_index, e.delta, &mut out)?;
            }
            Event::OutputTextDone(e) => {
                self.text_done(e.output_index, e.content_index, e.text, &mut out)?;
            }
            Event::RefusalDone(e) => {
                self.text_done(e.output_index, e.content_index, e.refusal, &mut out)?;
            }
            Event::ReasoningSummaryTextDelta(e) => out.push(ModelEvent::Reasoning(e.delta)),
            Event::ReasoningTextDelta(e) => out.push(ModelEvent::Reasoning(e.delta)),
            Event::OutputItemAdded(e) => self.item(e.output_index, e.item, &mut out)?,
            Event::OutputItemDone(e) => self.item(e.output_index, e.item, &mut out)?,
            Event::FunctionCallArgumentsDelta(e) => {
                append(
                    &mut self.call(e.output_index, &e.item_id)?.arguments,
                    &e.delta,
                )?;
                out.push(ModelEvent::ToolCallArgs {
                    index: e.output_index,
                    delta: e.delta,
                });
            }
            Event::FunctionCallArgumentsDone(e) => {
                let tracked = self.call(e.output_index, &e.item_id)?;
                if e.name.is_some_and(|name| name != tracked.name) {
                    return Err(ModelError::Protocol(
                        "a Responses function changed its name".into(),
                    ));
                }
                if let Some(delta) = supplement(&mut tracked.arguments, e.arguments)? {
                    out.push(ModelEvent::ToolCallArgs {
                        index: e.output_index,
                        delta,
                    });
                }
            }
            Event::Completed(e) => self.terminal(e.response, &mut out)?,
            Event::Incomplete(e) => self.terminal(e.response, &mut out)?,
            Event::Failed(e) => self.terminal(e.response, &mut out)?,
            Event::Error(e) => {
                return Err(ModelError::Api {
                    status: 200,
                    code: e.code,
                    message: clip(&e.message),
                    request_id: None,
                });
            }
            Event::Other => {}
        }
        Ok(out)
    }
}

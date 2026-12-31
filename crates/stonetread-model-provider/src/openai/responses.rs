//! Responses uses a flat sequence of messages, calls and results. Use the SDK's
//! wire types and share the HTTP, retry and bounded SSE path with Chat Completions.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

mod media;
mod native;
use super::policy::{Scope, Selection};
use native::Native;

use async_openai::types::responses::{
    self as wire, CreateResponse, EasyInputMessage, FunctionCallOutput,
    FunctionCallOutputItemParam, FunctionTool, FunctionToolCall, InputItem, InputParam, Item,
    OutputItem, OutputMessageContent, ReasoningEffort, Response, Role, Status, Tool,
};
use serde_json::Value;
use stonetread_core::{
    limits::MAX_PAYLOAD_BYTES,
    model::{
        ChatMessage, FinishReason, ModelError, ModelEvent, ModelParams, ModelRequest,
        ModelToolContext, ToolSpec,
    },
};

use super::{EventReader, OpenAiUsage, clip};

fn message(role: Role, content: &str) -> InputItem {
    EasyInputMessage {
        role,
        ..EasyInputMessage::from(content)
    }
    .into()
}

async fn input(
    messages: &[ChatMessage],
    mut native: Option<&mut Native>,
    context: &ModelToolContext,
) -> Result<InputParam, ModelError> {
    let mut ids = HashMap::new();
    let mut items = Vec::with_capacity(messages.len());
    for (index, msg) in messages.iter().enumerate() {
        let parts = context.parts.get(&index);
        match msg {
            ChatMessage::System { content } => items.push(message(Role::System, content)),
            ChatMessage::User { content, .. } => {
                let mut user = EasyInputMessage::from(content.as_str());
                if let Some(parts) = parts {
                    user.content =
                        wire::EasyInputContent::ContentList(media::input(context, parts).await?);
                }
                items.push(user.into());
            }
            ChatMessage::Assistant {
                content,
                tool_calls,
            } => {
                if native
                    .as_deref_mut()
                    .is_some_and(|plan| plan.replay(tool_calls, &mut ids, &mut items))
                {
                    continue;
                }
                if !content.is_empty() || tool_calls.is_empty() {
                    items.push(message(Role::Assistant, content));
                }
                for call in tool_calls {
                    // For an old or invalidated turn, keep the visible transcript
                    // without exporting the runtime's internal replay key.
                    let call_id = if native.is_some() {
                        let id = format!("call_history_{}", items.len());
                        ids.insert(call.id.clone(), id.clone());
                        id
                    } else {
                        call.id.clone()
                    };
                    items.push(
                        Item::FunctionCall(FunctionToolCall {
                            call_id,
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
                        call_id: Some(
                            ids.remove(tool_call_id)
                                .unwrap_or_else(|| tool_call_id.clone()),
                        ),
                        output: match parts {
                            Some(parts) => {
                                FunctionCallOutput::Content(media::input(context, parts).await?)
                            }
                            None => FunctionCallOutput::Text(content.clone()),
                        },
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
    Ok(InputParam::Items(items))
}

fn flat(tool: &ToolSpec, strict: bool) -> Tool {
    Tool::Function(FunctionTool {
        name: tool.name.clone(),
        description: Some(tool.description.clone()),
        parameters: Some(tool.parameters.clone()),
        strict: Some(strict),
        ..FunctionTool::default()
    })
}

pub(super) async fn prepare(
    provider: &super::OpenAiCompatible,
    request: &ModelRequest,
    params: ModelParams,
    mut context: ModelToolContext,
    selection: Selection,
    strict: bool,
) -> Result<(Value, Reader, bool), ModelError> {
    let mut extra = params.extra;
    let files = selection.images || !context.parts.is_empty();
    if files
        && (!context.has_file_store()
            || extra.contains_key("previous_response_id")
            || extra.contains_key("conversation")
            || extra.get("store").is_some_and(|v| v != false))
    {
        return Err(ModelError::Config(
            "Responses files require a host file store and runtime-managed history".into(),
        ));
    }
    let (mut tools, mut native) = if selection.namespace && !context.members.is_empty() {
        if extra.contains_key("previous_response_id") || extra.contains_key("conversation") {
            return Err(ModelError::Config(
                "native tools require runtime-managed history".into(),
            ));
        }
        let include = extra
            .entry("include")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| ModelError::Config("include must be a list".into()))?;
        if !include.iter().any(|v| v == "reasoning.encrypted_content") {
            include.push(Value::String("reasoning.encrypted_content".into()));
        }
        let (tools, plan) =
            Native::build(provider, request, context.clone(), selection.search, strict)?;
        (tools, Some(plan))
    } else {
        (
            request
                .tools
                .iter()
                .map(|tool| flat(tool, strict))
                .collect(),
            None,
        )
    };
    if selection.images {
        tools.push(Tool::ImageGeneration(wire::ImageGenTool::default()));
    }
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
    let input = input(&request.messages, native.as_mut(), &context).await?;
    context.members.clear();
    context.history.clear();
    context.parts.clear();
    let wire = CreateResponse {
        input,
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
    if selection.images {
        context.guard_file_output().await?;
    }
    Ok((
        Value::Object(extra),
        Reader {
            scope: selection.scope,
            native: native.map(Arc::new),
            media: media::Media::new(&provider.name, context, selection.images),
            ..Reader::default()
        },
        files,
    ))
}

/// An output index is local to one response. A function's item ID labels deltas,
/// whereas its call ID connects that tool to its result in the next request.
#[derive(Clone, Default)]
pub(super) struct Reader {
    scope: Scope,
    media: media::Media,
    native: Option<Arc<Native>>,
    order: Vec<String>,
    sealed: HashSet<u32>,
    observed: bool,
    searches: HashMap<u32, (String, bool)>,
    calls: HashMap<u32, FunctionToolCall>,
    text: HashMap<(u32, u32), String>,
    finish: Option<FinishReason>,
    response_model: Option<String>,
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
        if !self.media.defer_text(index, part) {
            events.push(ModelEvent::Text(delta));
        }
        Ok(())
    }

    fn text_done(
        &mut self,
        index: u32,
        part: u32,
        text: String,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), ModelError> {
        if let Some(delta) = supplement(self.text.entry((index, part)).or_default(), text)?
            && !self.media.defer_text(index, part)
        {
            events.push(ModelEvent::Text(delta));
        }
        Ok(())
    }

    fn search(
        &mut self,
        index: u32,
        id: String,
        execution: wire::ToolSearchExecutionType,
        result: bool,
    ) -> Result<(), ModelError> {
        if execution != wire::ToolSearchExecutionType::Server
            || !self.native.as_ref().is_some_and(|plan| plan.has_search())
            || self.calls.contains_key(&index)
            || self
                .searches
                .get(&index)
                .is_some_and(|(prior, output)| prior != &id || *output != result)
        {
            return Err(ModelError::Protocol(
                "unexpected Responses tool search".into(),
            ));
        }
        self.searches.insert(index, (id, result));
        Ok(())
    }

    fn function(
        &mut self,
        index: u32,
        mut call: FunctionToolCall,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), ModelError> {
        let arguments = std::mem::take(&mut call.arguments);
        let tracked = match self.calls.entry(index) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                if self.searches.contains_key(&index)
                    || call.call_id.is_empty()
                    || self.order.contains(&call.call_id)
                {
                    return Err(ModelError::Protocol(
                        "duplicate or invalid Responses call ID".into(),
                    ));
                }
                let name = match &self.native {
                    Some(plan) => plan.resolve(&call)?,
                    None if call.namespace.is_none() => call.name.clone(),
                    None => {
                        return Err(ModelError::Protocol(
                            "unexpected Responses namespace".into(),
                        ));
                    }
                };
                self.scope.check(&name, self.order.len())?;
                self.order.push(call.call_id.clone());
                events.push(ModelEvent::ToolCallStart {
                    index,
                    id: call.call_id.clone(),
                    name,
                });
                slot.insert(call)
            }
            std::collections::hash_map::Entry::Occupied(slot) => {
                let prior = slot.into_mut();
                if prior.call_id != call.call_id
                    || prior.name != call.name
                    || prior.namespace != call.namespace
                    || prior.id != call.id
                {
                    return Err(ModelError::Protocol(
                        "conflicting Responses function identities".into(),
                    ));
                }
                prior
            }
        };
        if self.sealed.contains(&index) && tracked.arguments != arguments {
            return Err(changed_arguments());
        }
        if let Some(delta) = supplement(&mut tracked.arguments, arguments)? {
            events.push(ModelEvent::ToolCallArgs { index, delta });
        }
        Ok(())
    }

    fn item(
        &mut self,
        index: u32,
        item: OutputItem,
        terminal: Option<&Status>,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), ModelError> {
        self.observed = true;
        match item {
            OutputItem::ToolSearchCall(call) => {
                self.search(index, call.id, call.execution, false)?;
            }
            OutputItem::ToolSearchOutput(result) => {
                self.search(index, result.id, result.execution, true)?;
            }
            OutputItem::FunctionCall(call) => self.function(index, call, events)?,
            OutputItem::ImageGenerationCall(image) if terminal == Some(&Status::Completed) => {
                self.media.image(image, events.len())?;
            }
            OutputItem::ImageGenerationCall(image) if terminal.is_none() => {
                self.media.announce(index, &image)?;
            }
            OutputItem::Message(msg) => {
                self.media.start_message(index);
                for (part, content) in msg.content.into_iter().enumerate() {
                    let (text, annotations) = match content {
                        OutputMessageContent::OutputText(value) => (value.text, value.annotations),
                        OutputMessageContent::Refusal(value) => (value.refusal, Vec::new()),
                    };
                    let part = u32::try_from(part)
                        .map_err(|_| ModelError::Protocol("too many output parts".into()))?;
                    self.text_done(index, part, text, events)?;
                    if terminal.is_some()
                        && self.media.defer_text(index, part)
                        && let Some(text) = self.text.remove(&(index, part))
                        && !text.is_empty()
                    {
                        events.push(ModelEvent::Text(text));
                    }
                    if terminal == Some(&Status::Completed)
                        && msg.status == wire::OutputStatus::Completed
                    {
                        self.media.citations(&annotations, events.len())?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn terminal(
        &mut self,
        TerminalResponse { response, usage }: TerminalResponse,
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
        self.response_model = Some(response.model);
        let completed = response.status == Status::Completed;
        if completed {
            self.media.check(&response.output)?;
        }
        let output = (self.native.is_some() && completed).then(|| {
            // Never copy images into a replayable native tool turn.
            response
                .output
                .iter()
                .filter(|item| !matches!(item, OutputItem::ImageGenerationCall(_)))
                .cloned()
                .collect()
        });
        let mut functions = 0;
        let mut searches = 0;
        let mut item_ids = HashSet::new();
        for (index, item) in response.output.into_iter().enumerate() {
            match &item {
                OutputItem::FunctionCall(call) => {
                    if response.status == Status::Completed
                        && (call
                            .status
                            .is_some_and(|s| s != wire::OutputStatus::Completed)
                            || call
                                .id
                                .as_ref()
                                .is_some_and(|id| !item_ids.insert(id.clone())))
                    {
                        return Err(ModelError::Protocol(
                            "invalid terminal Responses function".into(),
                        ));
                    }
                    functions += 1;
                }
                OutputItem::ToolSearchCall(_) | OutputItem::ToolSearchOutput(_) => searches += 1,
                OutputItem::ImageGenerationCall(image)
                    if completed && (image.id.is_empty() || !item_ids.insert(image.id.clone())) =>
                {
                    return Err(ModelError::Protocol("invalid Responses image ID".into()));
                }
                _ => {}
            }
            self.item(
                u32::try_from(index)
                    .map_err(|_| ModelError::Protocol("too many response items".into()))?,
                item,
                Some(&response.status),
                events,
            )?;
        }
        // A partial item may have announced a call that never completed. This
        // applies equally to a flat endpoint, where no native replay is saved.
        if response.status == Status::Completed
            && (functions != self.calls.len() || searches != self.searches.len())
        {
            return Err(ModelError::Protocol(
                "incomplete Responses tool history".into(),
            ));
        }
        if self.media.files.pending() && !self.calls.is_empty() {
            return Err(ModelError::Protocol(
                "cannot replay files with tool calls".into(),
            ));
        }
        if let (Some(native), Some(output)) = (&self.native, output) {
            native.record(&response.id, &self.order, output)?;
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
        if let Some(usage) = usage {
            events.push(ModelEvent::Usage(usage.into()));
        }
        Ok(())
    }
}

fn changed_arguments() -> ModelError {
    ModelError::Protocol("a completed Responses argument list changed".into())
}

/// The completed item repeats the text or arguments already streamed. Accept a
/// missing suffix from the snapshot but never publish a repeated or divergent piece.
fn supplement(seen: &mut String, full: String) -> Result<Option<String>, ModelError> {
    if full.len() > MAX_PAYLOAD_BYTES {
        return Err(ModelError::Protocol(
            "Responses output exceeded the payload limit".into(),
        ));
    }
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

// Keep native output validation while preserving cache details omitted by the
// typed SDK. Only the terminal usage object is consumed by our adapter.
#[derive(serde::Deserialize)]
struct TerminalResponse {
    usage: Option<OpenAiUsage>,
    #[serde(flatten)]
    response: Response,
}

#[derive(serde::Deserialize)]
struct TerminalEvent {
    #[serde(rename = "sequence_number")]
    _sequence_number: u64,
    response: TerminalResponse,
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
    Completed(TerminalEvent),
    #[serde(rename = "response.incomplete")]
    Incomplete(TerminalEvent),
    #[serde(rename = "response.failed")]
    Failed(TerminalEvent),
    #[serde(rename = "error")]
    Error(wire::ResponseErrorEvent),
    #[serde(other)]
    Other,
}

impl EventReader for Reader {
    fn take_files(&mut self) -> Option<(ModelToolContext, crate::files::Output)> {
        self.media.files.pending().then(|| {
            (
                std::mem::take(&mut self.media.context),
                std::mem::take(&mut self.media.files),
            )
        })
    }

    fn response_model(&self) -> Option<&str> {
        self.response_model.as_deref()
    }

    fn observed(&self) -> bool {
        self.observed
    }

    fn done(&self) -> bool {
        self.finish.is_some()
    }
    fn finish(self) -> Option<FinishReason> {
        self.finish
    }
    fn read(&mut self, payload: &str) -> Result<Vec<ModelEvent>, ModelError> {
        let event = serde_json::from_str::<Event>(payload)
            .map_err(|_| ModelError::Protocol("invalid Responses event".into()))?;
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
            Event::OutputItemAdded(e) => self.item(e.output_index, e.item, None, &mut out)?,
            Event::OutputItemDone(e) => {
                self.item(e.output_index, e.item, None, &mut out)?;
                if self.calls.contains_key(&e.output_index) {
                    self.sealed.insert(e.output_index);
                }
            }
            Event::FunctionCallArgumentsDelta(e) => {
                if self.sealed.contains(&e.output_index) {
                    return Err(changed_arguments());
                }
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
                let sealed = !self.sealed.insert(e.output_index);
                let tracked = self.call(e.output_index, &e.item_id)?;
                if sealed && tracked.arguments != e.arguments {
                    return Err(changed_arguments());
                }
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
            Event::Completed(e) if e.response.response.status == Status::Completed => {
                self.terminal(e.response, &mut out)?;
            }
            Event::Incomplete(e) if e.response.response.status == Status::Incomplete => {
                self.terminal(e.response, &mut out)?;
            }
            Event::Failed(e) if e.response.response.status == Status::Failed => {
                self.terminal(e.response, &mut out)?;
            }
            Event::Completed(_) | Event::Incomplete(_) | Event::Failed(_) => {
                return Err(ModelError::Protocol(
                    "inconsistent terminal Responses status".into(),
                ));
            }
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
        self.media.files.defer(&mut out)?;
        Ok(out)
    }
}

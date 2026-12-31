//! Translate one provider stream into events, preserving partial output and accounting
//! for reported or estimated usage even when the response stops early.

use std::collections::HashMap;

use futures::StreamExt;
use serde_json::json;
use stonetread_core::model::ModelToolContext;
use stonetread_core::{
    ContentPart, Error, ErrorCode, FinishReason, Message, MessageId, ModelEvent, ModelRequest,
    RunEvent, ToolCallId, Usage,
};
use tracing::Instrument;

use super::step::Pending;
use super::{Exit, Live};
use crate::context::token_count;
use crate::limits;
use crate::settings::MAX_MERGED_DELTA_BYTES;

/// Every this many events of a response, the loop waits for room in the writer.
const ROOM_EVERY: usize = 64;

/// A tool call as the model streamed it.
pub(super) struct Streamed {
    pub(super) key: ToolCallId,
    pub(super) name: String,
    pub(super) arguments: String,
}

/// What one response was.
pub(super) struct Response {
    pub(super) reasoning: Vec<(MessageId, String)>,
    pub(super) text_id: MessageId,
    pub(super) text: String,
    pub(super) parts: Vec<ContentPart>,
    pub(super) calls: Vec<Streamed>,
    pub(super) finish: FinishReason,
}

/// The parts of a response that are open on the wire.
struct Open {
    reported_usage: Option<Usage>,
    input_estimate: Option<u64>,
    text_id: MessageId,
    text: String,
    files: Vec<(usize, stonetread_core::FileRef)>,
    in_text: bool,
    text_started: bool,
    reasoning: Vec<(MessageId, String)>,
    in_reasoning: bool,
    calls: Vec<Streamed>,
    current_call: Option<usize>,
    /// Each call's position in `calls`, by the provider's `index`.
    by_index: HashMap<u32, usize>,
    /// Pieces of arguments that came before their call's start, by index.
    early: HashMap<u32, String>,
    /// The marks the request put on others' messages ("[name] "): the framework's own, which it
    /// drops from the start of the agent's text. Emptied once the text's start
    /// is decided.
    marks: Vec<String>,
    /// The text's first characters, held back while they can still be a mark.
    held: String,
}

impl Open {
    // Offsets refer to the final unmarked text. Avoid copying each token delta.
    fn parts(&mut self) -> Vec<ContentPart> {
        if self.files.is_empty() {
            return vec![];
        }
        let mut at = 0;
        let mut parts = Vec::new();
        for (end, file) in self.files.drain(..) {
            if at < end {
                parts.push(ContentPart::Text(self.text[at..end].into()));
            }
            parts.push(ContentPart::File(file));
            at = end;
        }
        if at < self.text.len() {
            parts.push(ContentPart::Text(self.text[at..].into()));
        }
        parts
    }

    /// What of a text piece goes out now (D34). While the text's first characters can still be
    /// a mark they are held back; a mark followed by more text is dropped; anything else goes
    /// out as it came. `None`: held.
    fn unmarked(&mut self, piece: String) -> Option<String> {
        if self.marks.is_empty() {
            return Some(piece);
        }
        self.held.push_str(&piece);
        let held = self.held.as_str();
        let found = self
            .marks
            .iter()
            .find(|mark| held.len() > mark.len() && held.starts_with(mark.as_str()))
            .map(String::len);
        if found.is_none() && self.marks.iter().any(|mark| mark.starts_with(held)) {
            return None;
        }
        self.marks.clear();
        let mut held = std::mem::take(&mut self.held);
        Some(match found {
            Some(length) => held.split_off(length),
            None => held,
        })
    }

    fn close_reasoning(&mut self, live: &Live, incomplete: bool) {
        if self.in_reasoning
            && let Some((id, _)) = self.reasoning.last()
        {
            live.owned.port.emit(RunEvent::ReasoningFinished {
                message: id.clone(),
                incomplete,
            });
            self.in_reasoning = false;
        }
    }

    fn close_text(&mut self, live: &Live, incomplete: bool) {
        if self.in_text {
            // What was held back as a possible mark is the whole text: it goes out as it came
            // (D34). It is shorter than a mark, so it is far below the payload limit.
            self.marks.clear();
            let held = std::mem::take(&mut self.held);
            if !held.is_empty() {
                self.text.push_str(&held);
                live.owned.port.emit(RunEvent::TextDelta {
                    message: self.text_id.clone(),
                    delta: held,
                });
            }
            live.owned.port.emit(RunEvent::TextFinished {
                message: self.text_id.clone(),
                incomplete,
            });
            self.in_text = false;
        }
    }

    fn close_call(&mut self, live: &Live) {
        if let Some(index) = self.current_call.take() {
            live.owned.port.emit(RunEvent::ToolCallFinished {
                call: self.calls[index].key.clone(),
            });
        }
    }

    /// Closes what is open in the library's order: the text, the tool call, the reasoning.
    fn close_all(&mut self, live: &Live, incomplete: bool) {
        self.close_text(live, incomplete);
        self.close_call(live);
        self.close_reasoning(live, incomplete);
    }
}

/// Streams the model's response into the run's events.
pub(super) async fn read(
    live: &mut Live,
    request: ModelRequest,
    marks: Vec<String>,
    pending: &mut Pending,
    input_estimate: Option<u64>,
    context: ModelToolContext,
) -> Result<Response, Exit> {
    let mut open = Open {
        reported_usage: None,
        input_estimate,
        text_id: MessageId::for_server(),
        text: String::new(),
        files: Vec::new(),
        in_text: false,
        text_started: false,
        reasoning: Vec::new(),
        in_reasoning: false,
        calls: Vec::new(),
        current_call: None,
        by_index: HashMap::new(),
        early: HashMap::new(),
        marks,
        held: String::new(),
    };
    let span = crate::gen_ai::model(pending.id(), live.model(), "step");
    let result = receive(live, &request, &mut open, context, pending)
        .instrument(span.clone())
        .await;
    let state = result.as_ref().map_or_else(Cut::outcome, |_| "succeeded");
    crate::gen_ai::outcome(&span, state, matches!(state, "incomplete" | "failed"));
    match &result {
        Err(Cut::Lost) => {
            // A refused event batch still leaves this worker responsible for usage.
            // Count held text without emitting anything else into the rejected stream.
            if !pending.was_dispatched() || live.owned.signals.refusal().is_none() {
                return Err(Exit::Lost);
            }
            open.text.push_str(&open.held);
        }
        Err(Cut::Stopped) if !pending.was_dispatched() => return Err(Exit::Cancelled),
        _ => {
            if result.is_err() {
                live.owned.port.hurry();
            }
            open.close_all(live, result.is_err());
        }
    }
    // Share one accounting path across successful, failed and stopped streams.
    let estimated = open.reported_usage.is_none();
    let (mut open, usage) = match open.reported_usage {
        Some(usage) => (open, usage),
        None => live
            .tokenizer
            .measure(move |counter| {
                let usage = estimate(&request, &open, counter);
                (open, usage)
            })
            .await
            .map_err(Exit::Failed)?,
    };
    crate::gen_ai::usage(&span, usage);
    pending.record_usage(usage, estimated);
    let end = match result {
        Ok(finish) => Ok(finish),
        Err(Cut::Lost) => return Err(Exit::Lost),
        Err(Cut::Stopped) => Err((json!({ "cut_off": "stop" }), Exit::Cancelled)),
        Err(Cut::Failed(message)) => Err((
            json!({ "error": message }),
            Exit::Failed(Error::new(ErrorCode::ModelFailed, message)),
        )),
        Err(Cut::Incomplete { reason }) => Err((
            json!({ "finish_reason": reason }),
            Exit::Failed(Error::new(
                ErrorCode::ModelFailed,
                format!("the model returned an incomplete response ({reason})"),
            )),
        )),
    };
    match end {
        Ok(finish) => Ok(Response {
            parts: open.parts(),
            reasoning: open.reasoning,
            text_id: open.text_id,
            text: open.text,
            calls: open.calls,
            finish,
        }),
        Err((detail, exit)) => {
            for (id, text) in open.reasoning {
                live.pending.cut_short.push(
                    Message::reasoning(text)
                        .id(id)
                        .author(live.author.clone())
                        .incomplete(true),
                );
            }
            if open.text_started {
                live.pending.cut_short.push(
                    Message::assistant(open.text)
                        .id(open.text_id)
                        .author(live.author.clone())
                        .incomplete(true),
                );
            }
            pending.cut_short(detail);
            Err(exit)
        }
    }
}

enum Cut {
    Lost,
    Stopped,
    Failed(String),
    Incomplete { reason: &'static str },
}

impl Cut {
    fn outcome(&self) -> &'static str {
        match self {
            Self::Stopped => "cancelled",
            Self::Lost => "lost",
            Self::Incomplete { .. } => "incomplete",
            Self::Failed(_) => "failed",
        }
    }
}

// One table of model events, as the brief gives it.
#[allow(clippy::too_many_lines)]
async fn receive(
    live: &Live,
    request: &ModelRequest,
    open: &mut Open,
    mut context: ModelToolContext,
    pending: &mut Pending,
) -> Result<FinishReason, Cut> {
    let signals = live.owned.signals.clone();
    let provider = live.model().provider.clone();
    let _selection = context.bind_file_call();
    let started = tokio::select! {
        biased;
        () = signals.lost() => return Err(Cut::Lost),
        () = signals.cancelled() => {
            return Err(Cut::Stopped);
        }
        started = async {
            pending.mark_dispatched();
            crate::gen_ai::dispatched(live.model());
            provider.stream_with_tools(request.clone(), context).await
        } => started,
    };
    let mut events = started.map_err(|error| Cut::Failed(error.to_string()))?;
    let mut finish = None;
    let mut seen = 0usize;
    loop {
        // Account for every event already read, including Usage at the batch boundary.
        if seen == ROOM_EVERY {
            live.owned.port.room().await.map_err(|_| Cut::Lost)?;
            seen = 0;
        }
        let event = tokio::select! {
            biased;
            () = signals.lost() => return Err(Cut::Lost),
            () = signals.cancelled() => {
                return Err(Cut::Stopped);
            }
            event = events.next() => event,
        };
        let event = match event {
            None => break,
            Some(Err(error)) => {
                return Err(Cut::Failed(error.to_string()));
            }
            Some(Ok(event)) => event,
        };
        seen += 1;
        let port = &live.owned.port;
        match event {
            ModelEvent::File(file) => {
                open.close_reasoning(live, false);
                if !open.held.is_empty() {
                    let held = std::mem::take(&mut open.held);
                    open.text.push_str(&held);
                    port.emit(RunEvent::TextDelta {
                        message: open.text_id.clone(),
                        delta: held,
                    });
                }
                open.marks.clear();
                open.files.push((open.text.len(), file));
                stonetread_core::validate_files(open.files.iter().map(|(_, file)| file))
                    .map_err(|_| Cut::Failed("invalid or excessive file output".into()))?;
            }
            ModelEvent::Reasoning(piece) => {
                if !open.in_reasoning {
                    let id = MessageId::for_server();
                    port.emit(RunEvent::ReasoningStarted {
                        message: id.clone(),
                    });
                    open.reasoning.push((id, String::new()));
                    open.in_reasoning = true;
                }
                if let Some((id, text)) = open.reasoning.last_mut() {
                    let over = limits::overflow(text.len(), &piece).map(str::to_owned);
                    let piece = over.clone().unwrap_or(piece);
                    text.push_str(&piece);
                    port.emit(RunEvent::ReasoningDelta {
                        message: id.clone(),
                        delta: piece,
                    });
                    if over.is_some() {
                        return Err(Cut::Failed(limits::ANSWER_TOO_LARGE.to_owned()));
                    }
                }
            }
            ModelEvent::Text(piece) => {
                open.close_reasoning(live, false);
                if !open.in_text {
                    port.emit(RunEvent::TextStarted {
                        message: open.text_id.clone(),
                    });
                    open.in_text = true;
                    open.text_started = true;
                }
                let Some(piece) = open.unmarked(piece) else {
                    continue;
                };
                let over = limits::overflow(open.text.len(), &piece).map(str::to_owned);
                let piece = over.clone().unwrap_or(piece);
                open.text.push_str(&piece);
                port.emit(RunEvent::TextDelta {
                    message: open.text_id.clone(),
                    delta: piece,
                });
                if over.is_some() {
                    return Err(Cut::Failed(limits::ANSWER_TOO_LARGE.to_owned()));
                }
            }
            ModelEvent::ToolCallStart { index, name, .. } => {
                // A repeated start for one index is ignored.
                if open.by_index.contains_key(&index) {
                    continue;
                }
                if let Err(error) = stonetread_core::limits::check_stored_tool_name(&name) {
                    return Err(Cut::Failed(error.message().to_owned()));
                }
                open.close_reasoning(live, false);
                open.close_text(live, false);
                open.close_call(live);
                // The framework makes its own key: providers repeat theirs (storage.md "키").
                let key = ToolCallId::generate();
                port.emit(RunEvent::ToolCallStarted {
                    call: key.clone(),
                    name: name.clone(),
                    parent: Some(open.text_id.clone()),
                });
                // Pieces that came before the start are its own.
                let arguments = open.early.remove(&index).unwrap_or_default();
                // Many small fragments can form a single oversized event after JSON escaping.
                let mut rest = arguments.as_str();
                while !rest.is_empty() {
                    let (piece, tail) =
                        rest.split_at(rest.floor_char_boundary(MAX_MERGED_DELTA_BYTES));
                    port.emit(RunEvent::ToolCallArgs {
                        call: key.clone(),
                        delta: piece.to_owned(),
                    });
                    rest = tail;
                }
                open.calls.push(Streamed {
                    key,
                    name,
                    arguments,
                });
                open.by_index.insert(index, open.calls.len() - 1);
                open.current_call = Some(open.calls.len() - 1);
            }
            ModelEvent::ToolCallArgs { index, delta } => {
                // Pieces go to the call with that index, matched by value, not position; only the open call's are streamed.
                match open.by_index.get(&index).copied() {
                    Some(position) => {
                        let call = &mut open.calls[position];
                        call.arguments.push_str(&delta);
                        if open.current_call == Some(position) {
                            port.emit(RunEvent::ToolCallArgs {
                                call: call.key.clone(),
                                delta,
                            });
                        }
                    }
                    None => open.early.entry(index).or_default().push_str(&delta),
                }
            }
            ModelEvent::Usage(reported) => open.reported_usage = Some(reported),
            ModelEvent::Finish(reason) => finish = Some(reason),
        }
    }
    let Some(finish) = finish else {
        return Err(Cut::Failed(
            "the model's response ended before it finished".to_owned(),
        ));
    };
    if matches!(finish, FinishReason::Length | FinishReason::ContentFilter) {
        let reason = if finish == FinishReason::Length {
            "length"
        } else {
            "content_filter"
        };
        return Err(Cut::Incomplete { reason });
    }
    if !open.files.is_empty() && (!open.calls.is_empty() || finish != FinishReason::Stop) {
        return Err(Cut::Failed("a file output requires a final answer".into()));
    }
    if !open.early.is_empty() {
        tracing::warn!(
            calls = open.early.len(),
            "the model sent arguments for a tool call it never started; they are dropped"
        );
    }
    Ok(finish)
}

/// The usage of a response the provider did not report: the token count of the request for
/// the input and of the text produced for the output.
fn estimate(request: &ModelRequest, open: &Open, tokenizer: &crate::TokenCounter) -> Usage {
    let content = std::iter::once(open.text.as_str())
        .chain(
            open.calls
                .iter()
                .flat_map(|call| [call.name.as_str(), call.arguments.as_str()]),
        )
        // A stream can stop before the name arrives. Started calls have already
        // consumed their buffered arguments, so only unclaimed pieces remain.
        .chain(open.early.values().map(String::as_str));
    tokenizer.usage(
        open.input_estimate
            .unwrap_or_else(|| token_count(request, tokenizer)),
        content,
        open.reasoning.iter().map(|(_, text)| text.as_str()),
    )
}

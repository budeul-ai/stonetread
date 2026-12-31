//! `ScriptedProvider`: a model that answers each request with the next reply of a script, for
//! tests (overview.md "모델 제공자"; api.md "테스트용"; examples/testing.md "정해 둔 대로 답하는 모델").
//!
//! Replies come from a default script that `then_*` fills, or from a script of one model
//! (`.script(model, ..)`), which only requests for that model take. A request whose script is
//! empty is a model error naming the model: the test called the model more than it planned.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use stonetread_core::model::{
    ChatMessage, FinishReason, ModelError, ModelEvent, ModelProvider, ModelRequest, ModelSpec,
    ModelStream, ModelToolContext, Usage,
};
use stonetread_core::{ContentPart, FileRef};
use tokio::sync::watch;

/// A model provider that answers each request with the next reply of a script. Cheap to clone:
/// the engine gets one clone and the test keeps another to read what the model was sent.
#[derive(Clone, Default)]
pub struct ScriptedProvider {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    default: VecDeque<Reply>,
    scripts: HashMap<String, VecDeque<Reply>>,
    spec: Option<ModelSpec>,
    requests: Vec<ScriptedRequest>,
    /// Requests that found their script empty.
    overdrawn: usize,
    /// Replies taken from each script so far: the default script under `None`.
    taken: HashMap<Option<String>, usize>,
    /// What `assert_done` reports besides the counts: each request on an empty script, and
    /// each scripted call of a tool its request did not offer.
    faults: Vec<String>,
}

impl std::fmt::Debug for ScriptedProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedProvider")
            .field("remaining", &self.remaining())
            .finish_non_exhaustive()
    }
}

impl ScriptedProvider {
    /// A provider with an empty script.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Nothing panics while the lock is held.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next reply of the default script is this text.
    #[must_use]
    pub fn then_text(self, text: impl Into<String>) -> Self {
        self.then(Reply::text(text))
    }

    /// The next reply consists of one file already saved by the test host.
    #[must_use]
    pub fn then_file(self, file: FileRef) -> Self {
        self.then(Reply::file(file))
    }

    /// The next reply of the default script is a call of this tool.
    #[must_use]
    pub fn then_call(self, name: impl Into<String>, arguments: serde_json::Value) -> Self {
        self.then(Reply::call(name, arguments))
    }

    /// The next reply of the default script.
    #[must_use]
    pub fn then(self, reply: Reply) -> Self {
        self.state().default.push_back(reply);
        self
    }

    /// A script of its own for one model: requests whose `ModelRequest::model` is `model` (an
    /// agent whose model is `"scripted:{model}"`) take their replies from these, in order, and
    /// never from the default script. Called again for the same model, it appends.
    #[must_use]
    pub fn script(
        self,
        model: impl Into<String>,
        replies: impl IntoIterator<Item = Reply>,
    ) -> Self {
        self.state()
            .scripts
            .entry(model.into())
            .or_default()
            .extend(replies);
        self
    }

    /// What `model_spec` returns for every model.
    #[must_use]
    pub fn spec(self, spec: ModelSpec) -> Self {
        self.state().spec = Some(spec);
        self
    }

    /// Appends `reply` to the default script, by reference: for a test that adds a reply after
    /// the engine is built. Every clone shares the state, so the engine's clone takes it.
    pub fn queue(&self, reply: Reply) {
        self.state().default.push_back(reply);
    }

    /// Appends `reply` to `model`'s own script, by reference, as `script` does.
    pub fn queue_for(&self, model: &str, reply: Reply) {
        self.state()
            .scripts
            .entry(model.to_owned())
            .or_default()
            .push_back(reply);
    }

    /// How many requests found their script empty. Each was answered with a
    /// `ModelError::Config` naming the model, which the engine sees as a failed model call. A
    /// test harness asserts 0, so a test fails when the engine asked the model once too often.
    #[must_use]
    pub fn overdrawn(&self) -> usize {
        self.state().overdrawn
    }

    /// Every request received, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<ScriptedRequest> {
        self.state().requests.clone()
    }

    /// The requests for one model, in order.
    #[must_use]
    pub fn requests_for(&self, model: &str) -> Vec<ScriptedRequest> {
        self.state()
            .requests
            .iter()
            .filter(|request| request.request.model == model)
            .cloned()
            .collect()
    }

    /// Replies not yet taken, in every script.
    #[must_use]
    pub fn remaining(&self) -> usize {
        let state = self.state();
        state.default.len() + state.scripts.values().map(VecDeque::len).sum::<usize>()
    }

    /// The next reply for `request`, or the error of an exhausted script.
    fn next_reply(
        &self,
        request: &ModelRequest,
        parts: BTreeMap<usize, Vec<ContentPart>>,
    ) -> Result<Reply, ModelError> {
        let mut state = self.state();
        state.requests.push(ScriptedRequest {
            request: request.clone(),
            parts,
        });
        let key = state
            .scripts
            .contains_key(&request.model)
            .then(|| request.model.clone());
        let reply = match &key {
            Some(model) => state.scripts.get_mut(model).and_then(VecDeque::pop_front),
            None => state.default.pop_front(),
        };
        let taken = state.taken.entry(key).or_default();
        let Some(reply) = reply else {
            let had = *taken;
            state.overdrawn += 1;
            let message = format!(
                "the scripted model `{}` was asked for reply {}, but its script has {had}",
                request.model,
                had + 1
            );
            state.faults.push(message.clone());
            return Err(ModelError::Other(message));
        };
        *taken += 1;
        let number = *taken;
        if !reply.allow_unoffered {
            for part in &reply.parts {
                if let Part::Call { name, .. } = part
                    && !request.tools.iter().any(|tool| &tool.name == name)
                {
                    state.faults.push(format!(
                        "reply {number} for `{}` calls `{name}`, which its request did not offer",
                        request.model
                    ));
                }
            }
        }
        Ok(reply)
    }

    /// Panics with one message unless every reply was taken, no request found its script
    /// empty, and no scripted call named a tool its request did not offer (unless that reply
    /// is `Reply::allow_unoffered`). A test harness calls it at the end of every test.
    ///
    /// # Panics
    ///
    /// As said: with the message of [`check_done`](Self::check_done)'s `Err`.
    pub fn assert_done(&self) {
        if let Err(message) = self.check_done() {
            panic!("{message}");
        }
    }

    /// What [`assert_done`](Self::assert_done) checks, without panicking: `Err` with the same
    /// message ("the scripted model was not used as scripted:" and the list of what went wrong),
    /// for a caller that reports it in its own way (the Python binding raises it).
    pub fn check_done(&self) -> Result<(), String> {
        let state = self.state();
        let mut wrong = state.faults.clone();
        if !state.default.is_empty() {
            wrong.push(format!(
                "{} replies of the default script were not taken",
                state.default.len()
            ));
        }
        let mut models: Vec<_> = state
            .scripts
            .iter()
            .filter(|(_, script)| !script.is_empty())
            .collect();
        models.sort_by_key(|(model, _)| (*model).clone());
        for (model, script) in models {
            wrong.push(format!(
                "{} replies of the script of `{model}` were not taken",
                script.len()
            ));
        }
        if wrong.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "the scripted model was not used as scripted:\n- {}",
                wrong.join("\n- ")
            ))
        }
    }
}

impl ModelProvider for ScriptedProvider {
    fn supports_files(&self, _: &str) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "scripted"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.stream_with_tools(request, ModelToolContext::new())
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            crate::files::validate_inputs(&request, &context)?;
            for part in context.parts.values().flatten() {
                if let ContentPart::File(file) = part {
                    context.read_file(file).await?;
                }
            }
            let reply = self.next_reply(&request, context.parts)?;
            if let Some(error) = reply.failure.clone() {
                return Err(error);
            }
            Ok(reply.into_stream(&request))
        })
    }

    fn model_spec(&self, _model: &str) -> Option<ModelSpec> {
        self.state().spec.clone()
    }
}

/// One model request as the provider received it.
#[derive(Debug, Clone)]
pub struct ScriptedRequest {
    /// The request.
    pub request: ModelRequest,
    /// Ordered content selected for each position in `request.messages`,
    /// including leading system messages. Contains references only.
    pub parts: BTreeMap<usize, Vec<ContentPart>>,
}

impl ScriptedRequest {
    /// The system messages' text, joined by blank lines.
    #[must_use]
    pub fn instructions(&self) -> String {
        self.request.instructions()
    }

    /// The messages after the system messages.
    #[must_use]
    pub fn messages(&self) -> &[ChatMessage] {
        self.request.messages()
    }

    /// The names of the tools offered.
    #[must_use]
    pub fn tool_names(&self) -> Vec<&str> {
        self.request
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect()
    }
}

#[derive(Debug, Clone)]
enum Part {
    Text(String),
    File(FileRef),
    Call { name: String, arguments: String },
}

/// One scripted response.
#[derive(Debug, Clone)]
pub struct Reply {
    reasoning: Option<String>,
    parts: Vec<Part>,
    pieces: Option<usize>,
    usage: Option<Usage>,
    without_usage: bool,
    finish_reason: Option<FinishReason>,
    pause: Option<(usize, Pause)>,
    failure: Option<ModelError>,
    fails_after: Option<(usize, ModelError)>,
    ends_early: Option<usize>,
    /// The reply may call a tool its request does not offer (`assert_done` lets it pass).
    allow_unoffered: bool,
}

impl Reply {
    fn of(parts: Vec<Part>) -> Self {
        Self {
            reasoning: None,
            parts,
            pieces: None,
            usage: None,
            without_usage: false,
            finish_reason: None,
            pause: None,
            failure: None,
            fails_after: None,
            ends_early: None,
            allow_unoffered: false,
        }
    }

    /// This reply calls a tool its request may not offer, on purpose (a test of what the
    /// engine does with an unknown tool): `assert_done` does not count it.
    #[must_use]
    pub fn allow_unoffered(mut self) -> Self {
        self.allow_unoffered = true;
        self
    }

    /// A text answer.
    pub fn text(text: impl Into<String>) -> Self {
        Self::of(vec![Part::Text(text.into())])
    }

    /// A file-only answer using a previously saved reference.
    #[must_use]
    pub fn file(file: FileRef) -> Self {
        Self::of(vec![Part::File(file)])
    }

    /// Append a previously saved file at this position in the answer.
    #[must_use]
    pub fn and_file(mut self, file: FileRef) -> Self {
        self.parts.push(Part::File(file));
        self
    }

    /// A call of this tool with these arguments, written as compact JSON.
    // By value, as testing.md writes it: `Reply::call("send_mail", json!({..}))`.
    #[allow(clippy::needless_pass_by_value)]
    pub fn call(name: impl Into<String>, arguments: serde_json::Value) -> Self {
        Self::call_raw(name, arguments.to_string())
    }

    /// A call whose arguments are written exactly as given (invalid JSON for the tests that
    /// need it).
    pub fn call_raw(name: impl Into<String>, arguments: impl Into<String>) -> Self {
        Self::of(vec![Part::Call {
            name: name.into(),
            arguments: arguments.into(),
        }])
    }

    /// Another call after what the reply has.
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn and_call(mut self, name: impl Into<String>, arguments: serde_json::Value) -> Self {
        self.parts.push(Part::Call {
            name: name.into(),
            arguments: arguments.to_string(),
        });
        self
    }

    /// Text after what the reply has.
    #[must_use]
    pub fn and_text(mut self, text: impl Into<String>) -> Self {
        self.parts.push(Part::Text(text.into()));
        self
    }

    /// Thinking, streamed before the rest.
    #[must_use]
    pub fn reasoning(mut self, text: impl Into<String>) -> Self {
        self.reasoning = Some(text.into());
        self
    }

    /// Text and reasoning come in pieces of this many characters.
    #[must_use]
    pub fn in_pieces(mut self, chars: usize) -> Self {
        self.pieces = Some(chars.max(1));
        self
    }

    /// The usage reported. Default: input and output by their rough size.
    #[must_use]
    pub fn usage(mut self, usage: Usage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Overrides the finish reason for a response, including a provider's partial answers.
    #[must_use]
    pub fn finish_reason(mut self, reason: FinishReason) -> Self {
        self.finish_reason = Some(reason);
        self
    }

    /// No usage is reported (the engine must estimate).
    #[must_use]
    pub fn without_usage(mut self) -> Self {
        self.without_usage = true;
        self
    }

    /// The stream stops after `events` events until the pause is released.
    #[must_use]
    pub fn pause_after(mut self, events: usize, pause: Pause) -> Self {
        self.pause = Some((events, pause));
        self
    }

    /// `stream()` itself returns the error.
    #[must_use]
    pub fn fails(error: ModelError) -> Self {
        let mut reply = Self::of(Vec::new());
        reply.failure = Some(error);
        reply
    }

    /// The stream yields the error after `events` events.
    #[must_use]
    pub fn fails_after(mut self, events: usize, error: ModelError) -> Self {
        self.fails_after = Some((events, error));
        self
    }

    /// The stream ends after `events` events, without `Finish`.
    #[must_use]
    pub fn ends_early(mut self, events: usize) -> Self {
        self.ends_early = Some(events);
        self
    }

    /// The events of the reply, in order, ending with `Usage` (unless `without_usage`) and
    /// `Finish`.
    fn events(&self, request: &ModelRequest) -> Vec<ModelEvent> {
        let split = |text: &str| -> Vec<String> {
            match self.pieces {
                None => vec![text.to_owned()],
                Some(size) => text
                    .chars()
                    .collect::<Vec<_>>()
                    .chunks(size)
                    .map(|chunk| chunk.iter().collect())
                    .collect(),
            }
        };
        let mut events = Vec::new();
        let mut output_chars = 0usize;
        if let Some(reasoning) = &self.reasoning {
            output_chars += reasoning.chars().count();
            events.extend(split(reasoning).into_iter().map(ModelEvent::Reasoning));
        }
        let mut calls = 0u32;
        for part in &self.parts {
            match part {
                Part::File(file) => events.push(ModelEvent::File(file.clone())),
                Part::Text(text) => {
                    output_chars += text.chars().count();
                    events.extend(split(text).into_iter().map(ModelEvent::Text));
                }
                Part::Call { name, arguments } => {
                    output_chars += name.chars().count() + arguments.chars().count();
                    // The provider's ids repeat in every reply, as some providers' do: the
                    // framework must not use them (storage.md "키").
                    events.push(ModelEvent::ToolCallStart {
                        index: calls,
                        id: format!("call_{calls}"),
                        name: name.clone(),
                    });
                    events.push(ModelEvent::ToolCallArgs {
                        index: calls,
                        delta: arguments.clone(),
                    });
                    calls += 1;
                }
            }
        }
        if !self.without_usage {
            let rough = |chars: usize| u64::try_from(chars.div_ceil(4)).unwrap_or(u64::MAX);
            let input: usize = request.messages.iter().map(ChatMessage::text_len).sum();
            events.push(ModelEvent::Usage(self.usage.unwrap_or(Usage::new(
                rough(input).max(1),
                rough(output_chars).max(1),
            ))));
        }
        events.push(ModelEvent::Finish(self.finish_reason.clone().unwrap_or(
            if calls > 0 {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            },
        )));
        events
    }

    fn into_stream(self, request: &ModelRequest) -> ModelStream {
        let events = self.events(request);
        let Self {
            pause,
            fails_after,
            ends_early,
            ..
        } = self;
        Box::pin(async_stream::stream! {
            for (sent, event) in events.into_iter().enumerate() {
                if let Some((after, pause)) = &pause
                    && *after == sent
                {
                    pause.wait().await;
                }
                if let Some((after, error)) = &fails_after
                    && *after == sent
                {
                    yield Err(error.clone());
                    return;
                }
                if ends_early == Some(sent) {
                    return;
                }
                yield Ok(event);
            }
        })
    }
}

/// A point a scripted stream waits at, until the test releases it.
#[derive(Clone)]
pub struct Pause {
    entered: watch::Sender<bool>,
    released: watch::Sender<bool>,
}

impl Default for Pause {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Pause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pause")
            .field("entered", &*self.entered.borrow())
            .field("released", &*self.released.borrow())
            .finish()
    }
}

impl Pause {
    /// A pause nothing waits at yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entered: watch::Sender::new(false),
            released: watch::Sender::new(false),
        }
    }

    /// Resolves once the stream waits here (or has waited).
    pub async fn entered(&self) {
        let mut entered = self.entered.subscribe();
        // The sender lives as long as `self`.
        let _ = entered.wait_for(|entered| *entered).await;
    }

    /// Lets the stream go on.
    pub fn release(&self) {
        self.released.send_replace(true);
    }

    async fn wait(&self) {
        self.entered.send_replace(true);
        let mut released = self.released.subscribe();
        let _ = released.wait_for(|released| *released).await;
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use serde_json::json;

    use super::*;

    fn request(model: &str) -> ModelRequest {
        ModelRequest::new(
            model,
            [ChatMessage::system("be brief"), ChatMessage::user("hi")],
        )
    }

    async fn events(
        provider: &ScriptedProvider,
        model: &str,
    ) -> Vec<Result<ModelEvent, ModelError>> {
        match provider.stream(request(model)).await {
            Ok(stream) => stream.collect().await,
            Err(error) => vec![Err(error)],
        }
    }

    #[tokio::test]
    async fn check_done_gives_the_message_assert_done_panics_with() {
        let done = ScriptedProvider::new().then_text("ok");
        events(&done, "m").await;
        assert_eq!(done.check_done(), Ok(()));

        let wrong = ScriptedProvider::new().then_text("left");
        let message = wrong.check_done().unwrap_err();
        assert_eq!(
            message,
            "the scripted model was not used as scripted:\n- 1 replies of the default script were not taken"
        );
        let panicked = std::panic::catch_unwind(|| wrong.assert_done()).unwrap_err();
        assert_eq!(panicked.downcast_ref::<String>(), Some(&message));
    }

    #[tokio::test]
    async fn assert_done_lists_what_went_wrong() {
        // All taken, nothing overdrawn, every call offered: done.
        let done = ScriptedProvider::new().then_text("ok");
        events(&done, "m").await;
        done.assert_done();

        // A reply left over, a request on an empty script, and a call of a tool not offered.
        let wrong = ScriptedProvider::new()
            .then_call("nope", json!({}))
            .script("w", [Reply::text("left")]);
        events(&wrong, "m").await;
        let exhausted = events(&wrong, "m").await;
        match &exhausted[..] {
            [Err(ModelError::Other(message))] => assert_eq!(
                message,
                "the scripted model `m` was asked for reply 2, but its script has 1"
            ),
            other => panic!("{other:?}"),
        }
        let panicked = std::panic::catch_unwind(|| wrong.assert_done()).unwrap_err();
        let message = panicked.downcast_ref::<String>().unwrap();
        for part in [
            "was asked for reply 2, but its script has 1",
            "reply 1 for `m` calls `nope`, which its request did not offer",
            "1 replies of the script of `w` were not taken",
        ] {
            assert!(message.contains(part), "{message}");
        }

        // A call of a tool not offered, on purpose.
        let allowed =
            ScriptedProvider::new().then(Reply::call("nope", json!({})).allow_unoffered());
        events(&allowed, "m").await;
        allowed.assert_done();
    }

    #[tokio::test]
    async fn replies_come_in_order_and_an_empty_script_is_a_model_error() {
        let provider = ScriptedProvider::new()
            .then_text("one")
            .then_call("search", json!({"q": "x"}));
        let first = events(&provider, "scripted").await;
        assert_eq!(first[0], Ok(ModelEvent::Text("one".into())));
        assert_eq!(
            first.last(),
            Some(&Ok(ModelEvent::Finish(FinishReason::Stop)))
        );
        let second = events(&provider, "scripted").await;
        assert_eq!(
            second[0],
            Ok(ModelEvent::ToolCallStart {
                index: 0,
                id: "call_0".into(),
                name: "search".into()
            })
        );
        assert_eq!(
            second[1],
            Ok(ModelEvent::ToolCallArgs {
                index: 0,
                delta: r#"{"q":"x"}"#.into()
            })
        );
        let third = events(&provider, "scripted").await;
        let Err(error) = &third[0] else {
            panic!("an error")
        };
        assert!(error.to_string().contains("`scripted`"));
        assert_eq!(provider.requests().len(), 3);
        assert_eq!(provider.requests()[0].instructions(), "be brief");
        assert_eq!(provider.requests()[0].messages().len(), 1);
    }

    #[tokio::test]
    async fn a_models_own_script_is_taken_only_by_its_requests() {
        let provider = ScriptedProvider::new()
            .then_text("default")
            .script("writer", [Reply::text("w1"), Reply::text("w2")]);
        assert_eq!(
            events(&provider, "writer").await[0],
            Ok(ModelEvent::Text("w1".into()))
        );
        assert_eq!(
            events(&provider, "other").await[0],
            Ok(ModelEvent::Text("default".into()))
        );
        assert_eq!(provider.remaining(), 1);
        assert_eq!(
            events(&provider, "writer").await[0],
            Ok(ModelEvent::Text("w2".into()))
        );
        assert_eq!(provider.remaining(), 0);
        assert!(events(&provider, "writer").await[0].is_err());
        assert_eq!(provider.requests_for("writer").len(), 3);
    }

    #[tokio::test]
    async fn a_reply_queued_after_a_clone_was_handed_out_is_the_next_one_taken() {
        let provider = ScriptedProvider::new().then_text("built");
        let engine_clone = provider.clone();
        provider.queue(Reply::text("queued"));
        assert_eq!(
            events(&engine_clone, "scripted").await[0],
            Ok(ModelEvent::Text("built".into()))
        );
        assert_eq!(
            events(&engine_clone, "scripted").await[0],
            Ok(ModelEvent::Text("queued".into()))
        );
        assert_eq!(provider.remaining(), 0);
    }

    #[tokio::test]
    async fn queue_for_reaches_only_its_model() {
        let provider = ScriptedProvider::new().then_text("default");
        provider.queue_for("writer", Reply::text("w1"));
        assert_eq!(
            events(&provider, "other").await[0],
            Ok(ModelEvent::Text("default".into()))
        );
        assert_eq!(
            events(&provider, "writer").await[0],
            Ok(ModelEvent::Text("w1".into()))
        );
        assert!(events(&provider, "writer").await[0].is_err());
    }

    #[tokio::test]
    async fn overdrawn_counts_requests_that_found_their_script_empty() {
        let provider = ScriptedProvider::new().then_text("one");
        events(&provider, "scripted").await;
        assert_eq!(provider.overdrawn(), 0);
        assert!(events(&provider, "scripted").await[0].is_err());
        assert_eq!(provider.overdrawn(), 1);
        provider.queue(Reply::text("two"));
        events(&provider, "scripted").await;
        assert_eq!(provider.overdrawn(), 1);
    }

    #[tokio::test]
    async fn provider_ids_repeat_in_every_reply() {
        let provider = ScriptedProvider::new()
            .then(Reply::call("a", json!({})).and_call("b", json!({})))
            .then_call("c", json!({}));
        let first = events(&provider, "scripted").await;
        let second = events(&provider, "scripted").await;
        let ids = |events: &[Result<ModelEvent, ModelError>]| -> Vec<String> {
            events
                .iter()
                .filter_map(|event| match event {
                    Ok(ModelEvent::ToolCallStart { id, .. }) => Some(id.clone()),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(ids(&first), ["call_0", "call_1"]);
        assert_eq!(ids(&second), ["call_0"]);
    }

    #[tokio::test]
    async fn pieces_reasoning_usage_and_endings() {
        let provider = ScriptedProvider::new()
            .then(
                Reply::text("abcdef")
                    .reasoning("hm")
                    .in_pieces(4)
                    .without_usage(),
            )
            .then(Reply::text("abc").fails_after(1, ModelError::Transport("gone".into())))
            .then(Reply::text("abc").ends_early(1))
            .then(Reply::fails(ModelError::Transport("down".into())));
        let first: Vec<_> = events(&provider, "scripted")
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            first,
            [
                ModelEvent::Reasoning("hm".into()),
                ModelEvent::Text("abcd".into()),
                ModelEvent::Text("ef".into()),
                ModelEvent::Finish(FinishReason::Stop),
            ]
        );
        let second = events(&provider, "scripted").await;
        assert_eq!(second.len(), 2);
        assert_eq!(second[1], Err(ModelError::Transport("gone".into())));
        let third = events(&provider, "scripted").await;
        assert_eq!(third, [Ok(ModelEvent::Text("abc".into()))]);
        assert_eq!(
            events(&provider, "scripted").await,
            [Err(ModelError::Transport("down".into()))]
        );
    }

    #[tokio::test]
    async fn a_paused_stream_waits_until_released() {
        let pause = Pause::new();
        let provider = ScriptedProvider::new()
            .then(Reply::text("ab").in_pieces(1).pause_after(1, pause.clone()));
        let mut stream = provider.stream(request("scripted")).await.unwrap();
        assert_eq!(stream.next().await, Some(Ok(ModelEvent::Text("a".into()))));
        let rest = tokio::spawn(async move { stream.collect::<Vec<_>>().await });
        pause.entered().await;
        assert!(!rest.is_finished());
        pause.release();
        let rest = rest.await.unwrap();
        assert_eq!(rest[0], Ok(ModelEvent::Text("b".into())));
    }
}

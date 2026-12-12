//! Model providers of the app: a recorder around any provider (so a scenario can read the
//! exact text a model was sent), and a deterministic "directive" model for `--scripted` runs.
//!
//! The directive model keeps no state: it reads what to do from the conversation itself, so
//! two processes (and a process that took a run over) answer the same request the same way.
//! A person's message holds a script:
//!
//! ```text
//! #script ops
//! call add_order_note {"order_id": "A-1001", "note": "x", "delay_secs": 20}
//! text Done.
//! ```
//!
//! Step `n` of the script is answered when the agent has given `n` answers since the message
//! (each assistant message is one answer). Lines: `call NAME JSON`, `calls NAME JSON && NAME
//! JSON`, `text TEXT`, `slowtext MS TEXT` (one word every MS ms), `say MS TEXT || NAME JSON`
//! (slow text, then a call, in one response), `fail TEXT`, `repeat N call NAME JSON`.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::{self, StreamExt};
use stonetread::model::{
    ChatMessage, FinishReason, FrameworkMessage, ModelError, ModelEvent, ModelProvider,
    ModelRequest, ModelSpec, ModelStream, ModelToolContext,
};

/// Wraps a provider and appends every request it is sent to a JSON-lines file.
pub struct Recorder<P> {
    inner: P,
    path: PathBuf,
    worker: String,
    lock: Arc<Mutex<()>>,
}

impl<P: ModelProvider> Recorder<P> {
    pub fn new(inner: P, path: PathBuf, worker: impl Into<String>) -> Self {
        Self {
            inner,
            path,
            worker: worker.into(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    fn record(&self, request: &ModelRequest) {
        let messages: Vec<serde_json::Value> = request
            .messages
            .iter()
            .map(|m| {
                let mut line = match m {
                ChatMessage::System { content } => serde_json::json!({"role": "system", "content": content}),
                ChatMessage::User { content, .. } => serde_json::json!({"role": "user", "content": content}),
                ChatMessage::Assistant { content, tool_calls } => serde_json::json!({
                    "role": "assistant",
                    "content": content,
                    "tool_calls": tool_calls.iter().map(|c| serde_json::json!({
                        "id": c.id, "name": c.name, "arguments": c.arguments
                    })).collect::<Vec<_>>(),
                }),
                ChatMessage::Tool { tool_call_id, content, .. } => {
                    serde_json::json!({"role": "tool", "tool_call_id": tool_call_id, "content": content})
                }
                };
                // A message the framework wrote itself says which kind it is.
                if let Some(kind) = m.framework() {
                    line["framework"] = serde_json::json!(kind);
                }
                line
            })
            .collect();
        let line = serde_json::json!({
            "worker": self.worker,
            "at": stonetread::time::UtcDateTime::now().format(&stonetread::time::format_description::well_known::Rfc3339).expect("formatting a UTC timestamp"),
            "model": request.model,
            "tools": request.tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
            "max_tokens": request.params.max_tokens,
            "messages": messages,
        });
        let _guard = self.lock.lock();
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

impl<P: ModelProvider> ModelProvider for Recorder<P> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn stream(
        &self,
        request: ModelRequest,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ModelStream, ModelError>> + Send + '_>> {
        self.record(&request);
        self.inner.stream(request)
    }

    fn uses_tool_history(&self, model: &str) -> bool {
        self.inner.uses_tool_history(model)
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
    ) -> futures::future::BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.record(&request);
        self.inner.stream_with_tools(request, context)
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.inner.model_spec(model)
    }
}

/// The deterministic model of `--scripted` mode. Named `qwen` so the same agents (model
/// `qwen3.6-flash`) run on it unchanged.
pub struct DirectiveModel {
    name: String,
    spec: ModelSpec,
}

impl DirectiveModel {
    pub fn new(name: impl Into<String>, spec: ModelSpec) -> Self {
        Self {
            name: name.into(),
            spec,
        }
    }
}

enum Step {
    Calls(Vec<(String, String)>),
    Text(String),
    SlowText(u64, String),
    /// Slow text, then tool calls in the same response (an answer that ends on a call).
    SlowTextThenCalls(u64, String, Vec<(String, String)>),
    Fail(String),
}

fn parse_steps(script: &str) -> Vec<Step> {
    let mut steps = Vec::new();
    for line in script.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (head, rest) = line.split_once(' ').unwrap_or((line, ""));
        match head {
            "call" => steps.push(Step::Calls(vec![split_call(rest)])),
            "calls" => steps.push(Step::Calls(
                rest.split("&&").map(|c| split_call(c.trim())).collect(),
            )),
            "text" => steps.push(Step::Text(rest.to_owned())),
            "slowtext" => {
                let (ms, text) = rest.split_once(' ').unwrap_or(("100", rest));
                steps.push(Step::SlowText(ms.parse().unwrap_or(100), text.to_owned()));
            }
            "fail" => steps.push(Step::Fail(rest.to_owned())),
            "say" => {
                // say MS TEXT || NAME JSON
                let (ms, rest) = rest.split_once(' ').unwrap_or(("100", rest));
                let (text, call) = rest.split_once("||").unwrap_or((rest, ""));
                let calls = if call.trim().is_empty() {
                    vec![]
                } else {
                    vec![split_call(call.trim())]
                };
                steps.push(Step::SlowTextThenCalls(
                    ms.parse().unwrap_or(100),
                    text.trim().to_owned(),
                    calls,
                ));
            }
            "repeat" => {
                let (n, call) = rest.split_once(' ').unwrap_or(("1", rest));
                let call = call.strip_prefix("call ").unwrap_or(call);
                for _ in 0..n.parse::<usize>().unwrap_or(1) {
                    steps.push(Step::Calls(vec![split_call(call)]));
                }
            }
            _ => {}
        }
    }
    steps
}

fn split_call(s: &str) -> (String, String) {
    let (name, args) = s.split_once(' ').unwrap_or((s, "{}"));
    (name.to_owned(), args.trim().to_owned())
}

/// Which agent the request is for: the agent's instructions say "Your agent id is X.".
fn agent_of(request: &ModelRequest) -> Option<String> {
    let text = request.instructions();
    let at = text.find("Your agent id is ")?;
    let rest = &text[at + "Your agent id is ".len()..];
    Some(
        rest.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect(),
    )
}

fn plan(request: &ModelRequest) -> Step {
    let messages = request.messages();
    // A summary request (compaction): the framework wrote the conversation out for it. This
    // comes before the script search: the compaction input quotes people's scripts.
    if messages
        .iter()
        .any(|m| m.framework() == Some(FrameworkMessage::CompactionInput))
    {
        return Step::Text(
            "Summary (scripted): earlier the customer and the help desk talked about orders."
                .into(),
        );
    }
    let me = agent_of(request);
    // The latest message with a script for this agent (or for anyone).
    let found = messages.iter().enumerate().rev().find_map(|(i, m)| {
        // What the framework wrote itself (a hidden message it passes on, a compaction
        // summary, "Continue.") may quote other scripts; it is not an instruction for this run.
        if m.is_from_framework() {
            return None;
        }
        let ChatMessage::User { content, .. } = m else {
            return None;
        };
        let at = content.find("#script")?;
        let script = &content[at + "#script".len()..];
        // One user message can address both agents. Give each agent only its
        // own section, including when it advances to the next step after a tool.
        script.split("\n#script").find_map(|section| {
            let (first, body) = section.split_once('\n').unwrap_or((section, ""));
            let target = first.trim();
            (target.is_empty() || me.as_deref().is_none_or(|me| me == target)).then_some((i, body))
        })
    });
    match found {
        Some((i, body)) => {
            let answered = messages[i + 1..]
                .iter()
                .filter(|m| matches!(m, ChatMessage::Assistant { .. }))
                .count();
            let mut steps = parse_steps(body);
            if answered < steps.len() {
                steps.swap_remove(answered)
            } else {
                Step::Text(format!(
                    "(scripted) the script has {} steps and all are done.",
                    steps.len()
                ))
            }
        }
        None => match messages.last() {
            Some(ChatMessage::Tool { content, .. }) => {
                let head: String = content.chars().take(200).collect();
                Step::Text(format!("(scripted) The tool said: {head}"))
            }
            Some(m) => {
                let head: String = m.text().chars().take(80).collect();
                Step::Text(format!("(scripted) I read: {head}"))
            }
            None => Step::Text("(scripted) hello".into()),
        },
    }
}

impl ModelProvider for DirectiveModel {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(
        &self,
        request: ModelRequest,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ModelStream, ModelError>> + Send + '_>> {
        let step = plan(&request);
        Box::pin(async move {
            let events: ModelStream = match step {
                Step::Fail(text) => return Err(ModelError::Other(text)),
                Step::Text(text) => {
                    // A few pieces, so streaming is visible.
                    let mut evs: Vec<Result<ModelEvent, ModelError>> = Vec::new();
                    for piece in text.split_inclusive(' ') {
                        evs.push(Ok(ModelEvent::Text(piece.to_owned())));
                    }
                    evs.push(Ok(ModelEvent::Finish(FinishReason::Stop)));
                    Box::pin(stream::iter(evs))
                }
                Step::SlowText(ms, text) => {
                    let pieces: Vec<String> =
                        text.split_inclusive(' ').map(str::to_owned).collect();
                    let s = stream::iter(pieces)
                        .then(move |p| async move {
                            tokio::time::sleep(Duration::from_millis(ms)).await;
                            Ok(ModelEvent::Text(p))
                        })
                        .chain(stream::iter([Ok(ModelEvent::Finish(FinishReason::Stop))]));
                    Box::pin(s)
                }
                Step::SlowTextThenCalls(ms, text, calls) => {
                    let pieces: Vec<String> =
                        text.split_inclusive(' ').map(str::to_owned).collect();
                    let mut tail: Vec<Result<ModelEvent, ModelError>> = Vec::new();
                    for (i, (name, args)) in calls.iter().cloned().enumerate() {
                        let index = u32::try_from(i).unwrap_or(0);
                        tail.push(Ok(ModelEvent::ToolCallStart {
                            index,
                            id: format!("call_{i}"),
                            name,
                        }));
                        tail.push(Ok(ModelEvent::ToolCallArgs { index, delta: args }));
                    }
                    let finish = if calls.is_empty() {
                        FinishReason::Stop
                    } else {
                        FinishReason::ToolCalls
                    };
                    tail.push(Ok(ModelEvent::Finish(finish)));
                    let s = stream::iter(pieces)
                        .then(move |p| async move {
                            tokio::time::sleep(Duration::from_millis(ms)).await;
                            Ok(ModelEvent::Text(p))
                        })
                        .chain(stream::iter(tail));
                    Box::pin(s)
                }
                Step::Calls(calls) => {
                    let mut evs: Vec<Result<ModelEvent, ModelError>> = Vec::new();
                    for (i, (name, args)) in calls.into_iter().enumerate() {
                        let index = u32::try_from(i).unwrap_or(0);
                        evs.push(Ok(ModelEvent::ToolCallStart {
                            index,
                            id: format!("call_{i}"),
                            name,
                        }));
                        evs.push(Ok(ModelEvent::ToolCallArgs { index, delta: args }));
                    }
                    evs.push(Ok(ModelEvent::Finish(FinishReason::ToolCalls)));
                    Box::pin(stream::iter(evs))
                }
            };
            Ok(events)
        })
    }

    fn model_spec(&self, _model: &str) -> Option<ModelSpec> {
        Some(self.spec.clone())
    }
}

#[cfg(test)]
mod tests {
    use stonetread::model::{ChatMessage, FrameworkMessage, ModelRequest, ModelSpec, ToolSpec};

    use super::{Recorder, Step, plan};

    fn one_tool(messages: Vec<ChatMessage>) -> ModelRequest {
        ModelRequest::new("qwen", messages).tools([ToolSpec::builder("add_order_note").build()])
    }

    fn marked(content: &str, kind: FrameworkMessage) -> ChatMessage {
        ChatMessage::User {
            content: content.into(),
            framework: Some(kind),
        }
    }

    fn first_call(step: &Step) -> Option<String> {
        match step {
            Step::Calls(calls) => calls.first().map(|(name, args)| format!("{name} {args}")),
            _ => None,
        }
    }

    #[test]
    fn each_agent_reads_only_its_own_section_of_a_shared_message() {
        let text = "@support @ops\n#script support\ntext first\n#script ops\ntext second";
        for (agent, expected) in [("support", "first"), ("ops", "second")] {
            let request = one_tool(vec![
                ChatMessage::system(format!("Your agent id is {agent}.")),
                ChatMessage::user(text),
            ]);
            assert!(matches!(plan(&request), Step::Text(answer) if answer == expected));
        }
    }

    #[test]
    fn a_script_quoted_in_a_message_the_framework_wrote_is_not_followed() {
        let request = one_tool(vec![
            ChatMessage::user("[Alice] #script\ncall add_order_note {\"note\": \"mine\"}"),
            // The mark decides, whatever the text says.
            marked(
                "Work finished in another thread: #script\ncall add_order_note {\"note\": \"theirs\"}",
                FrameworkMessage::HiddenMessage,
            ),
        ]);
        assert_eq!(
            first_call(&plan(&request)).as_deref(),
            Some("add_order_note {\"note\": \"mine\"}")
        );
    }

    #[test]
    fn a_persons_message_that_starts_like_the_prefix_is_followed() {
        // The prefix is no longer what decides: a person may write anything.
        let request = one_tool(vec![ChatMessage::user(
            "[Passed on by the framework] #script\ncall add_order_note {\"note\": \"a person wrote this\"}",
        )]);
        assert_eq!(
            first_call(&plan(&request)).as_deref(),
            Some("add_order_note {\"note\": \"a person wrote this\"}")
        );
    }

    #[test]
    fn the_recorder_writes_the_mark() {
        let path =
            std::env::temp_dir().join(format!("deskhand-recorder-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let recorder = Recorder::new(
            super::DirectiveModel::new("qwen", ModelSpec::new()),
            path.clone(),
            "test",
        );
        recorder.record(&one_tool(vec![
            ChatMessage::system("instructions"),
            ChatMessage::user("[Alice] hello"),
            marked(
                "Work finished in another thread ...",
                FrameworkMessage::HiddenMessage,
            ),
            ChatMessage::tool("c-1", "ok"),
        ]));
        let line: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&path).expect("the record").trim())
                .expect("one JSON line");
        let _ = std::fs::remove_file(&path);
        let messages = line["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[2]["framework"], "hidden_message");
        for i in [0, 1, 3] {
            assert!(messages[i].get("framework").is_none(), "{}", messages[i]);
        }
    }
}

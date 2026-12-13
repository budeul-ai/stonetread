//! Tools for the agent loop's tests, built with `Tool::builder`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use stonetread_core::{Author, Question, Tool, ToolCallId, ToolError, ToolEvent};

use super::Hold;

/// An object schema with these string properties, all required.
pub fn schema(properties: &[&str]) -> Value {
    let props: serde_json::Map<String, Value> = properties
        .iter()
        .map(|name| ((*name).to_owned(), json!({ "type": "string" })))
        .collect();
    json!({ "type": "object", "properties": props, "required": properties })
}

/// How many times a tool ran, and, for the held tools, who each run read as its approver.
#[derive(Clone, Default, Debug)]
pub struct Counter(Arc<AtomicUsize>, Arc<Mutex<Vec<Option<String>>>>);

impl Counter {
    pub fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    /// The id of `cx.approved_by()` of each run of a held tool, in order.
    pub fn approvers(&self) -> Vec<Option<String>> {
        self.1.lock().unwrap().clone()
    }
}

/// Counts its calls and returns "ok".
pub fn counting(name: &str) -> (Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let tool = Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(schema(&[]))
        .function(move |_cx, _args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            async move { Ok::<_, ToolError>("ok") }
        });
    (tool, counter)
}

/// Returns this text.
pub fn answering(name: &str, text: &str) -> Tool {
    let text = text.to_owned();
    Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(schema(&[]))
        .function(move |_cx, _args| {
            let text = text.clone();
            async move { Ok::<_, ToolError>(text) }
        })
}

/// Enters the hold and waits for its release; on a stop it says it stopped.
pub fn held(name: &str, hold: &Hold) -> (Tool, Counter) {
    held_as(name, hold, false)
}

/// The same, but it does not see the stop.
pub fn stubborn(name: &str, hold: &Hold) -> (Tool, Counter) {
    held_as(name, hold, true)
}

fn held_as(name: &str, hold: &Hold, stubborn: bool) -> (Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let hold = hold.clone();
    let tool = Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(schema(&[]))
        .function(move |cx, _args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            seen.1
                .lock()
                .unwrap()
                .push(cx.approved_by().map(|by| by.id().to_owned()));
            let hold = hold.clone();
            async move {
                if stubborn {
                    hold.wait().await;
                    return Ok::<_, ToolError>("done".to_owned());
                }
                tokio::select! {
                    () = hold.wait() => Ok("done".to_owned()),
                    () = cx.cancelled() => Err(ToolError::stopped("stopped")),
                }
            }
        });
    (tool, counter)
}

pub fn failing(name: &str, message: &str) -> Tool {
    let message = message.to_owned();
    Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(schema(&[]))
        .function(move |_cx, _args| {
            let message = message.clone();
            async move { Err::<String, _>(ToolError::new(message)) }
        })
}

fn broken() -> ToolError {
    panic!("the tool broke")
}

pub fn panicking(name: &str) -> Tool {
    Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(schema(&[]))
        .function(|_cx, _args| async move { Err::<String, _>(broken()) })
}

/// Posts `n` questions, then waits at `hold` (when given), then returns.
pub fn posting(name: &str, n: u32, hold: Option<Hold>) -> (Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let tool = Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(schema(&[]))
        .function(move |cx, _args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            let hold = hold.clone();
            async move {
                for i in 1..=n {
                    cx.post_question(Question::new(format!("question {i}?")))
                        .await?;
                }
                if let Some(hold) = hold {
                    hold.wait().await;
                }
                Ok::<_, ToolError>("posted")
            }
        });
    (tool, counter)
}

/// Emits these events, then returns "ok".
pub fn stateful(name: &str, events: Vec<ToolEvent>) -> Tool {
    Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(schema(&[]))
        .function(move |cx, _args| {
            for event in &events {
                cx.emit(event.clone());
            }
            async move { Ok::<_, ToolError>("ok") }
        })
}

/// What a tool saw of its context.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub call: ToolCallId,
    pub requested_by: Option<Author>,
    pub approved_by: Option<Author>,
    pub input: Option<Value>,
    pub arguments: Value,
}

/// Records what it sees, then returns "ok".
pub fn reading_cx(name: &str, input_schema: Value) -> (Tool, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let tool = Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(input_schema)
        .function(move |cx, args| {
            log.lock().unwrap().push(Seen {
                call: cx.tool_call_id().clone(),
                requested_by: cx.requested_by().cloned(),
                approved_by: cx.approved_by().cloned(),
                input: cx.input().cloned(),
                arguments: args,
            });
            async move { Ok::<_, ToolError>("ok") }
        });
    (tool, seen)
}

// ---- the examples' tools (examples/tools.md), rebuilt with `Tool::builder` ----

/// `send_mail`, `#[tool(approval)]`.
pub fn send_mail() -> (Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let tool = Tool::builder("send_mail")
        .description("메일을 보낸다.")
        .input_schema(schema(&["to", "subject", "body"]))
        .function(move |_cx, args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok::<_, ToolError>(format!(
                    "{}에게 보냈다",
                    args["to"].as_str().unwrap_or_default()
                ))
            }
        })
        .approval();
    (tool, counter)
}

/// `transfer` with its gate: over 10M refused, over 100k asks (1 h), else open.
pub fn transfer() -> (Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let tool = Tool::builder("transfer")
        .description("돈을 보낸다.")
        .input_schema(json!({
            "type": "object",
            "properties": { "to": { "type": "string" }, "amount": { "type": "integer" } },
            "required": ["to", "amount"],
        }))
        .function(move |_cx, args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            async move { Ok::<_, ToolError>(format!("{}원을 보냈다", args["amount"])) }
        })
        .gate(|args, _cx| {
            let amount = args["amount"].as_u64().unwrap_or(0);
            let to = args["to"].as_str().unwrap_or_default();
            if amount > 10_000_000 {
                stonetread_core::PermissionDecision::deny("한 번에 1,000만 원을 넘게 보낼 수 없다")
            } else if amount > 100_000 {
                stonetread_core::PermissionDecision::approval(format!(
                    "{to}에게 {amount}원을 보낼까요?"
                ))
                .expires_in(std::time::Duration::from_hours(1))
            } else {
                stonetread_core::PermissionDecision::Open
            }
        });
    (tool, counter)
}

/// `push` with its gate: `main` refused, else asks remembering `github.push:{repo}`.
pub fn push() -> (Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let tool = Tool::builder("push")
        .description("저장소에 push한다.")
        .input_schema(schema(&["repo", "branch"]))
        .function(move |_cx, args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok::<_, ToolError>(format!(
                    "{}에 {}를 push했다",
                    args["repo"].as_str().unwrap_or_default(),
                    args["branch"].as_str().unwrap_or_default()
                ))
            }
        })
        .gate(|args, _cx| {
            let repo = args["repo"].as_str().unwrap_or_default();
            if args["branch"] == "main" {
                return stonetread_core::PermissionDecision::deny("main에는 직접 push하지 않는다");
            }
            stonetread_core::PermissionDecision::approval(format!("{repo}에 push할까요?"))
                .remember(format!("github.push:{repo}"))
                .upto(stonetread_core::Remember::Always)
        });
    (tool, counter)
}

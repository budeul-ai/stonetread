//! StoneTread: a Rust agent platform framework.
//!
//! An application holds one [`Runtime`]: the store, the model providers, the agents, and the
//! work in the background. It starts runs, answers questions, and streams each thread's events
//! to its screens as AG-UI.
//!
//! ```no_run
//! use std::time::Duration;
//! use stonetread::prelude::*;
//!
//! /// 도시의 지금 날씨를 알려 준다.
//! #[tool]
//! async fn weather(city: String) -> ToolResult<String> {
//!     Ok(format!("{city}: 맑음, 12도"))
//! }
//!
//! # async fn example() -> anyhow::Result<()> {
//! let agent = Agent::builder("assistant")
//!     .model("qwen3.7-plus")
//!     .instructions("짧게 답한다.")
//!     .tool(weather)
//!     .build()?;
//! let runtime = Runtime::builder()
//!     .store(MemoryStore::new())
//!     .model_provider(qwen_cloud()?)
//!     .agent(agent)
//!     .flush_interval(Duration::from_millis(100))
//!     .build()
//!     .await?;
//! let thread = ThreadId::generate();
//! let run = runtime
//!     .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨는?").author("user:1")))
//!     .await?;
//! println!("{}", run.wait().await?.text());
//! runtime.shutdown().await;
//! # Ok(())
//! # }
//! ```
//!
//! Optional `telemetry` provides an OpenTelemetry layer. `otlp` adds batched HTTP export.
//! Features: `mysql` (on by default: `MysqlStore`), `mcp` (`stonetread::mcp`), and `testing`
//! (moving time and killing a process in tests: `RuntimeBuilder::clock`, `Runtime::test_control`).

// So that `#[tool]`'s `::stonetread::..` paths work inside this crate's own tests and docs.
extern crate self as stonetread;

mod builder;
mod hooks;
mod observer;
mod output;
mod runtime;
mod signal;

pub mod agui;
pub mod callbacks;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod prelude;
#[cfg(feature = "telemetry")]
pub mod telemetry;
pub mod testing;

/// The framework's own tools (api.md "들어 있는 도구"): `stonetread::tools::ask_user()`.
pub mod tools {
    pub use stonetread_core::tools::{AskUser, ask_user};
}

/// What a model provider is made of: implement [`ModelProvider`] with these (`ModelRequest`,
/// `ModelStream`, `ModelEvent`, `ModelError`, `ChatMessage`, ..).
pub use stonetread_core::model;

/// What a store is made of: implement [`Store`] with these (records, queries, writes and
/// their outcomes; `MemoryStore` and `MysqlStore` implement it).
pub use stonetread_core::store;

/// The events a store keeps and the output part translates: what [`Store`]'s methods take
/// (`EventPlan`, `EventDraft`, `StoredEvent`, ..).
pub use stonetread_core::event;

/// The limits a store can hold and the name rules, as checks and constants: `check_tool_name`,
/// `is_model_tool_name`, `MAX_DURATION`, .. An application checks a value before it reaches the
/// builder or the store; the Python binding uses the same rules.
pub use stonetread_core::limits;

/// The date and time types the framework's records carry (`FinishedRun::finished_at` is a
/// `time::UtcDateTime`), at the version the framework uses.
pub use time;

/// The sentences the engine tells a model that an application's own code may need to repeat:
/// [`PERMISSION_NOT_CHECKED`](sentences::PERMISSION_NOT_CHECKED), the reason a gate that could
/// not judge refuses with.
pub mod sentences {
    pub use stonetread_engine::sentences::*;
}

pub use builder::RuntimeBuilder;
pub use callbacks::{agent_resolver_fn, context_source_fn, run_observer_fn};
pub use hooks::{GateOutput, MayAnswerOutput};
pub use observer::RunObserver;
pub use output::{MAX_OUTPUT_PAGE_SCAN, OutputCursor, OutputMessage, OutputPage};
pub use runtime::Runtime;
pub use signal::shutdown_signal;
pub use stonetread_core::{
    DispatchAdmission, DispatchPlan, DispatchSnapshot, DispatchStatus, DispatchStep, StepStatus,
};
pub use stonetread_engine::DispatchHandle;
pub use stonetread_engine::{TokenCounter, WorkerStatus};

pub use stonetread_agui::{Frame, Subscription, ThreadSnapshot, ThreadUpdated, ThreadWatch};
// The types the extension traits (`Store`, `Toolset`, `CustomSummary`,..) and a tool's test
// name.
pub use stonetread_core::forward_store_methods;
pub use stonetread_core::{
    Activity, AgentSnapshot, AllowedBy, AnswerKind, Ask, BuiltinContextSource, CompactionInput,
    CompactionOutput, CustomCompactionPolicy, CustomSummaryPolicy, DataMap, GrantLookup,
    QuestionBody, RunsOn, SkillContent, SkillFile, SkillSnapshot, StoredRunRequest, SummaryInput,
    SummaryOutput, ToolAnnotations, ToolCallStatus, ToolHost, ToolOutput, ToolsetCall,
    ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetSnapshot,
};
pub use stonetread_core::{
    Agent, AgentBuilder, AgentKey, AgentResolver, Answer, Author, ClientToolResult, ClockOffset,
    Compaction, ContextAddition, ContextError, ContextPolicy, ContextSource, CustomCompaction,
    CustomSummary, DEFAULT_TOOL_RESULT_LIMIT, Error, ErrorCode, ExecutionScope, FinishedRun,
    GateDecision, GateError, Grant, GrantId, GrantQuery, Input, Instruction, Interrupt, IntoStore,
    IntoTool, Message, MessageId, ModelParams, ModelProvider, ModelSpec, NewGrant, ObserverError,
    Outcome, OutputSpeed, PendingQuestion, PermissionDecision, PostedQuestion, Question,
    QuestionId, QuestionKind, QuestionStatus, RecentRuns, Remember, RememberOffer, ResolveError,
    Result, Role, RunId, RunRef, RunRequest, RunResult, RunStart, RunStatus, RunSummary,
    RunSummaryQuery, Skill, SkillBuilder, SkillToolset, Store, StoredMessage, Subscribe,
    SubscribeStart, SummaryPolicy, Thinking, ThreadId, Tool, ToolBuilder, ToolCall, ToolCallId,
    ToolContext, ToolContextParts, ToolError, ToolEvent, ToolResult, Toolset, ToolsetTool,
    ToolsetToolBuilder, Usage, load_skills_from_dir,
};
pub use stonetread_engine::{
    AcceptedMessage, ExternalMessage, Received, RunHandle, current_run_data,
};
pub use stonetread_macros::tool;
#[cfg(feature = "openai-responses")]
pub use stonetread_model_provider::openai_responses;
pub use stonetread_model_provider::{OpenAiCompatible, openai, qwen_cloud};
pub use stonetread_store::MemoryStore;
#[cfg(feature = "mysql")]
pub use stonetread_store::MysqlStore;

/// What `#[tool]`'s expansion names. Not part of the API.
#[doc(hidden)]
pub mod __private {
    pub use serde;
    pub use serde_json;

    /// The types a `#[tool]` may return in `ToolResult<T>` (one error, at the return type, that says what is allowed).
    #[diagnostic::on_unimplemented(
        message = "a #[tool] returns `ToolResult<T>`, where T is `String`, `&'static str`, `serde_json::Value` or `ToolOutput`, not `{Self}`",
        label = "not a tool's result"
    )]
    pub trait ToolReturn {
        /// What the model reads.
        fn into_output(self) -> crate::ToolOutput;
    }

    impl ToolReturn for String {
        fn into_output(self) -> crate::ToolOutput {
            self.into()
        }
    }

    impl ToolReturn for &'static str {
        fn into_output(self) -> crate::ToolOutput {
            self.into()
        }
    }

    impl ToolReturn for serde_json::Value {
        fn into_output(self) -> crate::ToolOutput {
            self.into()
        }
    }

    impl ToolReturn for crate::ToolOutput {
        fn into_output(self) -> crate::ToolOutput {
            self
        }
    }

    /// Reads named arguments for a macro tool and its gate. A null input represents an empty
    /// object. Unknown properties and out-of-range integers get an error the model can act on.
    pub fn parse_arguments<T: serde::de::DeserializeOwned>(
        tool: &str,
        arguments: &serde_json::Value,
        takes: &[&str],
        integers: &[(&str, &str)],
    ) -> Result<T, crate::ToolError> {
        let empty;
        let arguments = if arguments.is_null() {
            empty = serde_json::Value::Object(serde_json::Map::new());
            &empty
        } else {
            arguments
        };
        let Some(object) = arguments.as_object() else {
            return Err(crate::ToolError::new(format!(
                "the arguments do not fit the tool `{tool}`: expected an object with the tool's arguments"
            )));
        };
        if let Some(unknown) = object.keys().find(|key| !takes.contains(&key.as_str())) {
            let what = if takes.is_empty() {
                "this tool takes no arguments".to_owned()
            } else {
                let names: Vec<String> = takes.iter().map(|name| format!("`{name}`")).collect();
                format!("this tool takes {}", names.join(", "))
            };
            return Err(crate::ToolError::new(format!(
                "the arguments do not fit the tool `{tool}`: unknown argument `{unknown}`; {what}"
            )));
        }
        for (name, ty) in integers {
            let Some(value) = object.get(*name) else {
                continue;
            };
            let (min, max) = bounds(ty);
            if let Some(found) = out_of_range(value, min, max) {
                let is = if value.is_array() {
                    "holds integers"
                } else {
                    "is an integer"
                };
                return Err(crate::ToolError::new(format!(
                    "the arguments do not fit the tool `{tool}`: `{name}` {is} from {min} to {max}, not {found}"
                )));
            }
        }
        T::deserialize(arguments).map_err(|error| {
            crate::ToolError::new(format!(
                "the arguments do not fit the tool `{tool}`: {error}"
            ))
        })
    }

    /// The range of an integer type, by its name.
    fn bounds(ty: &str) -> (i128, i128) {
        match ty {
            "i8" => (i8::MIN.into(), i8::MAX.into()),
            "i16" => (i16::MIN.into(), i16::MAX.into()),
            "i32" => (i32::MIN.into(), i32::MAX.into()),
            "i64" => (i64::MIN.into(), i64::MAX.into()),
            "isize" => (
                i128::try_from(isize::MIN).unwrap_or(i128::MIN),
                i128::try_from(isize::MAX).unwrap_or(i128::MAX),
            ),
            "u8" => (0, u8::MAX.into()),
            "u16" => (0, u16::MAX.into()),
            "u32" => (0, u32::MAX.into()),
            "u64" => (0, u64::MAX.into()),
            "usize" => (0, i128::try_from(usize::MAX).unwrap_or(i128::MAX)),
            _ => (i128::MIN, i128::MAX),
        }
    }

    /// The first whole number in `value` (a number, or arrays of them) outside `min..=max`, as
    /// JSON wrote it. A number with a fraction, or too large for 64 bits, is the struct's
    /// reading to refuse ("invalid type: floating point").
    fn out_of_range(value: &serde_json::Value, min: i128, max: i128) -> Option<String> {
        match value {
            serde_json::Value::Number(number) => {
                let whole = number
                    .as_i64()
                    .map(i128::from)
                    .or_else(|| number.as_u64().map(i128::from))?;
                (!(min..=max).contains(&whole)).then(|| number.to_string())
            }
            serde_json::Value::Array(items) => {
                items.iter().find_map(|item| out_of_range(item, min, max))
            }
            _ => None,
        }
    }
}

/// The return types `#[tool]` refuses: each is one error, at the return
/// type, saying what a tool returns ("a #[tool] returns `ToolResult<T>`, where T is `String`,
/// `&'static str`, `serde_json::Value` or `ToolOutput`; fail with `Err(ToolError::new(..))`").
///
/// `ToolResult<()>`:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Does nothing.
/// #[tool]
/// async fn unit(query: String) -> ToolResult<()> { let _ = query; Ok(()) }
/// ```
///
/// Another crate's `Result`:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Searches.
/// #[tool]
/// async fn search(query: String) -> anyhow::Result<String> { Ok(query) }
/// ```
///
/// A plain value:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Searches.
/// #[tool]
/// async fn search(query: String) -> String { query }
/// ```
///
/// An argument whose Rust type has no generated input schema:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Looks up a local path.
/// #[tool]
/// async fn lookup(path: std::path::PathBuf) -> ToolResult<String> {
///     Ok(path.display().to_string())
/// }
/// ```
///
/// A gate must accept the generated argument record and the tool context:
///
/// ```compile_fail,E0308
/// use stonetread::prelude::*;
/// fn confirm(_name: &str, _cx: &ToolContext) -> PermissionDecision { PermissionDecision::Open }
/// /// Sends a notification.
/// #[tool(gate = confirm)]
/// async fn notify(name: String) -> ToolResult<String> { Ok(name) }
/// ```
///
/// No return type:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Does nothing.
/// #[tool]
/// async fn nothing() {}
/// ```
///
/// The four it takes:
///
/// ```
/// use stonetread::prelude::*;
/// /// Text.
/// #[tool]
/// async fn text(query: String) -> ToolResult<String> { Ok(query) }
/// /// A static text.
/// #[tool]
/// async fn fixed() -> ToolResult<&'static str> { Ok("ok") }
/// /// JSON.
/// #[tool]
/// async fn value(query: String) -> ToolResult<serde_json::Value> { Ok(serde_json::json!({ "q": query })) }
/// /// The whole output.
/// #[tool]
/// async fn output(query: String) -> Result<stonetread::ToolOutput, ToolError> {
///     Ok(stonetread::ToolOutput::from(query))
/// }
/// let _ = (text(), fixed(), value(), output());
/// ```
#[cfg(doctest)]
pub struct ToolReturnTypes;

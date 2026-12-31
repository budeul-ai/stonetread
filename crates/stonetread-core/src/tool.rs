//! Tools: what an agent can do besides write (api.md "도구"; examples/tools.md).
//!
//! A tool runs in one of three places ([`RunsOn`]). A server tool is a [`Tool`]: a function,
//! with a gate that decides from the arguments whether a person comes first. A client tool is
//! only a `ToolSpec` the client sent; a toolset tool comes from a `Toolset`. Every call, from
//! wherever, is a [`ToolCall`] once the model made it.

use std::any::{Any, TypeId};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use futures::future::{BoxFuture, FutureExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::{ToolError, ToolResult};
use crate::gate::{Approval, PermissionDecision};
use crate::id::{AgentKey, Author, ExecutionScope, MessageId, RunId, ToolCallId};
use crate::model::ToolSpec;
use crate::question::{PostedQuestion, Question};
use crate::run::SubagentParent;
use crate::{FileRef, JsonObject};

mod destination;
pub use destination::{ToolConnection, ToolTarget};
mod group;
pub use group::{ToolGroup, ToolMember};

/// A host's declaration of what a tool may do. It is independent of approval,
/// retry policy, execution status and whether any change actually took effect.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[non_exhaustive]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum ToolEffect {
    /// Reads data without changing it.
    ReadOnly,
    /// Runs code in an isolated, disposable environment.
    IsolatedExecution,
    /// Changes files or other state in a retained workspace.
    WorkspaceChange,
    /// Publishes or changes data outside the workspace.
    ExternalChange,
    /// Changes a running service or its infrastructure.
    OperationalChange,
    /// Undeclared, unsupported or absent from older records.
    #[default]
    #[serde(other)]
    Unknown,
}

impl ToolEffect {
    /// The stable spelling used by stored snapshots and bindings.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// Parse a known declaration from a trusted host.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }
}

/// Where a call runs, as SQL's `st_tool_calls.runs_on` spells it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum RunsOn {
    /// In the server process.
    Server,
    /// In the client (a browser tool).
    Client,
    /// On a toolset's server.
    Toolset,
}

impl RunsOn {
    /// The SQL spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// The value spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }
}

/// Where a call stands, as SQL's `st_tool_calls.status` spells it (storage.md "tool call이
/// 어떻게 허용됐는가").
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    /// Made by the model; not let through yet.
    Pending,
    /// A person is asked (an approval, a gate's input, a blocking `ask_user`, a retry).
    AwaitingApproval,
    /// The client runs it; its result has not come.
    AwaitingClient,
    /// Answered; the agent's next run starts with it.
    Approved,
    /// Running.
    Running,
    /// Ran and returned a result.
    Succeeded,
    /// Ran and failed.
    Failed,
    /// A person said no.
    Rejected,
    /// A gate refused or the host withdrew a pending approval before dispatch.
    Denied,
    /// The run or the thread was stopped before it ran.
    Cancelled,
    /// Its question was not answered in time.
    Expired,
    /// The process stopped while it ran: whether it took effect is not known.
    Unknown,
    /// A `delegate_task` call: a sub-agent's run does the task; its result has not come
    /// (subagents.md). Only the engine gives it one.
    AwaitingSubagent,
}

impl ToolCallStatus {
    /// The SQL spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// The status spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }

    /// Whether nothing more happens to the call: succeeded, failed, rejected, denied,
    /// cancelled or expired.
    #[must_use]
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::Succeeded
                | Self::Failed
                | Self::Rejected
                | Self::Denied
                | Self::Cancelled
                | Self::Expired
        )
    }
}

/// How a call came to run, as SQL's `st_tool_calls.allowed_by` spells it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum AllowedBy {
    /// The gates let it through.
    Gate,
    /// A person approved it.
    Approval,
    /// A remembered approval matched.
    Grant,
}

impl AllowedBy {
    /// The SQL spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// The value spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }
}

/// A point-in-time view of a running tool's own dispatch. This is diagnostic
/// information, never a permission or a reservation against concurrent calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ToolAdmission {
    /// How this dispatch was admitted.
    pub allowed_by: AllowedBy,
    /// The exact remembered approval used for this start, only for [`AllowedBy::Grant`].
    pub grant_id: Option<crate::GrantId>,
    /// Number of repeat starts of this same call after an unknown result.
    pub retries: u8,
}

impl ToolAdmission {
    /// For hosts implementing [`ToolHost::inspect_admission`].
    #[doc(hidden)]
    #[must_use]
    pub fn new(allowed_by: AllowedBy, grant_id: Option<crate::GrantId>, retries: u8) -> Self {
        Self {
            allowed_by,
            grant_id,
            retries,
        }
    }
}

/// A checked admission and the outcome of looking for an earlier equivalent call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ToolAttempt {
    /// Authorization and retry count of this start.
    pub admission: ToolAdmission,
    /// Another call to the same destination with equal JSON arguments is
    /// recorded as [`ToolCallStatus::Unknown`] in this operation.
    pub prior_unknown: bool,
}

impl ToolAttempt {
    /// For hosts implementing [`ToolHost::inspect_attempt`].
    #[doc(hidden)]
    #[must_use]
    pub fn new(admission: ToolAdmission, prior_unknown: bool) -> Self {
        Self {
            admission,
            prior_unknown,
        }
    }
}

/// A tool call as the application sees it: the app gate's argument, an item of
/// `RunResult::client_tool_calls`, and an assistant message's `tool_calls` (api.md "권한").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolCall {
    /// The call's id.
    pub id: ToolCallId,
    /// The tool's name. A toolset tool: `toolset__tool`.
    pub name: String,
    /// Exactly what the model wrote. Usually JSON; a model can get it wrong, and it goes back
    /// to the model unchanged.
    pub arguments: String,
    /// Where it runs.
    pub runs_on: RunsOn,
    /// A toolset tool's toolset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset: Option<String>,
    /// Stable connection ID. A fixed destination is recorded separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Fixed execution destination, independent of the connection and arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ToolTarget>,
    /// Owner of the authenticated connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_owner: Option<Author>,
}

impl ToolCall {
    /// A call to the tool `name` with the arguments exactly as the model wrote them, run in the
    /// server process; no toolset, no account. For a test of a gate function, among others.
    pub fn new(
        id: impl Into<ToolCallId>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
            runs_on: RunsOn::Server,
            toolset: None,
            account: None,
            target: None,
            account_owner: None,
        }
    }

    /// Where it runs.
    #[must_use]
    pub fn runs_on(mut self, runs_on: RunsOn) -> Self {
        self.runs_on = runs_on;
        self
    }

    /// A toolset tool's toolset.
    #[must_use]
    pub fn toolset(mut self, toolset: impl Into<String>) -> Self {
        self.toolset = Some(toolset.into());
        self
    }

    /// Stable connection ID. A fixed destination is recorded separately.
    #[must_use]
    pub fn account(mut self, account: impl Into<String>) -> Self {
        self.account = Some(account.into());
        self
    }

    /// The account's owner.
    #[must_use]
    pub fn account_owner(mut self, owner: impl Into<Author>) -> Self {
        self.account_owner = Some(owner.into());
        self
    }

    /// Verified connection supplied by the host. Contains no credentials.
    #[must_use]
    pub fn connection(&self) -> Option<ToolConnection> {
        ToolConnection::from_binding(self.account.as_deref(), self.account_owner.as_ref())
    }

    /// Bind the fixed destination independently of the credential.
    #[must_use]
    pub fn target(mut self, target: ToolTarget) -> Self {
        self.target = Some(target);
        self
    }

    /// The arguments parsed as JSON.
    pub fn arguments_json(&self) -> std::result::Result<Value, serde_json::Error> {
        serde_json::from_str(&self.arguments)
    }
}

/// A tool's result. The host chooses files for the answer and the model separately.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct ToolOutput {
    /// A snapshot committed atomically with this result, if present.
    #[doc(hidden)]
    pub activity: Option<(MessageId, String, JsonObject)>,
    /// The text the model reads, and a person sees on the tool's card.
    pub content: String,
    /// Candidates for the final answer, subject to the host's publication checks.
    pub attachments: Vec<FileRef>,
    /// Files for the model to read with this result.
    pub model_files: Vec<FileRef>,
}

impl ToolOutput {
    /// A result as text: what the model reads, and a person sees on the tool's card.
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            ..Self::default()
        }
    }

    /// Offer a file for delivery with the answer. The model receives it only if
    /// it is also selected with [`model_file`](Self::model_file).
    #[must_use]
    pub fn attachment(mut self, file: FileRef) -> Self {
        self.attachments.push(file);
        self
    }

    /// Let the model read a file. This alone never attaches it to the answer.
    #[must_use]
    pub fn model_file(mut self, file: FileRef) -> Self {
        self.model_files.push(file);
        self
    }

    /// Publish an activity in the same durable write as the tool result.
    #[must_use]
    pub fn with_activity(
        mut self,
        id: MessageId,
        kind: impl Into<String>,
        content: JsonObject,
    ) -> Self {
        self.activity = Some((id, kind.into(), content));
        self
    }

    /// A result that is data, written as compact JSON for the model to read.
    pub fn json(value: &impl Serialize) -> ToolResult<Self> {
        serde_json::to_string(value)
            .map(Self::new)
            .map_err(|error| {
                ToolError::new(format!("the result could not be written as JSON: {error}"))
            })
    }
}

impl From<String> for ToolOutput {
    fn from(content: String) -> Self {
        Self::new(content)
    }
}

impl From<&str> for ToolOutput {
    fn from(content: &str) -> Self {
        Self::new(content)
    }
}

impl From<Value> for ToolOutput {
    /// A string value as it is; anything else as compact JSON.
    fn from(value: Value) -> Self {
        let content = match value {
            Value::String(text) => text,
            other => other.to_string(),
        };
        Self::new(content)
    }
}

/// The entire argument object of a Rust tool, with its own schema and Serde rules.
///
/// Use a single `Input<T>` after the optional context. Derive `serde::Deserialize` and
/// `schemars::JsonSchema` on the application type `T`. The model sees the fields of `T` at
/// the root. A gate receives `&T`. Deserialization and defaults must be deterministic:
/// a gate and its body share one value per attempt, but approval, retry and takeover
/// rebind the stored arguments on the worker that will run the tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input<T>(pub T);

impl<T: schemars::JsonSchema> Input<T> {
    fn schema() -> Value {
        // Inline ordinary fields and let Schemars retain references for recursive types.
        let mut schema = schemars::generate::SchemaSettings::draft2020_12()
            .with(|settings| {
                settings.inline_subschemas = true;
                settings.meta_schema = None;
            })
            .into_generator()
            .into_root_schema_for::<T>();
        schema.remove("title");
        schema.to_value()
    }
}

impl<T> std::ops::Deref for Input<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: serde::de::DeserializeOwned> Input<T> {
    fn read(value: &Value) -> crate::Result<Self> {
        // A custom Deserialize or default is application code. Do not unwind through
        // the run supervisor or include a potentially sensitive panic payload.
        std::panic::catch_unwind(|| serde_path_to_error::deserialize(value))
            .map_err(|_| crate::Error::invalid_argument("the tool input deserializer panicked"))?
            .map(Self)
            .map_err(|err| {
                crate::Error::invalid_argument(format!(
                    "invalid tool input at {}: {}",
                    err.path(),
                    err.inner()
                ))
            })
    }
}

// Schemars marks f32 as a number with the advisory format "float". Serde
// otherwise rounds large finite JSON numbers to infinity before the gate sees them.
fn bound_floats(schema: &mut schemars::Schema) {
    schemars::transform::transform_subschemas(&mut bound_floats, schema);
    if let Some(fields) = schema.as_object_mut()
        && fields.get("format").and_then(Value::as_str) == Some("float")
    {
        let min = f64::from(f32::MIN);
        let max = f64::from(f32::MAX);
        if fields
            .get("minimum")
            .is_none_or(|v| v.as_f64().is_some_and(|n| n < min))
        {
            fields.insert("minimum".into(), Value::from(min));
        }
        if fields
            .get("maximum")
            .is_none_or(|v| v.as_f64().is_some_and(|n| n > max))
        {
            fields.insert("maximum".into(), Value::from(max));
        }
    }
}

type BindFn = dyn Fn(&Value, &ToolPreparation) -> crate::Result<()> + Send + Sync;

#[derive(Clone)]
enum ArgumentBinding {
    /// A raw function taking a JSON value.
    Schema,
    /// A language adapter validates in its own binder. When it has no gate
    /// of its own, it can still prepare arguments before an application gate.
    Custom(Option<Arc<GateFn>>),
    /// A single Rust input uses the application's own Serde defaults.
    Input(Arc<BindFn>),
    /// Each optional named argument either takes a literal default or is an Option.
    Named {
        bind: Arc<BindFn>,
        optional: Vec<(String, Option<Value>)>,
    },
}

impl ArgumentBinding {
    fn typed(&self) -> bool {
        matches!(self, Self::Input(_) | Self::Named { .. })
    }

    /// Only the Rust named-parameter convention treats a null argument
    /// object as empty. Never change the model's original audit record.
    fn normalized<'a>(&self, raw: &'a Value) -> Cow<'a, Value> {
        let Self::Named { optional, .. } = self else {
            return Cow::Borrowed(raw);
        };
        let mut value = if raw.is_null() {
            Cow::Owned(Value::Object(serde_json::Map::new()))
        } else {
            Cow::Borrowed(raw)
        };
        if value.is_object() {
            for (name, default) in optional {
                match (value.get(name), default) {
                    (None, Some(default)) => value.to_mut()[name] = default.clone(),
                    // Option<T> has historically accepted an explicit null even when
                    // the provider-facing schema only declares the non-null type.
                    (Some(Value::Null), None) => {
                        if let Some(map) = value.to_mut().as_object_mut() {
                            map.remove(name);
                        }
                    }
                    _ => {}
                }
            }
        }
        value
    }
}

type CallFn =
    dyn Fn(ToolContext, Value) -> BoxFuture<'static, ToolResult<ToolOutput>> + Send + Sync;
type GateFn = dyn Fn(&Value, &ToolContext) -> PermissionDecision + Send + Sync;

/// How long the message of an `approval()` tool's question may be, in characters.
const APPROVAL_MESSAGE_CHARS: usize = 200;

#[derive(Clone)]
enum ToolKind {
    Function(Arc<CallFn>),
    /// The built-in `ask_user`; the engine carries it out. `None`: the model picks `wait`.
    AskUser {
        wait: Option<bool>,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum OrderingMode {
    Parallel,
    Ordered,
}

#[derive(Clone)]
struct ToolInner {
    // Runtime-only metadata. No type IDs or application values enter ToolSpec.
    membership: Option<Box<group::Membership>>,
    connection: Option<ToolConnection>,
    target: Option<ToolTarget>,
    target_conflict: bool,
    required_data: Vec<(TypeId, &'static str)>,
    binding: ArgumentBinding,
    argument_validator: Arc<OnceLock<crate::Result<jsonschema::Validator>>>,
    name: String,
    description: String,
    input_schema: Value,
    kind: ToolKind,
    gate: Option<Arc<GateFn>>,
    /// `approval()`: kept apart from `gate`, so the two can be used together.
    approval: Option<Box<ApprovalPrompt>>,
    ordering: OrderingMode,
    explicit_open: bool,
    idempotent: bool,
    effect: ToolEffect,
}

#[derive(Clone)]
struct ApprovalPrompt {
    policy: Approval,
    inherited: bool,
    lead: String,
    order: Vec<String>,
}

/// A tool the server runs. Cheap to clone.
#[derive(Clone)]
pub struct Tool {
    inner: Arc<ToolInner>,
}

/// Builds a [`Tool`]; [`function`](Self::function) ends it. Without `.description(..)` the
/// description is empty; without `.input_schema(..)` the tool takes no arguments
/// (`{"type": "object", "properties": {}}`).
#[derive(Debug, Clone)]
pub struct ToolBuilder {
    name: String,
    description: String,
    input_schema: Value,
    effect: ToolEffect,
}

impl ToolBuilder {
    /// Declare the effect for reporting. This does not grant execution or retries.
    #[must_use]
    pub fn effect(mut self, effect: ToolEffect) -> Self {
        self.effect = effect;
        self
    }

    /// What the model is told the tool does.
    #[must_use]
    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.description = text.into();
        self
    }

    /// A JSON Schema for the arguments. It must be an object schema; `Agent::build()` checks.
    #[must_use]
    pub fn input_schema(mut self, schema: Value) -> Self {
        self.input_schema = schema;
        self
    }

    /// Binds the single `Input<T>` of a macro tool, including its typed gate.
    #[doc(hidden)]
    #[must_use]
    pub fn input_function<T, F, Fut>(
        self,
        gate: Option<fn(&T, &ToolContext) -> PermissionDecision>,
        function: F,
    ) -> Tool
    where
        T: serde::de::DeserializeOwned + schemars::JsonSchema + Send + 'static,
        F: Fn(ToolContext, Input<T>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult<ToolOutput>> + Send + 'static,
    {
        self.input_schema(Input::<T>::schema())
            .typed_function(gate, None, function)
    }

    /// A macro-generated argument struct uses the existing named schema.
    /// It does not need to implement JsonSchema or Serialize.
    #[doc(hidden)]
    #[must_use]
    pub fn named_function<T, F, Fut>(
        self,
        gate: Option<fn(&T, &ToolContext) -> PermissionDecision>,
        validate: fn(&T) -> ToolResult<()>,
        function: F,
    ) -> Tool
    where
        T: serde::de::DeserializeOwned + Send + 'static,
        F: Fn(ToolContext, T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult<ToolOutput>> + Send + 'static,
    {
        self.typed_function(gate, Some(validate), move |cx, Input(args)| {
            function(cx, args)
        })
    }

    fn typed_function<T, F, Fut>(
        self,
        gate: Option<fn(&T, &ToolContext) -> PermissionDecision>,
        validate: Option<fn(&T) -> ToolResult<()>>,
        function: F,
    ) -> Tool
    where
        T: serde::de::DeserializeOwned + Send + 'static,
        F: Fn(ToolContext, Input<T>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult<ToolOutput>> + Send + 'static,
    {
        let call: Arc<CallFn> = Arc::new(move |cx, _| {
            let input = cx
                .preparation()
                .input::<T>()
                .and_then(|mut slot| slot.take());
            match input {
                Some(input) => function(cx, input).boxed(),
                None => futures::future::ready(Err(ToolError::new("missing prepared tool input")))
                    .boxed(),
            }
        });
        let mut tool = Tool::new(
            self.name,
            self.description,
            self.input_schema,
            ToolKind::Function(call),
        )
        .effect(self.effect);
        let bind: Arc<BindFn> = Arc::new(move |value, preparation| {
            let input = Input::<T>::read(value)?;
            if let Some(validate) = validate {
                validate(&input)
                    .map_err(|error| crate::Error::invalid_argument(error.message()))?;
            }
            preparation
                .attempt
                .arguments
                .set(PreparedArguments::Input(Box::new(Mutex::new(Some(input)))))
                .map_err(|_| crate::Error::invalid_argument("the tool input was already bound"))
        });
        let binding = if validate.is_some() {
            let required = required_order(tool.input_schema());
            let optional = tool
                .input_schema()
                .get("properties")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter(|(key, _)| !required.contains(key))
                .map(|(key, property)| (key.clone(), property.get("default").cloned()))
                .collect();
            ArgumentBinding::Named { bind, optional }
        } else {
            ArgumentBinding::Input(bind)
        };
        Arc::make_mut(&mut tool.inner).binding = binding;
        if let Some(gate) = gate {
            tool = tool.gate(move |_, cx| {
                let slot = cx.preparation().input::<T>();
                match slot.as_deref().and_then(Option::as_ref) {
                    Some(input) => gate(input, cx),
                    None => PermissionDecision::deny("missing prepared tool input"),
                }
            });
        }
        tool
    }

    /// The function the tool runs. This ends the builder: `.gate(..)`, `.approval()` and
    /// `.idempotent()` are on the [`Tool`] it returns.
    #[must_use]
    pub fn function<F, Fut, T>(self, f: F) -> Tool
    where
        F: Fn(ToolContext, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult<T>> + Send + 'static,
        T: Into<ToolOutput>,
    {
        let call: Arc<CallFn> = Arc::new(move |cx, arguments| {
            f(cx, arguments)
                .map(|result| result.map(Into::into))
                .boxed()
        });
        Tool::new(
            self.name,
            self.description,
            self.input_schema,
            ToolKind::Function(call),
        )
        .effect(self.effect)
    }
}

impl Tool {
    /// Starts a tool made from a function, without the macro, by the name the model calls it
    /// by (api.md).
    pub fn builder(name: impl Into<String>) -> ToolBuilder {
        ToolBuilder {
            name: name.into(),
            description: String::new(),
            input_schema: crate::model::no_arguments_schema(),
            effect: ToolEffect::Unknown,
        }
    }

    fn new(name: String, description: String, input_schema: Value, kind: ToolKind) -> Self {
        Self {
            inner: Arc::new(ToolInner {
                membership: None,
                connection: None,
                target: None,
                target_conflict: false,
                required_data: Vec::new(),
                binding: ArgumentBinding::Schema,
                argument_validator: Arc::default(),
                name,
                description,
                input_schema,
                kind,
                gate: None,
                approval: None,
                ordering: OrderingMode::Parallel,
                explicit_open: false,
                idempotent: false,
                effect: ToolEffect::Unknown,
            }),
        }
    }

    /// Execute alone in model order through the commit of its result.
    #[must_use]
    pub fn ordered(mut self) -> Self {
        Arc::make_mut(&mut self.inner).ordering = OrderingMode::Ordered;
        self
    }
    #[must_use]
    pub fn is_ordered(&self) -> bool {
        self.inner.ordering == OrderingMode::Ordered
    }

    /// Bind this tool to a host-verified credential. The credential itself stays in the app.
    #[must_use]
    pub fn with_connection(mut self, connection: ToolConnection) -> Self {
        self.bind_connection(connection);
        self
    }

    fn bind_connection(&mut self, connection: ToolConnection) {
        let inner = Arc::make_mut(&mut self.inner);
        if let Some(original) = &inner.connection {
            inner.target_conflict |= *original != connection;
        } else {
            inner.connection = Some(connection);
        }
    }

    /// The connection selected for this implementation, if any.
    #[must_use]
    pub fn connection(&self) -> Option<&ToolConnection> {
        self.inner.connection.as_ref()
    }

    /// Bind this tool once to its execution destination. Repeating the same binding is
    /// safe. A different binding makes agent construction fail, even after regrouping.
    #[must_use]
    pub fn with_target(mut self, target: ToolTarget) -> Self {
        self.bind_target(target);
        self
    }

    fn bind_target(&mut self, target: ToolTarget) {
        let inner = Arc::make_mut(&mut self.inner);
        if let Some(original) = &inner.target {
            // The service closure still points at its original destination. Never let
            // another label redirect its approval, or A -> B -> A hide the conflict.
            inner.target_conflict |= *original != target;
        } else {
            inner.target = Some(target);
        }
    }

    pub(crate) fn check_target(&self) -> crate::Result<()> {
        if self.ask_user_wait().is_some()
            && (self.member().is_some() || self.connection().is_some() || self.target().is_some())
        {
            return Err(crate::Error::invalid_argument(
                "the built-in ask_user must be registered separately without a connection or local target",
            ));
        }
        if self.inner.target_conflict {
            return Err(crate::Error::invalid_argument(format!(
                "tool `{}` has conflicting execution targets",
                self.name()
            )));
        }
        Ok(())
    }

    /// The local execution destination, if this tool has one.
    #[must_use]
    pub fn target(&self) -> Option<&ToolTarget> {
        self.inner.target.as_ref()
    }

    /// Require a value of type `T` in the Runtime's data. The tool macro
    /// adds this requirement for each [`Data<T>`](Data) parameter.
    #[must_use]
    pub fn requires_data<T: Send + Sync + 'static>(mut self) -> Self {
        let required = &mut Arc::make_mut(&mut self.inner).required_data;
        let id = TypeId::of::<T>();
        if !required.iter().any(|(key, _)| *key == id) {
            required.push((id, std::any::type_name::<T>()));
        }
        self
    }

    /// The first missing type, checked when assembling a tool's agent.
    #[doc(hidden)]
    #[must_use]
    pub fn missing_data(&self, data: &DataMap) -> Option<&'static str> {
        self.inner
            .required_data
            .iter()
            .find_map(|(id, name)| (!data.values.contains_key(id)).then_some(*name))
    }

    /// `#[tool(gate = f)]`: decides from the arguments whether a person comes first.
    /// Synchronous, and does no I/O. With [`approval`](Self::approval) as well, the stricter
    /// of the two wins, whichever was given first.
    #[must_use]
    pub fn gate(
        mut self,
        f: impl Fn(&Value, &ToolContext) -> PermissionDecision + Send + Sync + 'static,
    ) -> Self {
        self.override_inherited();
        Arc::make_mut(&mut self.inner).gate = Some(Arc::new(f));
        self
    }

    /// `#[tool(approval)]`: every call asks. The question's message is the description's first
    /// paragraph (up to the first blank line, its lines joined by spaces) without its final
    /// period, then ": ", then the argument values joined by ", ", cut to 200 characters. A
    /// tool whose description is empty asks "Run {name}?", as a toolset's default gate does.
    /// With [`gate`](Self::gate) as well, the stricter of the two wins (api.md: the two can be
    /// used together).
    #[must_use]
    pub fn approval(self) -> Self {
        self.approval_with(Approval::new())
    }

    /// Explicitly allow the call, subject to any application gate.
    #[must_use]
    pub fn open(mut self) -> Self {
        self.override_inherited();
        Arc::make_mut(&mut self.inner).explicit_open = true;
        self
    }

    /// Apply this policy when the tool's own gate returns open.
    #[must_use]
    pub fn approval_with(mut self, policy: Approval) -> Self {
        self.set_approval(policy, false);
        self
    }

    /// Require confirmation only when the existing policy would allow a call.
    #[must_use]
    pub fn require_approval(mut self) -> Self {
        if self.inner.approval.is_none() {
            Arc::make_mut(&mut self.inner).explicit_open = false;
            self.set_approval(Approval::new(), false);
        }
        self
    }

    pub(crate) fn requires_approval(&self) -> bool {
        self.inner.approval.is_some()
    }

    fn override_inherited(&mut self) {
        if self.inner.approval.as_ref().is_some_and(|a| a.inherited) {
            Arc::make_mut(&mut self.inner).approval = None;
        }
    }

    fn set_approval(&mut self, policy: Approval, inherited: bool) {
        let paragraph = first_paragraph(&self.inner.description);
        let prompt = ApprovalPrompt {
            policy,
            inherited,
            lead: paragraph.strip_suffix('.').unwrap_or(&paragraph).to_owned(),
            order: required_order(&self.inner.input_schema),
        };
        Arc::make_mut(&mut self.inner).approval = Some(Box::new(prompt));
    }

    pub(crate) fn check_permission(&self) -> crate::Result<()> {
        if self.inner.explicit_open && self.has_gate() {
            return Err(crate::Error::invalid_argument(format!(
                "tool `{}` cannot combine open with gate or approval",
                self.name()
            )));
        }
        if let Some(prompt) = &self.inner.approval {
            prompt.policy.check_schema(Some(self.input_schema()))?;
        }
        Ok(())
    }

    /// `#[tool(idempotent)]`: may be run again once on its own when its result is unknown.
    #[must_use]
    pub fn idempotent(mut self) -> Self {
        Arc::make_mut(&mut self.inner).idempotent = true;
        self
    }

    /// Declare the possible effect of this tool. Permission and retry rules stay unchanged.
    #[must_use]
    pub fn effect(mut self, effect: ToolEffect) -> Self {
        Arc::make_mut(&mut self.inner).effect = effect;
        self
    }

    /// The host declaration, defaulting to [`ToolEffect::Unknown`].
    #[must_use]
    pub fn declared_effect(&self) -> ToolEffect {
        self.inner.effect
    }

    /// Preserve host metadata only inside the original run's private snapshot.
    #[doc(hidden)]
    #[must_use]
    pub fn snapshot_spec(&self) -> ToolSpec {
        let mut spec = self.spec();
        spec.host_effect = self.declared_effect();
        spec
    }

    /// Compare the tool already selected by name, without scanning the catalog again.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_snapshot_effect(&self, spec: &ToolSpec) -> bool {
        self.declared_effect() == spec.host_effect
    }

    /// The name the model calls it by.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// What the model is told it does.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.inner.description
    }

    /// A JSON Schema for the arguments.
    #[must_use]
    pub fn input_schema(&self) -> &Value {
        &self.inner.input_schema
    }

    /// Marks a generated typed tool. Its binder validates the values and applies
    /// defaults, including language-specific null/default conversions.
    #[doc(hidden)]
    #[must_use]
    pub fn with_typed_arguments(mut self) -> Self {
        Arc::make_mut(&mut self.inner).binding = ArgumentBinding::Custom(None);
        self
    }

    /// An adapter's validation-only gate runs only when the application
    /// supplies a gate. It must not advertise approval on an unguarded tool.
    #[doc(hidden)]
    #[must_use]
    pub fn before_app_gate(
        mut self,
        f: impl Fn(&Value, &ToolContext) -> PermissionDecision + Send + Sync + 'static,
    ) -> Self {
        Arc::make_mut(&mut self.inner).binding = ArgumentBinding::Custom(Some(Arc::new(f)));
        self
    }

    fn validator(&self) -> crate::Result<&jsonschema::Validator> {
        self.inner
            .argument_validator
            .get_or_init(|| {
                if matches!(self.inner.binding, ArgumentBinding::Input(_)) {
                    // Preserve the published schema and its snapshot for approval rechecks.
                    let mut schema = schemars::Schema::try_from(self.input_schema().clone())
                        .map_err(|_| crate::Error::invalid_argument("invalid tool input schema"))?;
                    bound_floats(&mut schema);
                    return crate::limits::compile_schema(schema.as_value());
                }
                crate::limits::compile_schema(self.input_schema())
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Reject invalid generated schemas at registration. A hand-written schema retains its
    /// existing lazy compilation behavior.
    pub(crate) fn check_input_schema(&self) -> crate::Result<()> {
        if self.inner.binding.typed() {
            self.validator()?;
        }
        Ok(())
    }

    fn check_schema(&self, arguments: &Value) -> crate::Result<()> {
        if matches!(self.inner.binding, ArgumentBinding::Custom(_))
            || !matches!(self.inner.kind, ToolKind::Function(_))
        {
            return Ok(());
        }
        crate::limits::check_compiled_schema(self.validator()?, arguments)
    }

    /// Checks arguments before the engine asks for approval. `Input<T>` must match its
    /// schema and deserialize, even for an approval-only tool without a gate.
    pub fn check_arguments(&self, arguments: &Value) -> crate::Result<()> {
        self.prepare_arguments(arguments, &ToolPreparation::default())
    }

    /// Bind one attempt before asking for permission. A resumed call gets a fresh slot.
    #[doc(hidden)]
    pub fn prepare_arguments(
        &self,
        arguments: &Value,
        preparation: &ToolPreparation,
    ) -> crate::Result<()> {
        let arguments = self.inner.binding.normalized(arguments);
        self.check_schema(&arguments)?;
        match &self.inner.binding {
            ArgumentBinding::Input(bind) | ArgumentBinding::Named { bind, .. } => {
                bind(&arguments, preparation)
            }
            _ => Ok(()),
        }
    }

    fn ensure_arguments(&self, arguments: &Value, cx: &ToolContext) -> crate::Result<()> {
        if self.inner.binding.typed()
            && matches!(
                cx.preparation().attempt.arguments.get(),
                Some(PreparedArguments::Input(_))
            )
        {
            return Ok(());
        }
        self.prepare_arguments(arguments, cx.preparation())
    }

    /// Whether it may be run again once when its result is unknown.
    #[must_use]
    pub fn is_idempotent(&self) -> bool {
        self.inner.idempotent
    }

    /// Whether the tool has its own gate (`gate(f)`, `approval()`, or both): a call may ask a
    /// person.
    #[must_use]
    pub fn has_gate(&self) -> bool {
        self.inner.gate.is_some() || self.inner.approval.is_some()
    }

    /// Used when assembling a runtime with strict permission checks.
    #[doc(hidden)]
    #[must_use]
    pub fn is_undeclared(&self) -> bool {
        self.ask_user_wait().is_none() && !self.inner.explicit_open && !self.has_gate()
    }

    pub(crate) fn permission_mode(&self) -> Option<crate::PermissionMode> {
        use crate::PermissionMode;
        if self.ask_user_wait().is_some() {
            return None;
        }
        Some(if self.inner.gate.is_some() {
            PermissionMode::Custom
        } else if self.inner.approval.is_some() {
            PermissionMode::Approval
        } else if self.inner.explicit_open {
            PermissionMode::Open
        } else {
            PermissionMode::Undeclared
        })
    }

    pub(crate) fn permission_info(&self) -> Option<crate::PermissionInfo> {
        use crate::{PermissionInfo, PermissionSource};

        let mode = self.permission_mode()?;
        let source = self.member().map_or(PermissionSource::Tool, |member| {
            PermissionSource::Group(member.namespace.clone())
        });
        let prompt = self.inner.approval.as_ref();
        let mut info = PermissionInfo::new(
            self.name().to_owned(),
            source,
            mode,
            prompt.map(|p| &p.policy),
        );
        info.inherited = prompt.is_some_and(|p| p.inherited);
        Some(info)
    }

    /// What a model is told about it.
    #[must_use]
    pub fn spec(&self) -> ToolSpec {
        ToolSpec::builder(self.inner.name.clone())
            .description(self.inner.description.clone())
            .parameters(self.inner.input_schema.clone())
            .build()
    }

    /// Evaluates the tool's own gate for these arguments. Returns [`PermissionDecision::Open`] by default. With
    /// both `gate` and `approval`, the stricter answer wins: a refusal, then an input, then an
    /// approval, then open; on a tie the `gate` function's answer is kept.
    #[must_use]
    pub fn check(&self, arguments: &Value, cx: &ToolContext) -> PermissionDecision {
        if self.inner.binding.typed() {
            return self.check_for_attempt(arguments, &cx.without_preparation());
        }
        self.check_for_attempt(arguments, cx)
    }

    /// Apply a language adapter's binder before the app sees a call.
    #[doc(hidden)]
    #[must_use]
    pub fn check_before_app_gate(&self, arguments: &Value, cx: &ToolContext) -> PermissionDecision {
        self.evaluate(arguments, cx, true)
    }

    /// Use the engine's binding when present, or validate again after resumption.
    #[doc(hidden)]
    #[must_use]
    pub fn check_for_attempt(&self, arguments: &Value, cx: &ToolContext) -> PermissionDecision {
        self.evaluate(arguments, cx, false)
    }

    fn evaluate(&self, arguments: &Value, cx: &ToolContext, app_gate: bool) -> PermissionDecision {
        if let Err(error) = self.ensure_arguments(arguments, cx) {
            return PermissionDecision::deny(error.message());
        }
        if (app_gate || self.inner.approval.is_some())
            && let ArgumentBinding::Custom(Some(bind)) = &self.inner.binding
        {
            let decision = bind(arguments, cx);
            if !matches!(decision, PermissionDecision::Open) {
                return decision;
            }
        }
        let mut decision = self
            .inner
            .gate
            .as_ref()
            .map_or(PermissionDecision::Open, |gate| gate(arguments, cx));
        // Only an open gate can be made stricter by an unconditional approval.
        if matches!(decision, PermissionDecision::Open)
            && let Some(prompt) = &self.inner.approval
        {
            let mut ask = prompt.policy.ask(
                self.name(),
                || {
                    if prompt.lead.is_empty() {
                        crate::toolset::run_question(self.name())
                    } else {
                        approval_message(&prompt.lead, &prompt.order, arguments, |name, value| {
                            value.is_null() && self.null_uses_default(name)
                        })
                    }
                },
                |field| self.remember_value(arguments, field),
            );
            if let Some(details) = self.default_summary(arguments) {
                if prompt.policy.auto_message() {
                    let available = APPROVAL_MESSAGE_CHARS - details.chars().count() - 1;
                    ask.message = preview(ask.message, available);
                }
                ask.message.push('\n');
                ask.message.push_str(&details);
            } else if prompt.policy.auto_message() {
                ask.message = preview(ask.message, APPROVAL_MESSAGE_CHARS);
            }
            return PermissionDecision::Approval(ask);
        }
        if let PermissionDecision::Approval(ask) = &mut decision {
            self.show_defaults(arguments, &mut ask.message);
        }
        decision
    }

    /// Only the named binder and the Python decorator publish scalar defaults.
    /// Serde may transform even a supplied value of Input<T>. A typed gate can
    /// explicitly produce a key from that value without exposing it here.
    fn remember_value<'a>(&'a self, args: &'a Value, name: &str) -> Option<&'a Value> {
        match &self.inner.binding {
            ArgumentBinding::Input(_) => None,
            ArgumentBinding::Schema => args.get(name),
            ArgumentBinding::Named { .. } | ArgumentBinding::Custom(_) => {
                let field = self.input_schema()["properties"].get(name)?;
                // An integer JSON literal can be bound to a float parameter.
                if field["type"] == "number" {
                    return None;
                }
                match args.get(name) {
                    None => field.get("default"),
                    Some(Value::Null) if self.null_uses_default(name) => field.get("default"),
                    other => other,
                }
            }
        }
    }

    fn null_uses_default(&self, name: &str) -> bool {
        matches!(self.inner.binding, ArgumentBinding::Custom(_))
            && self
                .input_schema()
                .get("properties")
                .and_then(|fields| fields.get(name))
                .is_some_and(|field| field.get("default").is_some())
    }

    /// Include the defaults the tool will use, without changing the original
    /// arguments stored for audit, replay or the application's gate.
    #[doc(hidden)]
    pub fn show_defaults(&self, arguments: &Value, message: &mut String) {
        if let Some(details) = self.default_summary(arguments) {
            message.push('\n');
            message.push_str(&details);
        }
    }

    fn default_summary(&self, arguments: &Value) -> Option<String> {
        if !matches!(
            self.inner.binding,
            ArgumentBinding::Custom(_) | ArgumentBinding::Named { .. }
        ) {
            return None;
        }
        let properties = self.input_schema().get("properties")?.as_object()?;
        let defaults = properties
            .iter()
            .filter_map(|(name, field)| {
                let value = field.get("default")?;
                match arguments.get(name) {
                    None => (),
                    Some(Value::Null) if self.null_uses_default(name) => (),
                    _ => return None,
                }
                let shown = preview(value.to_string(), APPROVAL_MESSAGE_CHARS / 3);
                Some(format!("{name}={shown} (default)"))
            })
            .collect::<Vec<_>>();
        (!defaults.is_empty()).then(|| preview(defaults.join(", "), APPROVAL_MESSAGE_CHARS / 2))
    }

    /// Runs the tool. Calling it on the built-in `ask_user` is an error: the engine carries
    /// that tool out itself.
    pub fn call(
        &self,
        cx: ToolContext,
        arguments: Value,
    ) -> BoxFuture<'static, ToolResult<ToolOutput>> {
        let cx = if self.inner.binding.typed() {
            cx.without_preparation()
        } else {
            cx
        };
        self.call_for_attempt(cx, arguments)
    }

    /// Consume the same input that the engine checked for this attempt.
    #[doc(hidden)]
    pub fn call_for_attempt(
        &self,
        cx: ToolContext,
        arguments: Value,
    ) -> BoxFuture<'static, ToolResult<ToolOutput>> {
        if let Err(error) = self.ensure_arguments(&arguments, &cx) {
            return futures::future::ready(Err(ToolError::new(error.message()))).boxed();
        }
        match &self.inner.kind {
            ToolKind::Function(call) => call(cx, arguments),
            ToolKind::AskUser { .. } => futures::future::ready(Err(ToolError::new(
                "`ask_user` is carried out by the engine and cannot be called as a function",
            )))
            .boxed(),
        }
    }

    /// `Some(wait)` when this is the built-in `ask_user`: `None` = the model picks, `Some(b)` =
    /// fixed.
    #[doc(hidden)]
    #[must_use]
    pub fn ask_user_wait(&self) -> Option<Option<bool>> {
        match self.inner.kind {
            ToolKind::AskUser { wait } => Some(wait),
            ToolKind::Function(_) => None,
        }
    }
}

impl fmt::Debug for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tool")
            .field("name", &self.inner.name)
            .finish_non_exhaustive()
    }
}

/// The first paragraph of a description: its lines up to the first blank one, each trimmed and
/// joined by a space. A doc comment's later paragraphs are for the model, not for the question.
pub(crate) fn first_paragraph(description: &str) -> String {
    description
        .lines()
        .map(str::trim)
        .skip_while(|line| line.is_empty())
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The names in the schema's `required` list, in order: the order an `approval()` message
/// shows the values in. The parsed arguments are a map sorted by key, so the order the model
/// wrote them in is gone; the schema's list is the order the tool declared.
fn required_order(schema: &Value) -> Vec<String> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map_or_default(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn approval_message(
    lead: &str,
    order: &[String],
    arguments: &Value,
    skip: impl Fn(&str, &Value) -> bool,
) -> String {
    let shown = |value: &Value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let values: Vec<String> = match arguments {
        Value::Object(map) => {
            let declared = order.iter().filter_map(|name| map.get(name));
            let others = map
                .iter()
                .filter(|(name, value)| !order.contains(name) && !skip(name, value))
                .map(|(_, value)| value);
            declared.chain(others).map(shown).collect()
        }
        Value::Null => Vec::new(),
        other => vec![shown(other)],
    };
    if values.is_empty() {
        lead.to_owned()
    } else {
        format!("{lead}: {}", values.join(", "))
    }
}

fn preview(message: String, limit: usize) -> String {
    if message.chars().count() <= limit {
        message
    } else {
        let mut preview: String = message.chars().take(limit - 1).collect();
        preview.push('…');
        preview
    }
}

/// Lets `.tool(x)` and `.tools([x, y])` take what `#[tool]` generates as well as a [`Tool`].
pub trait IntoTool {
    /// The tool.
    fn into_tool(self) -> Tool;
}

impl IntoTool for Tool {
    fn into_tool(self) -> Tool {
        self
    }
}

impl<F: Fn() -> Tool> IntoTool for F {
    fn into_tool(self) -> Tool {
        self()
    }
}

/// Reserved: only an agent with skills gets tools with these names, and a client tool or a
/// toolset tool with one of them refuses the run (api.md "스킬").
pub const RESERVED_TOOL_NAMES: [&str; 2] = ["read_skill", "read_skill_file"];

/// The framework's tool that hands a task to a sub-agent (subagents.md "선언"). An agent with
/// sub-agents gets it, so none of that agent's own tools may have this name
/// (`Agent::build()` refuses it), and a client tool or a toolset tool with it refuses the run.
pub const DELEGATE_TOOL_NAME: &str = "delegate_task";

/// The framework's own tools (api.md "들어 있는 도구").
pub mod tools {
    use serde_json::{Value, json};

    use super::{IntoTool, Tool, ToolKind};

    /// The built-in tool with which a model asks a person. The model picks `wait` unless it
    /// is fixed with [`always_wait`](AskUser::always_wait) or
    /// [`never_wait`](AskUser::never_wait).
    #[must_use]
    pub fn ask_user() -> AskUser {
        AskUser { wait: None }
    }

    /// The `ask_user` tool, before it is given to an agent.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AskUser {
        wait: Option<bool>,
    }

    impl AskUser {
        /// Every question waits for its answer: the run ends on it.
        #[must_use]
        pub fn always_wait(mut self) -> Self {
            self.wait = Some(true);
            self
        }

        /// No question waits: the run goes on and reads the answer later.
        #[must_use]
        pub fn never_wait(mut self) -> Self {
            self.wait = Some(false);
            self
        }
    }

    impl IntoTool for AskUser {
        fn into_tool(self) -> Tool {
            let mut properties = json!({
                "question": { "type": "string", "description": "The question, for the person to read." },
                "choices": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Answers the person can pick from.",
                },
            });
            if self.wait.is_none() {
                properties["wait"] = json!({
                    "type": "boolean",
                    "description": "true: stop and wait for the answer. false: go on; the answer arrives later.",
                });
            }
            let schema: Value = json!({
                "type": "object",
                "properties": properties,
                "required": ["question"],
            });
            // The wording a model is told is the engine's; this is a plain placeholder.
            Tool::new(
                "ask_user".into(),
                "Ask the person a question.".into(),
                schema,
                ToolKind::AskUser { wait: self.wait },
            )
        }
    }
}

/// What a tool, a gate and a toolset's credential function read about the call. Cheap to
/// clone.
#[derive(Clone)]
pub struct ToolContext {
    pub(crate) parts: Arc<ToolContextParts>,
    // Every clone of one call shares its sequence of artifact writes.
    pub(crate) file_index: Arc<AtomicU32>,
}

/// The typed arguments bound by a tool adapter for one authorization and execution.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct ToolPreparation {
    attempt: Arc<Attempt>,
    /// The member selected by the engine for dispatch. Independent of the
    /// adapter's argument slot and its authorization fingerprint.
    pub member: Option<Arc<crate::ToolsetTool>>,
}

#[derive(Default)]
struct Attempt {
    arguments: OnceLock<PreparedArguments>,
    no_retry: AtomicBool,
}

enum PreparedArguments {
    // Input<T> belongs to one attempt. A Mutex lets a gate borrow a Send-only
    // type synchronously and the body later take ownership without a clone.
    Input(Box<dyn Any + Send + Sync>),
    Adapter {
        value: Box<dyn Any + Send + Sync>,
        fingerprint: String,
    },
}

impl ToolPreparation {
    #[doc(hidden)]
    #[must_use]
    pub fn forbids_unknown_retry(&self) -> bool {
        self.attempt.no_retry.load(Ordering::Relaxed)
    }

    fn input<T: Send + 'static>(&self) -> Option<MutexGuard<'_, Option<Input<T>>>> {
        let PreparedArguments::Input(slot) = self.attempt.arguments.get()? else {
            return None;
        };
        slot.downcast_ref::<Mutex<Option<Input<T>>>>()?
            .try_lock()
            .ok()
    }

    /// Store the arguments and their fingerprint once.
    pub fn set<T: Any + Send + Sync>(&self, value: T, fingerprint: String) -> bool {
        self.attempt
            .arguments
            .set(PreparedArguments::Adapter {
                value: Box::new(value),
                fingerprint,
            })
            .is_ok()
    }

    /// The particular arguments the gate checked.
    #[must_use]
    pub fn get<T: Any + Send + Sync>(&self) -> Option<&T> {
        let PreparedArguments::Adapter { value, .. } = self.attempt.arguments.get()? else {
            return None;
        };
        value.downcast_ref()
    }

    /// The durable fingerprint of the checked arguments.
    #[must_use]
    pub fn fingerprint(&self) -> Option<&str> {
        let PreparedArguments::Adapter { fingerprint, .. } = self.attempt.arguments.get()? else {
            return None;
        };
        Some(fingerprint)
    }
}

/// What a [`ToolContext`] holds. Built by the engine, and by tests.
#[derive(Clone)]
#[non_exhaustive]
pub struct ToolContextParts {
    /// The pinned provider and model for file policy checks.
    pub model: Option<String>,
    /// The original call site across delegations.
    pub origin: crate::CallOrigin,
    /// The named conversation or independent operation in which the tool runs.
    pub scope: ExecutionScope,
    /// The run that runs the call.
    pub run_id: RunId,
    /// The agent that made the call.
    pub agent: AgentKey,
    /// Who asked for the run that made the call.
    pub requested_by: Option<Author>,
    /// The answerer, or who gave the remembered approval. `None` when a gate opened it.
    pub approved_by: Option<Author>,
    /// Host-bound connection, never supplied by the model.
    pub connection: Option<ToolConnection>,
    /// Host-bound execution destination.
    pub target: Option<ToolTarget>,
    /// The call.
    pub tool_call_id: ToolCallId,
    /// The person's answer, when the tool's gate asked with `PermissionDecision::input`.
    pub input: Option<Value>,
    /// The application's state put into the Runtime with `.data(value)`.
    pub data: DataMap,
    /// Trips when the run is being stopped.
    pub cancel: CancellationToken,
    /// What the engine does for a running tool. `None` in a gate check and in tests.
    pub host: Option<Arc<dyn ToolHost>>,
    /// Private to tool adapters. The engine shares it between authorization and execution.
    #[doc(hidden)]
    pub preparation: ToolPreparation,
    /// The parent of a sub-agent's run: set by the engine only (subagents.md).
    pub subagent_parent: Option<SubagentParent>,
    /// Independent task address, if any.
    pub team: Option<crate::TeamLink>,
    /// Verified public question of a root task, if linked at submission.
    pub task_source: Option<crate::TaskSource>,
}

impl ToolContextParts {
    /// Parts for a call of `agent` in a run, with nobody who asked or approved, no input, no
    /// data, a token that is not cancelled, and no host.
    #[must_use]
    pub fn new(
        scope: ExecutionScope,
        run_id: RunId,
        agent: AgentKey,
        tool_call_id: ToolCallId,
    ) -> Self {
        Self {
            origin: crate::CallOrigin::direct(&scope, &agent),
            model: None,
            scope,
            run_id,
            agent,
            requested_by: None,
            approved_by: None,
            connection: None,
            target: None,
            tool_call_id,
            input: None,
            data: DataMap::new(),
            cancel: CancellationToken::new(),
            host: None,
            preparation: ToolPreparation::default(),
            subagent_parent: None,
            team: None,
            task_source: None,
        }
    }
}

impl fmt::Debug for ToolContextParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolContextParts")
            .field("scope", &self.scope)
            .field("run_id", &self.run_id)
            .field("agent", &self.agent)
            .field("tool_call_id", &self.tool_call_id)
            .finish_non_exhaustive()
    }
}

impl ToolContext {
    /// Make an unknown result of this attempt final. Call before returning
    /// [`ToolError::unknown`] or [`crate::ToolsetCallError::Unknown`] if the
    /// service may have acted but its reply cannot safely authorize a retry.
    ///
    /// The runtime records the unknown result without resending the call or
    /// opening a retry question, including for idempotent tools. This only
    /// restricts retries. It grants no permission and cannot change a success.
    /// Clones of this context share the decision. A worker lost before the
    /// result is stored and a separate new call still follow the usual rules.
    pub fn forbid_unknown_retry(&self) {
        self.preparation()
            .attempt
            .no_retry
            .store(true, Ordering::Relaxed);
    }

    /// The verified source. A private journal may have an originating conversation.
    #[must_use]
    pub fn origin(&self) -> &crate::CallOrigin {
        &self.parts.origin
    }

    /// Verify how the current invocation started. Pass its registered name
    /// (`set__member` for a toolset) and the arguments delivered to the tool.
    /// The built-in host follows only as far as the invocation's original
    /// turn. It does not scan past outcomes or the task's journal.
    /// Use [`Self::recheck_grant`] before acting on a remembered approval.
    pub async fn inspect_admission(
        &self,
        name: &str,
        arguments: &Value,
    ) -> ToolResult<ToolAdmission> {
        self.inspect(|host| host.inspect_admission(self, name, arguments))
            .await
    }

    /// Inspect this running call using its registered name (`set__member` for
    /// a toolset) and the JSON arguments supplied to the tool. A mismatch,
    /// missing history, a gate check or an inactive attempt fails the read.
    ///
    /// The runtime checks for a different call already marked unknown for
    /// the same agent, requester, account, owner, tool and arguments. It looks
    /// only in this task's turns or, outside a task, this run and the chain
    /// it continues. An unrelated request in the same thread is excluded.
    ///
    /// This read does not change retry policy, prevent concurrent dispatch,
    /// attest an external result or replace [`Self::recheck_grant`]. Apply
    /// application permissions and remote idempotency separately.
    pub async fn inspect_attempt(&self, name: &str, arguments: &Value) -> ToolResult<ToolAttempt> {
        self.inspect(|host| host.inspect_attempt(self, name, arguments))
            .await
    }

    pub(crate) async fn inspect<'a, T: 'a>(
        &'a self,
        query: impl FnOnce(&'a dyn ToolHost) -> BoxFuture<'a, ToolResult<T>>,
    ) -> ToolResult<T> {
        use futures::future::{Either, select};

        let host = self
            .parts
            .host
            .as_ref()
            .ok_or_else(|| ToolError::new("attempt checks require a running tool"))?;
        match select(self.cancelled(), query(host.as_ref())).await {
            Either::Right((result, _)) if !self.is_cancelled() => result,
            _ => Err(ToolError::stopped("the tool was stopped")),
        }
    }

    /// Check the remembered approval this running tool actually used.
    ///
    /// The runtime looks up the original grant again. A revoked, expired, changed
    /// or replaced grant fails the check, as do cancellation and an unavailable
    /// store or host. An open gate or one-time approval used no grant and succeeds.
    /// This does not grant access, re-run a gate or authorize a different operation.
    ///
    /// Check after slow preparation, just before an external action, and again
    /// before disclosing private results. If a request may already have reached
    /// the service, withhold the result and reconcile it without resending.
    pub async fn recheck_grant(&self) -> ToolResult<()> {
        use futures::future::{Either, select};

        let host = self
            .parts
            .host
            .as_ref()
            .ok_or_else(|| ToolError::new("grant checks require a running tool"))?;
        match select(self.cancelled(), host.recheck_grant()).await {
            Either::Right((result, _)) if !self.is_cancelled() => result,
            _ => Err(ToolError::stopped("the tool was stopped")),
        }
    }

    /// Committed and pending activity snapshots in the current execution scope, in creation order.
    pub async fn activities(&self, kind: &str) -> ToolResult<Vec<(MessageId, JsonObject)>> {
        let host = self
            .parts
            .host
            .as_ref()
            .ok_or_else(|| ToolError::new("activities require a running tool"))?;
        host.activities(kind).await
    }
    /// The conversation ID, or `None` for an independent execution.
    #[must_use]
    pub fn conversation_id(&self) -> Option<&crate::ThreadId> {
        self.scope().conversation_id()
    }

    /// The root run of the independent operation, if any.
    #[must_use]
    pub fn standalone_root(&self) -> Option<&RunId> {
        self.scope().standalone_root()
    }

    /// A context from its parts.
    #[must_use]
    pub fn new(parts: ToolContextParts) -> Self {
        Self {
            parts: Arc::new(parts),
            file_index: Arc::default(),
        }
    }

    /// The preparation shared by the gate and body of this attempt.
    #[doc(hidden)]
    #[must_use]
    pub fn preparation(&self) -> &ToolPreparation {
        &self.parts.preparation
    }

    /// A direct call has its own arguments even when it reuses another call's context.
    #[doc(hidden)]
    #[must_use]
    pub fn without_preparation(&self) -> Self {
        Self {
            parts: Arc::new(ToolContextParts {
                preparation: ToolPreparation::default(),
                ..(*self.parts).clone()
            }),
            file_index: self.file_index.clone(),
        }
    }

    /// The named conversation or independent operation in which the tool runs.
    #[must_use]
    pub fn scope(&self) -> &ExecutionScope {
        &self.parts.scope
    }

    /// The run that runs the call.
    #[must_use]
    pub fn run_id(&self) -> &RunId {
        &self.parts.run_id
    }

    /// The agent that made the call.
    #[must_use]
    pub fn agent(&self) -> &AgentKey {
        &self.parts.agent
    }

    /// Who asked for the run that made the call. A tool that acts for someone checks its
    /// permission against this.
    #[must_use]
    pub fn requested_by(&self) -> Option<&Author> {
        self.parts.requested_by.as_ref()
    }

    /// The person who approved the call, or who gave the remembered approval that let it
    /// through. `None` when a gate opened it.
    #[must_use]
    pub fn approved_by(&self) -> Option<&Author> {
        self.parts.approved_by.as_ref()
    }

    /// Connection bound to this attempt, if any.
    #[must_use]
    pub fn connection(&self) -> Option<&ToolConnection> {
        self.parts.connection.as_ref()
    }

    /// Fixed destination bound to this attempt, if any.
    #[must_use]
    pub fn target(&self) -> Option<&ToolTarget> {
        self.parts.target.as_ref()
    }

    /// The address of the independent team task. Check the requesting user's
    /// access before reading application data from its owning conversation.
    #[must_use]
    pub fn team(&self) -> Option<&crate::TeamLink> {
        self.parts.team.as_ref()
    }

    /// The root task's original question, in the conversation identified by
    /// [`Self::team`]. The model cannot set this address.
    #[must_use]
    pub fn task_source(&self) -> Option<&crate::TaskSource> {
        self.parts.task_source.as_ref()
    }

    /// Parent of a synchronous delegation.
    #[must_use]
    pub fn subagent_parent(&self) -> Option<&SubagentParent> {
        self.parts.subagent_parent.as_ref()
    }

    /// The call.
    #[must_use]
    pub fn tool_call_id(&self) -> &ToolCallId {
        &self.parts.tool_call_id
    }

    /// The person's answer when the tool's gate asked with `PermissionDecision::input`.
    #[must_use]
    pub fn input(&self) -> Option<&Value> {
        self.parts.input.as_ref()
    }

    /// The application's state of type `T`, put into the Runtime with `.data(value)`.
    ///
    /// # Panics
    ///
    /// When no value of type `T` was put in; the message names the type. [`try_data`]
    /// does not panic.
    ///
    /// [`try_data`]: Self::try_data
    #[must_use]
    pub fn data<T: Send + Sync + 'static>(&self) -> &T {
        // A missing value is a mistake in the application's setup, found on the first call;
        // api.md has `cx.data::<T>()` return the value itself.
        self.try_data::<T>().unwrap_or_else(|| {
            panic!(
                "no value of type `{}` was given to the Runtime with `.data(..)`",
                std::any::type_name::<T>()
            )
        })
    }

    /// The application's state of type `T`, or `None` when none was put in.
    #[must_use]
    pub fn try_data<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.parts.data.get::<T>()
    }

    /// Leaves a question and returns at once; the run goes on (api.md "기다리지 않고 묻는다").
    /// An error without a host (in a gate check, or in a test that built the context).
    pub fn post_question(&self, question: Question) -> BoxFuture<'_, ToolResult<PostedQuestion>> {
        match &self.parts.host {
            Some(host) => host.post_question(self, question),
            None => futures::future::ready(Err(ToolError::new(
                "this tool context cannot post questions: it has no host",
            )))
            .boxed(),
        }
    }

    /// Whether the run is being stopped.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.parts.cancel.is_cancelled()
    }

    /// Resolves when the run is being stopped. A tool that waits on something should wait on
    /// this too.
    pub fn cancelled(&self) -> BoxFuture<'_, ()> {
        self.parts.cancel.cancelled().boxed()
    }

    /// Sends progress to the clients watching the thread while the tool works. Ignored
    /// without a host.
    pub fn emit(&self, event: ToolEvent) {
        if let Some(host) = &self.parts.host {
            host.emit(self, event);
        }
    }
}

impl fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolContext")
            .field("scope", &self.parts.scope)
            .field("run_id", &self.parts.run_id)
            .field("agent", &self.parts.agent)
            .field("tool_call_id", &self.parts.tool_call_id)
            .finish_non_exhaustive()
    }
}

/// Progress a tool may send while it works: an activity, the thread's shared state, or the
/// application's own event (requirement O1).
#[derive(Debug, Clone, PartialEq)]
pub enum ToolEvent {
    /// The thread's shared state, whole.
    State(Value),
    /// An activity message appears or is replaced.
    Activity {
        /// The activity message.
        message: MessageId,
        /// Its type.
        kind: String,
        /// What it shows.
        content: JsonObject,
    },
    /// An activity message changes by a JSON Patch on its content.
    ActivityPatch {
        /// The activity message.
        message: MessageId,
        /// Its type.
        kind: String,
        /// The JSON Patch (RFC 6902).
        patch: Vec<Value>,
    },
    /// The application's own event.
    Custom {
        /// Its name.
        name: String,
        /// Its value.
        value: Value,
    },
}

/// What the engine does for a running tool.
pub trait ToolHost: Send + Sync + 'static {
    /// Persist an intent before the first external file write of this tool.
    #[doc(hidden)]
    fn guard_file_write(&self) -> BoxFuture<'_, ToolResult<()>> {
        Box::pin(async { Err(ToolError::new("file writes require an active runtime")) })
    }

    /// Check the current invocation. A host that implements full inspection
    /// may provide a less expensive path for this subset.
    fn inspect_admission<'a>(
        &'a self,
        cx: &'a ToolContext,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, ToolResult<ToolAdmission>> {
        Box::pin(async move { Ok(self.inspect_attempt(cx, name, arguments).await?.admission) })
    }

    /// Read only this active attempt after checking its binding and history.
    fn inspect_attempt<'a>(
        &'a self,
        _cx: &'a ToolContext,
        _name: &'a str,
        _arguments: &'a Value,
    ) -> BoxFuture<'a, ToolResult<ToolAttempt>> {
        Box::pin(async {
            Err(ToolError::new(
                "attempt checks are unavailable on this host",
            ))
        })
    }

    /// Revalidate only the approval originally reused for this execution.
    /// Hosts that cannot establish that decision fail closed.
    fn recheck_grant(&self) -> BoxFuture<'_, ToolResult<()>> {
        Box::pin(async { Err(ToolError::new("grant checks are unavailable on this host")) })
    }

    fn activities<'a>(
        &'a self,
        _kind: &'a str,
    ) -> BoxFuture<'a, ToolResult<Vec<(MessageId, JsonObject)>>> {
        Box::pin(async {
            Err(ToolError::new(
                "activity reads are unavailable on this host",
            ))
        })
    }
    /// Stores a question that does not wait, with its card, and returns its id.
    fn post_question<'a>(
        &'a self,
        cx: &'a ToolContext,
        question: Question,
    ) -> BoxFuture<'a, ToolResult<PostedQuestion>>;

    /// Sends a tool's progress to the clients watching the thread.
    fn emit(&self, cx: &ToolContext, event: ToolEvent);
}

/// Required application data supplied by the Runtime to a tool.
///
/// A `Data<T>` parameter shares the value registered with `.data(value)`.
/// It is absent from model input, approval arguments and stored tool schemas.
/// For optional data use [`ToolContext::try_data`].
pub struct Data<T>(Arc<T>);

impl<T> Data<T> {
    /// Wrap a value for a direct call to a function preserved by `#[tool(factory = ...)]`.
    /// Register the unwrapped value with the Runtime for agent-driven calls.
    #[must_use]
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }
}

impl<T> Clone for Data<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> std::ops::Deref for Data<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T: Send + Sync + 'static> Data<T> {
    /// Used by the macro, including direct test calls without a Runtime.
    #[doc(hidden)]
    pub fn from_context(cx: &ToolContext) -> ToolResult<Self> {
        cx.parts
            .data
            .values
            .get(&TypeId::of::<T>())
            .and_then(|value| Arc::clone(value).downcast::<T>().ok())
            .map(Self)
            .ok_or_else(|| {
                ToolError::new(format!(
                    "missing Runtime data of type `{}`",
                    std::any::type_name::<T>()
                ))
            })
    }
}

/// Values by type, shared by every tool call of a Runtime. Cheap to clone.
#[derive(Clone, Default)]
pub struct DataMap {
    values: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl DataMap {
    /// An empty map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a value. A second value of the same type replaces the first.
    #[must_use]
    pub fn with<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        Arc::make_mut(&mut self.values).insert(TypeId::of::<T>(), Arc::new(value));
        self
    }

    /// The value of type `T`, if there is one.
    #[must_use]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.values
            .get(&TypeId::of::<T>())
            .and_then(|value| value.as_ref().downcast_ref::<T>())
    }
}

impl fmt::Debug for DataMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataMap")
            .field("values", &self.values.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agent::Agent;

    #[test]
    fn tool_targets_are_unambiguous_and_do_not_change_the_model_schema() {
        let target = ToolTarget::new("github", "org-7/repo-42/user-3").unwrap();
        assert_eq!(target.as_str(), "local:v1:github:org-7/repo-42/user-3");
        assert!(crate::limits::check_toolset_account(target.as_str()).is_err());
        let plain = send_mail();
        let bound = plain.clone().with_target(target.clone());
        assert_eq!(bound.target(), Some(&target));
        assert_eq!(plain.target(), None);
        assert_eq!(bound.spec(), plain.spec());
        for bad in [
            "",
            " ",
            "x:y",
            "user name",
            "/x",
            "x/",
            "x//y",
            "x/../y",
            "x?",
        ] {
            assert!(ToolTarget::new("svc", bad).is_err(), "{bad}");
            assert!(ToolTarget::new(bad, "id").is_err(), "{bad}");
        }
        let max = crate::limits::MAX_ACCOUNT_LEN - "local:v1:svc:".len();
        assert!(ToolTarget::new("svc", &"x".repeat(max)).is_ok());
        assert!(ToolTarget::new("svc", &"x".repeat(max + 1)).is_err());
    }

    #[test]
    fn unknown_retry_is_restricted_only_for_the_shared_attempt() {
        let first = context(DataMap::default());
        let next = first.without_preparation();
        assert!(!first.preparation().forbids_unknown_retry());
        first.clone().forbid_unknown_retry();
        first.forbid_unknown_retry();
        assert!(first.preparation().forbids_unknown_retry());
        assert!(!next.preparation().forbids_unknown_retry());
        assert!(
            !context(DataMap::default())
                .preparation()
                .forbids_unknown_retry()
        );
    }

    fn context(data: DataMap) -> ToolContext {
        ToolContext::new(ToolContextParts {
            requested_by: Some(Author::user("1")),
            data,
            ..ToolContextParts::new(
                "t-1".into(),
                "r-1".into(),
                "assistant".into(),
                "call-1".into(),
            )
        })
    }

    #[test]
    fn artifact_sequence_belongs_to_one_tool_call() {
        let call = context(DataMap::default());
        assert_eq!(call.clone().file_index.fetch_add(1, Ordering::Relaxed), 0);
        assert_eq!(
            call.without_preparation()
                .file_index
                .fetch_add(1, Ordering::Relaxed),
            1
        );
        assert_eq!(call.file_index.load(Ordering::Relaxed), 2);
        assert_eq!(
            context(DataMap::default())
                .file_index
                .load(Ordering::Relaxed),
            0
        );
    }

    fn send_mail() -> Tool {
        Tool::builder("send_mail")
            .description("메일을 보낸다.")
            .input_schema(json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string" },
                    "subject": { "type": "string" },
                    "body": { "type": "string" },
                },
                "required": ["to", "subject", "body"],
            }))
            .function(|_cx, arguments| async move {
                Ok::<_, ToolError>(format!(
                    "{}에게 보냈다",
                    arguments["to"].as_str().unwrap_or("")
                ))
            })
            .approval()
    }

    fn search() -> Tool {
        Tool::builder("search")
            .description("Search.")
            .input_schema(json!({ "type": "object" }))
            .function(|_cx, _arguments| async { Ok::<_, ToolError>("found") })
    }

    struct Docs {
        name: &'static str,
    }

    #[test]
    fn a_function_tool_runs_and_returns_its_output() {
        let tool = send_mail();
        let output = futures::executor::block_on(tool.call(
            context(DataMap::new()),
            json!({ "to": "team@example.com", "subject": "", "body": "" }),
        ))
        .unwrap();
        assert_eq!(output.content, "team@example.com에게 보냈다");
        assert_eq!(tool.name(), "send_mail");
        assert_eq!(tool.spec().name, "send_mail");
    }

    #[test]
    fn a_tool_without_a_gate_is_open() {
        assert_eq!(
            search().check(&json!({}), &context(DataMap::new())),
            PermissionDecision::Open
        );
    }

    #[test]
    fn a_gate_sees_the_arguments() {
        let transfer = Tool::builder("transfer")
            .description("Send money.")
            .input_schema(json!({ "type": "object" }))
            .function(|_cx, _arguments| async { Ok::<_, ToolError>("sent") })
            .gate(|arguments, _cx| match arguments["amount"].as_u64() {
                Some(amount) if amount > 10_000_000 => PermissionDecision::deny("too much"),
                Some(amount) if amount > 100_000 => {
                    PermissionDecision::approval(format!("{amount}원을 보낼까요?"))
                }
                _ => PermissionDecision::Open,
            });
        let cx = context(DataMap::new());
        assert_eq!(
            transfer.check(&json!({ "amount": 5 }), &cx),
            PermissionDecision::Open
        );
        assert_eq!(
            transfer.check(&json!({ "amount": 200_000 }), &cx),
            PermissionDecision::approval("200000원을 보낼까요?")
        );
        assert_eq!(
            transfer.check(&json!({ "amount": 20_000_000 }), &cx),
            PermissionDecision::deny("too much")
        );
    }

    #[test]
    fn an_approval_tool_asks_with_its_description_and_argument_values() {
        let gate = send_mail().check(
            &json!({ "to": "team@example.com", "subject": "취소", "body": "내일 회의는 없다", "cc": 3 }),
            &context(DataMap::new()),
        );
        assert_eq!(
            gate,
            PermissionDecision::approval(
                "메일을 보낸다: team@example.com, 취소, 내일 회의는 없다, 3"
            )
        );
        let PermissionDecision::Approval(ask) = send_mail().check(
            &json!({ "to": "x".repeat(300), "subject": "", "body": "" }),
            &context(DataMap::new()),
        ) else {
            unreachable!()
        };
        assert_eq!(ask.message.chars().count(), 200);
        assert!(ask.message.ends_with('…'));
    }

    #[test]
    fn approval_and_a_gate_together_give_the_stricter_in_either_order() {
        let gated = |tool: Tool| {
            tool.gate(|arguments, _cx| match arguments["to"].as_str() {
                Some("ceo@example.com") => PermissionDecision::deny("not to the CEO"),
                Some("") => PermissionDecision::input("to whom?", json!({ "type": "string" })),
                _ => PermissionDecision::Open,
            })
        };
        let cx = context(DataMap::new());
        for tool in [
            gated(send_mail()),
            gated(send_mail().gate(|_, _| PermissionDecision::Open)).approval(),
        ] {
            let asked = tool.check(
                &json!({ "to": "team@example.com", "subject": "s", "body": "b" }),
                &cx,
            );
            assert!(
                matches!(asked, PermissionDecision::Approval(_)),
                "{asked:?}"
            );
            assert_eq!(
                tool.check(
                    &json!({ "to": "ceo@example.com", "subject": "s", "body": "b" }),
                    &cx
                ),
                PermissionDecision::deny("not to the CEO")
            );
            assert!(matches!(
                tool.check(&json!({ "to": "", "subject": "s", "body": "b" }), &cx),
                PermissionDecision::Input(_)
            ));
        }
    }

    #[test]
    fn a_tool_has_a_gate_when_it_was_given_one_or_approval() {
        assert!(!search().has_gate());
        assert!(search().gate(|_, _| PermissionDecision::Open).has_gate());
        assert!(search().approval().has_gate());
        assert!(
            search()
                .gate(|_, _| PermissionDecision::Open)
                .approval()
                .has_gate()
        );
    }

    #[test]
    fn an_approval_tool_asks_with_the_first_paragraph_of_its_description() {
        let tool = Tool::builder("send_mail").description("메일을 보낸다.\n같은 tool call로는 한 번만 나간다.\n\n받는 사람은 팀 주소여야 한다.\n\n   \n본문은 짧게 쓴다.").input_schema(json!({ "type": "object", "required": ["to"] })).function(|_cx, _arguments| async { Ok::<_, ToolError>("sent") })
        .approval();
        assert_eq!(
            tool.check(
                &json!({ "to": "team@example.com" }),
                &context(DataMap::new())
            ),
            PermissionDecision::approval(
                "메일을 보낸다. 같은 tool call로는 한 번만 나간다: team@example.com"
            )
        );
    }

    #[test]
    fn idempotent_is_off_unless_declared() {
        assert!(!search().is_idempotent());
        assert!(search().idempotent().is_idempotent());
    }

    #[test]
    fn a_tool_and_a_function_item_both_go_into_tools() {
        let agent = Agent::builder("assistant")
            .model("qwen3.7-plus")
            .tool(
                Tool::builder("lookup")
                    .description("Look up.")
                    .input_schema(json!({ "type": "object" }))
                    .function(|_cx, _a| async { Ok::<_, ToolError>("x") }),
            )
            .tools([send_mail, search])
            .build()
            .unwrap();
        let names: Vec<&str> = agent.tools().iter().map(Tool::name).collect();
        assert_eq!(names, ["lookup", "send_mail", "search"]);
    }

    #[test]
    fn data_is_found_by_type() {
        let cx = context(
            DataMap::new()
                .with(Docs { name: "first" })
                .with(Docs { name: "second" })
                .with(7_u32),
        );
        assert_eq!(cx.data::<Docs>().name, "second");
        assert_eq!(*cx.data::<u32>(), 7);
    }

    #[test]
    fn missing_data_is_none_from_try_data() {
        let cx = context(DataMap::new());
        assert!(cx.try_data::<Docs>().is_none());
    }

    #[test]
    #[should_panic(expected = "Docs")]
    fn missing_data_panics_from_data_naming_the_type() {
        let cx = context(DataMap::new());
        let _ = cx.data::<Docs>();
    }

    #[test]
    fn post_question_without_a_host_is_an_error() {
        let cx = context(DataMap::new());
        let result = futures::executor::block_on(cx.post_question(Question::new("어느 날?")));
        assert!(result.is_err());
    }

    #[test]
    fn ask_user_offers_wait_unless_it_is_fixed() {
        let free = tools::ask_user().into_tool();
        assert_eq!(free.name(), "ask_user");
        assert_eq!(free.ask_user_wait(), Some(None));
        assert!(free.input_schema()["properties"].get("wait").is_some());
        assert!(free.input_schema()["properties"].get("question").is_some());
        assert!(free.input_schema()["properties"].get("choices").is_some());

        let waits = tools::ask_user().always_wait().into_tool();
        assert_eq!(waits.ask_user_wait(), Some(Some(true)));
        assert!(waits.input_schema()["properties"].get("wait").is_none());
        assert_eq!(
            tools::ask_user().never_wait().into_tool().ask_user_wait(),
            Some(Some(false))
        );
        assert_eq!(search().ask_user_wait(), None);

        let called = futures::executor::block_on(free.call(context(DataMap::new()), json!({})));
        assert!(called.is_err());
    }

    #[test]
    fn tool_context_debug_does_not_print_data() {
        let cx = context(DataMap::new().with(Docs {
            name: "secret-value",
        }));
        let printed = format!("{cx:?}");
        assert!(printed.contains("call-1"));
        assert!(!printed.contains("secret-value"));
    }

    #[test]
    fn a_string_value_output_is_not_quoted() {
        assert_eq!(ToolOutput::from(json!("맑음")).content, "맑음");
        assert_eq!(ToolOutput::from(json!({ "a": 1 })).content, r#"{"a":1}"#);
        assert_eq!(
            ToolOutput::json(&json!({ "a": 1 })).unwrap().content,
            r#"{"a":1}"#
        );
    }

    #[test]
    fn a_tool_sees_whether_the_run_is_being_stopped() {
        let cx = context(DataMap::new());
        assert!(!cx.is_cancelled());
        cx.parts.cancel.cancel();
        assert!(cx.is_cancelled());
        futures::executor::block_on(cx.cancelled());
    }

    #[test]
    fn a_tool_call_parses_its_arguments_on_request() {
        let call = ToolCall {
            id: "call-1".into(),
            name: "search".into(),
            arguments: r#"{"query": "봄"}"#.into(),
            runs_on: RunsOn::Server,
            toolset: None,
            account: None,
            account_owner: None,
            target: None,
        };
        assert_eq!(call.arguments_json().unwrap(), json!({ "query": "봄" }));
        let broken = ToolCall {
            arguments: "{not json".into(),
            ..call
        };
        assert!(broken.arguments_json().is_err());
    }

    #[test]
    fn a_tool_output_built_with_new_equals_the_literal() {
        assert_eq!(
            ToolOutput::new("3 results"),
            ToolOutput {
                content: "3 results".into(),
                activity: None,
                attachments: Vec::new(),
                model_files: Vec::new(),
            }
        );
    }

    #[test]
    fn a_tool_selects_delivery_and_model_files_independently_of_activity() {
        let csv = FileRef::new("csv", 2, "월별.csv", "text/csv", 310).unwrap();
        let png = FileRef::new("png", 1, "preview.png", "image/png", 72).unwrap();
        let output = ToolOutput::new("12 months")
            .attachment(csv.clone())
            .with_activity("done".into(), "export", JsonObject::new())
            .model_file(png.clone());
        assert_eq!(output.attachments, [csv]);
        assert_eq!(output.model_files, [png]);
        assert_eq!(output.content, "12 months");
        assert_eq!(output.activity.unwrap().0, "done");
    }

    #[test]
    fn a_tool_call_built_with_setters_equals_the_literal() {
        assert_eq!(
            ToolCall::new("c-1", "github__create_issue", "{}")
                .runs_on(RunsOn::Toolset)
                .toolset("github")
                .account("work")
                .account_owner(Author::user("1")),
            ToolCall {
                id: ToolCallId::from("c-1"),
                name: "github__create_issue".into(),
                arguments: "{}".into(),
                runs_on: RunsOn::Toolset,
                toolset: Some("github".into()),
                account: Some("work".into()),
                account_owner: Some(Author::user("1")),
                target: None,
            }
        );
        assert_eq!(ToolCall::new("c-1", "search", "{}").runs_on, RunsOn::Server);
    }

    #[test]
    fn a_tool_builder_fills_the_defaults() {
        let tool =
            Tool::builder("ping").function(|_cx, _arguments| async { Ok::<_, ToolError>("pong") });
        assert_eq!(tool.name(), "ping");
        assert_eq!(tool.description(), "");
        let schema = json!({ "type": "object", "properties": {} });
        assert_eq!(tool.input_schema(), &schema);
        let spec = tool.spec();
        assert_eq!((spec.description.as_str(), &spec.parameters), ("", &schema));
        let output =
            futures::executor::block_on(tool.call(context(DataMap::new()), json!({}))).unwrap();
        assert_eq!(output.content, "pong");
    }

    #[test]
    fn an_approval_tool_without_a_description_asks_to_run_it_by_name() {
        let tool = Tool::builder("wipe")
            .function(|_cx, _arguments| async { Ok::<_, ToolError>("done") })
            .approval();
        let gate = tool.check(&json!({ "path": "/tmp" }), &context(DataMap::new()));
        assert_eq!(gate, PermissionDecision::approval("Run wipe?"));
        let grouped = ToolGroup::new("files", "File operations", vec![tool]).into_tools();
        let gate = grouped[0].check(&json!({ "path": "/tmp" }), &context(DataMap::new()));
        assert_eq!(gate, PermissionDecision::approval("Run files__wipe?"));
    }
}

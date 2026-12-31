//! Toolsets: the tools of a tool server outside, offered to an agent (skills-and-toolsets.md
//! "toolset", "규칙"; api.md "toolset").
//!
//! The framework reads the list, fixes it for the run, passes every call through the gates,
//! sends it, and handles the failures. `McpToolset` (crate `stonetread-mcp`) and the test
//! double `ScriptedToolset` implement [`Toolset`].

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) mod policy;
pub use policy::ToolsetPolicy;

use crate::FileRef;
use crate::agent::RunStart;
use crate::error::{Error, ErrorCode, Result};
use crate::gate::PermissionDecision;
use crate::id::Author;
use crate::tool::{ToolContext, ToolEffect};

/// A tool as its server describes it. The toolset's gate receives this.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolsetTool {
    // Only a trusted host can bind this. Raw server listings are untrusted.
    #[serde(skip)]
    pub(crate) host_effect: ToolEffect,
    // Only the private run snapshot may restore this host restriction.
    #[serde(skip)]
    pub(crate) no_retry: bool,
    // Host policy. A remote listing can never opt in through JSON.
    #[serde(skip)]
    pub(crate) observe_only: bool,
    name: String,
    description: String,
    input_schema: Value,
    #[serde(default)]
    annotations: ToolAnnotations,
    #[serde(default)]
    idempotent: bool,
}

impl ToolsetTool {
    /// Starts a tool as its server describes it, by its bare name (without the toolset's
    /// prefix).
    pub fn builder(name: impl Into<String>) -> ToolsetToolBuilder {
        ToolsetToolBuilder {
            tool: Self {
                host_effect: ToolEffect::Unknown,
                no_retry: false,
                observe_only: false,
                name: name.into(),
                description: String::new(),
                input_schema: crate::model::no_arguments_schema(),
                annotations: ToolAnnotations::default(),
                idempotent: false,
            },
        }
    }

    /// The original server declaration, without private retry metadata.
    #[doc(hidden)]
    #[must_use]
    pub fn for_gate(&self) -> Self {
        Self {
            no_retry: false,
            ..self.clone()
        }
    }

    /// Shorten an overlong listing without losing host policy.
    #[doc(hidden)]
    #[must_use]
    pub fn with_description(mut self, description: String) -> Self {
        self.description = description;
        self
    }

    /// The declaration seen by a run's model and gate. Normalize before
    /// comparing a fresh listing, without changing direct discovery.
    #[doc(hidden)]
    #[must_use]
    pub fn for_run(mut self) -> Self {
        use crate::limits::MAX_TOOLSET_DESCRIPTION_BYTES;
        if self.description.len() > MAX_TOOLSET_DESCRIPTION_BYTES {
            let marker = format!(
                " [Cut: the description was {} bytes.]",
                self.description.len()
            );
            let end = self
                .description
                .floor_char_boundary(MAX_TOOLSET_DESCRIPTION_BYTES - marker.len());
            self.description = format!("{}{marker}", &self.description[..end]);
        }
        self
    }

    /// What the server says about the tool.
    #[must_use]
    pub fn annotations(mut self, annotations: ToolAnnotations) -> Self {
        self.annotations = annotations;
        self
    }

    /// Whether it may be run again once when its result is unknown. Set by the toolset from
    /// its `.idempotent([..])`.
    #[must_use]
    pub fn idempotent(mut self, yes: bool) -> Self {
        self.idempotent = yes;
        self
    }

    /// Bind a trusted host's classification, independently of server hints and permissions.
    #[must_use]
    pub fn effect(mut self, effect: ToolEffect) -> Self {
        self.host_effect = effect;
        self
    }

    /// The host's declaration. No MCP annotation supplies it.
    #[must_use]
    pub fn declared_effect(&self) -> ToolEffect {
        self.host_effect
    }

    /// The bare name, as the server names it.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The server's description.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// A JSON Schema for the arguments.
    #[must_use]
    pub fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    /// What the server says about the tool. Not trusted.
    #[must_use]
    pub fn hints(&self) -> &ToolAnnotations {
        &self.annotations
    }

    /// Whether it may be run again once when its result is unknown.
    #[must_use]
    pub fn is_idempotent(&self) -> bool {
        self.idempotent
    }
}

/// The question an approval asks when it has nothing more to say: "Run {name}?". The toolset
/// default's message, and a server tool's whose description is empty.
pub(crate) fn run_question(name: &str) -> String {
    format!("Run {name}?")
}

/// Builds a [`ToolsetTool`]. Without `.description(..)` the description is empty; without
/// `.input_schema(..)` the tool takes no arguments (`{"type": "object", "properties": {}}`).
#[derive(Debug, Clone)]
pub struct ToolsetToolBuilder {
    tool: ToolsetTool,
}

impl ToolsetToolBuilder {
    /// For a toolset that forbids retries, wait for a host observation if
    /// the reply to a one-time, owner-approved task call is lost.
    /// The host may reconcile the original attempt, but nobody can approve
    /// a resend. A per-call [`ToolContext::forbid_unknown_retry`] still
    /// ends the attempt immediately, without waiting for an observation.
    #[must_use]
    pub fn observe_only_on_unknown(mut self) -> Self {
        self.tool.observe_only = true;
        self
    }

    /// Set the host's effect declaration for this tool.
    #[must_use]
    pub fn effect(mut self, effect: ToolEffect) -> Self {
        self.tool.host_effect = effect;
        self
    }

    /// The server's description.
    #[must_use]
    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.tool.description = text.into();
        self
    }

    /// A JSON Schema for the arguments.
    #[must_use]
    pub fn input_schema(mut self, schema: Value) -> Self {
        self.tool.input_schema = schema;
        self
    }

    /// The tool, with no hints and not idempotent. `.annotations(..)` and `.idempotent(..)`
    /// on the value set those. Nothing is checked here.
    #[must_use]
    pub fn build(self) -> ToolsetTool {
        self.tool
    }
}

/// What the server says about a tool (MCP's hints). Not trusted: a value for the gate
/// function to look at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolAnnotations {
    /// `readOnlyHint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// `destructiveHint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive: Option<bool>,
    /// `idempotentHint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent: Option<bool>,
    /// `openWorldHint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world: Option<bool>,
}

impl ToolAnnotations {
    /// No hint given.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `readOnlyHint`.
    #[must_use]
    pub fn read_only(mut self, yes: bool) -> Self {
        self.read_only = Some(yes);
        self
    }

    /// `destructiveHint`.
    #[must_use]
    pub fn destructive(mut self, yes: bool) -> Self {
        self.destructive = Some(yes);
        self
    }

    /// `idempotentHint`.
    #[must_use]
    pub fn idempotent(mut self, yes: bool) -> Self {
        self.idempotent = Some(yes);
        self
    }

    /// `openWorldHint`.
    #[must_use]
    pub fn open_world(mut self, yes: bool) -> Self {
        self.open_world = Some(yes);
        self
    }
}

/// The tools of a toolset as read for one run.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolsetListing {
    /// The tools, already narrowed to the ones the application chose.
    pub tools: Vec<ToolsetTool>,
    /// The MCP revision agreed with the server; it goes into the agent snapshot.
    pub revision: Option<String>,
    /// The server did not answer, and this is the last list this process read.
    pub stale: bool,
}

impl ToolsetListing {
    /// These tools, read fresh, with no MCP revision.
    pub fn new<I>(tools: I) -> Self
    where
        I: IntoIterator<Item = ToolsetTool>,
    {
        Self {
            tools: tools.into_iter().collect(),
            revision: None,
            stale: false,
        }
    }

    /// The MCP revision agreed with the server.
    #[must_use]
    pub fn revision(mut self, revision: impl Into<String>) -> Self {
        self.revision = Some(revision.into());
        self
    }

    /// The server did not answer, and this is the last list this process read.
    #[must_use]
    pub fn stale(mut self, yes: bool) -> Self {
        self.stale = yes;
        self
    }
}

/// One call to send.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolsetCall {
    /// The tool's bare name.
    pub tool: String,
    /// The arguments.
    pub arguments: Value,
}

/// What a sent call came back with.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolsetOutput {
    /// Text as it is, structured content as JSON; already cut to the size limit, saying so.
    pub content: String,
    /// The server said the tool failed. The content still goes to the model.
    pub is_error: bool,
    /// Candidates for the final answer, subject to the host's publication checks.
    pub attachments: Vec<FileRef>,
    /// Files for the model to read with this result.
    pub model_files: Vec<FileRef>,
}

impl ToolsetOutput {
    /// What a call came back with, the tool not failed.
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            attachments: Vec::new(),
            model_files: Vec::new(),
        }
    }

    /// Offer a file for delivery with the answer, independently of what the model reads.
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

    /// The server said the tool failed. The content still goes to the model.
    #[must_use]
    pub fn is_error(mut self, yes: bool) -> Self {
        self.is_error = yes;
        self
    }
}

/// Why a call has no result. Each maps to one rule of skills-and-toolsets.md "규칙".
#[derive(Debug, Clone, PartialEq)]
pub enum ToolsetCallError {
    /// It could not be sent: the call did not happen. `TOOLSET_UNAVAILABLE`.
    NotSent(String),
    /// The credentials were refused, also after asking the application again.
    /// `TOOLSET_UNAUTHORIZED`.
    Unauthorized(String),
    /// The server says the tool does not exist. `TOOLSET_TOOL_CHANGED`.
    ToolChanged(String),
    /// It was sent, and no answer came in time or the connection dropped. The call becomes
    /// `unknown`; there is no code.
    Unknown(String),
}

impl ToolsetCallError {
    /// The code the call's error is recorded with. `None` for `Unknown`.
    #[must_use]
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::NotSent(_) => Some(ErrorCode::ToolsetUnavailable),
            Self::Unauthorized(_) => Some(ErrorCode::ToolsetUnauthorized),
            Self::ToolChanged(_) => Some(ErrorCode::ToolsetToolChanged),
            Self::Unknown(_) => None,
        }
    }

    /// The message. It is shown to the model and to people, so an implementation must put no
    /// URL, header or credential in it.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::NotSent(message)
            | Self::Unauthorized(message)
            | Self::ToolChanged(message)
            | Self::Unknown(message) => message,
        }
    }
}

/// Checks a toolset's name: 1 to [`MAX_TOOLSET_NAME_LEN`](crate::limits::MAX_TOOLSET_NAME_LEN)
/// characters of `A-Z a-z 0-9 _ -`, the first one a letter or `_`, no `__`, and not ending in
/// `_`. A toolset tool is offered to the model as `{toolset}__{tool}` (api.md "toolset"), which
/// must be a name a model can take (`limits::is_model_tool_name`): a name that ends in `_` would
/// split back wrongly (`gh_` + `search` is `gh___search`), and a longer name leaves no room for
/// a tool's name. `INVALID_ARGUMENT` otherwise.
pub fn check_toolset_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains("__") || name.ends_with('_') {
        return Err(Error::invalid_argument(format!(
            "toolset name `{name}` must not be empty, contain `__` or end in `_`"
        )));
    }
    let first_fits = name
        .bytes()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_');
    let chars_fit = name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if !(first_fits && chars_fit) {
        return Err(Error::invalid_argument(format!(
            "toolset name `{name}` must be letters, digits, `_` and `-`, the first one a letter or `_`"
        )));
    }
    if name.len() > crate::limits::MAX_TOOLSET_NAME_LEN {
        return Err(Error::invalid_argument(format!(
            "a toolset's name is at most {} characters, not {}",
            crate::limits::MAX_TOOLSET_NAME_LEN,
            name.len()
        )));
    }
    Ok(())
}

/// The toolset and the tool of a name a model sees (`{toolset}__{tool}`), split at the first
/// `__`. `None` when the name has no `__`, or either part is empty. Since a toolset's name
/// passes [`check_toolset_name`] (`Agent::build()` checks it), the first `__` is the one the
/// framework put there, whatever the tool's own name holds.
#[must_use]
pub fn split_toolset_tool(name: &str) -> Option<(&str, &str)> {
    let (toolset, tool) = name.split_once("__")?;
    (!toolset.is_empty() && !tool.is_empty()).then_some((toolset, tool))
}

/// A tool server's tools, as an agent's tools.
pub trait Toolset: Send + Sync + 'static {
    /// The toolset's name; a tool is offered to the model as `{name}__{tool}`. Must not
    /// contain `__`.
    fn name(&self) -> &str;

    /// An exact pre-listing member restriction enforced by the implementation.
    /// Unrestricted and unknown sets default to a wildcard for authorization.
    #[doc(hidden)]
    fn selected_members(&self) -> Option<std::collections::BTreeSet<String>> {
        None
    }

    /// The label of the account it acts on. Written on the tool call when the call is gated,
    /// shown in the question, and compared again before an approved call runs.
    /// The `local:v1:` prefix belongs to [`crate::ToolTarget`] and is rejected here.
    fn account(&self) -> Option<&str> {
        None
    }

    /// The account's owner. Without `may_answer`, only they may approve its calls.
    fn account_owner(&self) -> Option<&Author> {
        None
    }

    /// An additional destination fixed by the host, independent of the connection.
    fn target(&self) -> Option<&crate::ToolTarget> {
        None
    }

    /// The tools, read when the agent is put together for a run. `Err`: no list could be had,
    /// not even an earlier one; the run starts without this toolset and its snapshot says so.
    /// `ToolChanged` never comes from listing, and `Unknown` from listing is treated like
    /// `NotSent`: either way no list could be had.
    fn list_tools<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ToolsetListing, ToolsetCallError>>;

    /// The declared rules for the engine and the inventory. An opaque gate
    /// leaves this unset and is evaluated through `gate` instead.
    fn declared_policy(&self) -> Option<&ToolsetPolicy> {
        None
    }

    /// Check declarations while building an agent, before listing any tools.
    fn check_policy(&self) -> Result<()> {
        if let Some(policy) = self.declared_policy() {
            policy.validate(self.name(), None)?;
        }
        Ok(())
    }

    /// Stable declarative settings to compare on takeover; no credentials.
    fn policy_fingerprint(&self) -> Result<String> {
        ToolsetPolicy::fingerprint(
            self.declared_policy(),
            None,
            &std::collections::HashSet::new(),
        )
    }

    /// Verify explicitly requested members after the engine has filtered the remote list.
    fn check_listing(&self, _tools: &[ToolsetTool]) -> Result<()> {
        Ok(())
    }

    /// An additional constraint applied after the original policy, including stale listings.
    fn requires_approval(&self) -> bool {
        false
    }

    /// May the engine ever send a call again after an unknown outcome?
    /// The default preserves the tool's retry and approval rules. Returning
    /// false prevents replay even on recovery or an approved retry.
    /// By default an unknown is final. Individual members can opt into
    /// [`ToolsetToolBuilder::observe_only_on_unknown`] for host reconciliation.
    fn allows_unknown_retry(&self) -> bool {
        true
    }

    /// May this member be retried after losing its reply?
    /// The default uses the whole toolset's decision. A toolset that narrows
    /// individual members must also preserve any set-wide prohibition.
    fn allows_unknown_retry_for(&self, _member: &str) -> bool {
        self.allows_unknown_retry()
    }

    /// The toolset's own gate. The default asks for approval on every call, with the message
    /// "Run {toolset}__{tool}?".
    fn gate(
        &self,
        tool: &ToolsetTool,
        _arguments: &Value,
        _cx: &ToolContext,
    ) -> PermissionDecision {
        PermissionDecision::approval(run_question(&format!("{}__{}", self.name(), tool.name())))
    }

    /// Sends one call. Asking the application for credentials, the retry after a 401, the
    /// time limit of a call and a reopened session all happen in here.
    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, std::result::Result<ToolsetOutput, ToolsetCallError>>;
}

impl<T: Toolset + ?Sized> Toolset for std::sync::Arc<T> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn selected_members(&self) -> Option<std::collections::BTreeSet<String>> {
        (**self).selected_members()
    }

    fn account(&self) -> Option<&str> {
        (**self).account()
    }

    fn account_owner(&self) -> Option<&Author> {
        (**self).account_owner()
    }
    fn target(&self) -> Option<&crate::ToolTarget> {
        (**self).target()
    }

    fn list_tools<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ToolsetListing, ToolsetCallError>> {
        (**self).list_tools(start)
    }

    fn declared_policy(&self) -> Option<&ToolsetPolicy> {
        (**self).declared_policy()
    }

    fn check_policy(&self) -> Result<()> {
        (**self).check_policy()
    }

    fn policy_fingerprint(&self) -> Result<String> {
        (**self).policy_fingerprint()
    }

    fn check_listing(&self, tools: &[ToolsetTool]) -> Result<()> {
        (**self).check_listing(tools)
    }
    fn requires_approval(&self) -> bool {
        (**self).requires_approval()
    }
    fn allows_unknown_retry(&self) -> bool {
        (**self).allows_unknown_retry()
    }
    fn allows_unknown_retry_for(&self, member: &str) -> bool {
        (**self).allows_unknown_retry_for(member)
    }

    fn gate(&self, tool: &ToolsetTool, args: &Value, cx: &ToolContext) -> PermissionDecision {
        (**self).gate(tool, args, cx)
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, std::result::Result<ToolsetOutput, ToolsetCallError>> {
        (**self).call(call, cx)
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;
    use serde_json::json;

    use super::*;
    use crate::tool::ToolContextParts;

    struct Notion;

    impl Toolset for Notion {
        fn name(&self) -> &'static str {
            "notion"
        }

        fn list_tools<'a>(
            &'a self,
            _start: &'a RunStart,
        ) -> BoxFuture<'a, std::result::Result<ToolsetListing, ToolsetCallError>> {
            futures::future::ready(Ok(ToolsetListing {
                tools: vec![
                    ToolsetTool::builder("search")
                        .description("Search pages.")
                        .input_schema(json!({}))
                        .build(),
                ],
                revision: None,
                stale: false,
            }))
            .boxed()
        }

        fn call<'a>(
            &'a self,
            _call: ToolsetCall,
            _cx: &'a ToolContext,
        ) -> BoxFuture<'a, std::result::Result<ToolsetOutput, ToolsetCallError>> {
            futures::future::ready(Err(ToolsetCallError::NotSent("down".into()))).boxed()
        }
    }

    fn context() -> ToolContext {
        ToolContext::new(ToolContextParts::new(
            "t-1".into(),
            "r-1".into(),
            "assistant".into(),
            "call-1".into(),
        ))
    }

    #[test]
    fn the_default_gate_asks_for_approval() {
        let tool = ToolsetTool::builder("create_page")
            .description("Create a page.")
            .input_schema(json!({}))
            .build();
        assert_eq!(
            Notion.gate(&tool, &serde_json::json!({}), &context()),
            PermissionDecision::approval("Run notion__create_page?")
        );
        assert_eq!(Notion.account(), None);
        assert_eq!(Notion.account_owner(), None);
    }

    #[test]
    fn a_toolset_name_is_not_empty_has_no_double_underscore_and_does_not_end_in_one() {
        for good in ["notion", "my_notion", "_notion", "gh2"] {
            check_toolset_name(good).unwrap();
        }
        check_toolset_name(&"n".repeat(61)).unwrap();
        check_toolset_name("notion-work").unwrap();
        for bad in [
            "",
            "my__notion",
            "gh_",
            "__",
            &"n".repeat(62),
            "1notion",
            "-notion",
            "my notion",
            "files.ext",
            "노션",
        ] {
            assert_eq!(
                check_toolset_name(bad).unwrap_err().code(),
                ErrorCode::InvalidArgument,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_toolset_tool_name_splits_back() {
        for (toolset, tool) in [
            ("notion", "search"),
            ("github", "create__issue"),
            ("github", "_private"),
            ("my_notion", "fetch_page"),
            ("_notion", "a"),
        ] {
            let name = format!("{toolset}__{tool}");
            assert_eq!(split_toolset_tool(&name), Some((toolset, tool)), "{name}");
        }
        assert_eq!(split_toolset_tool("search"), None);
        assert_eq!(split_toolset_tool("__search"), None);
        assert_eq!(split_toolset_tool("notion__"), None);
    }

    #[test]
    fn not_sent_is_toolset_unavailable() {
        assert_eq!(
            ToolsetCallError::NotSent("connection refused".into()).code(),
            Some(ErrorCode::ToolsetUnavailable)
        );
    }

    #[test]
    fn unauthorized_and_tool_changed_have_their_codes() {
        assert_eq!(
            ToolsetCallError::Unauthorized("401".into()).code(),
            Some(ErrorCode::ToolsetUnauthorized)
        );
        assert_eq!(
            ToolsetCallError::ToolChanged("no such tool".into()).code(),
            Some(ErrorCode::ToolsetToolChanged)
        );
    }

    #[test]
    fn unknown_has_no_code() {
        let error = ToolsetCallError::Unknown("timed out".into());
        assert_eq!(error.code(), None);
        assert_eq!(error.message(), "timed out");
    }

    #[test]
    fn a_toolset_tool_keeps_its_hints_and_idempotence() {
        let tool = ToolsetTool::builder("search")
            .description("Search.")
            .input_schema(json!({}))
            .build()
            .annotations(ToolAnnotations {
                read_only: Some(true),
                ..ToolAnnotations::default()
            })
            .idempotent(true);
        assert_eq!(tool.hints().read_only, Some(true));
        assert!(tool.is_idempotent());
        let json = serde_json::to_value(&tool).unwrap();
        assert_eq!(serde_json::from_value::<ToolsetTool>(json).unwrap(), tool);
    }

    #[test]
    fn annotations_a_listing_and_an_output_built_with_setters_equal_the_literal() {
        let hints = ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false);
        assert_eq!(
            hints,
            ToolAnnotations {
                read_only: Some(true),
                destructive: Some(false),
                idempotent: Some(true),
                open_world: Some(false),
            }
        );
        let tool = ToolsetTool::builder("search")
            .description("Search.")
            .input_schema(json!({ "type": "object" }))
            .build();
        assert_eq!(
            ToolsetListing::new([tool.clone()])
                .revision("2025-06-18")
                .stale(true),
            ToolsetListing {
                tools: vec![tool],
                revision: Some("2025-06-18".into()),
                stale: true,
            }
        );
        assert_eq!(
            ToolsetOutput::new("no such file").is_error(true),
            ToolsetOutput {
                content: "no such file".into(),
                is_error: true,
                attachments: Vec::new(),
                model_files: Vec::new(),
            }
        );
    }

    #[test]
    fn a_toolset_can_send_a_screenshot_only_to_the_model() {
        let screen = FileRef::new("screen", 1, "screen.png", "image/png", 57).unwrap();
        let result = ToolsetOutput::new("").model_file(screen.clone());
        assert_eq!(result.model_files, [screen]);
        assert_eq!(result.attachments, []);
        let report = FileRef::new("doc", 1, "report.pdf", "application/pdf", 201).unwrap();
        let result = result.attachment(report.clone());
        assert_eq!(result.attachments, [report]);
        assert_eq!(result.model_files.len(), 1);
    }

    #[test]
    fn a_toolset_tool_builder_fills_the_defaults() {
        let tool = ToolsetTool::builder("search").build();
        assert_eq!(tool.name(), "search");
        assert_eq!(tool.description(), "");
        assert_eq!(
            tool.input_schema(),
            &json!({ "type": "object", "properties": {} })
        );
        assert_eq!(tool.hints(), &ToolAnnotations::default());
        assert!(!tool.is_idempotent());
    }

    #[test]
    fn a_toolset_tool_built_with_setters_reads_back() {
        let schema = json!({ "type": "object", "properties": { "q": { "type": "string" } } });
        let tool = ToolsetTool::builder("search")
            .description("Search the wiki.")
            .input_schema(schema.clone())
            .build();
        assert_eq!(tool.name(), "search");
        assert_eq!(tool.description(), "Search the wiki.");
        assert_eq!(tool.input_schema(), &schema);
    }
}

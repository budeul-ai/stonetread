//! `ScriptedToolset`: a toolset for tests (api.md "테스트용"; skills-and-toolsets.md "`Toolset`
//! trait": "`McpToolset`(8단계)과 `ScriptedToolset`(7단계)이 구현한다").

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use stonetread_core::{
    Author, PermissionDecision, RunStart, ToolContext, ToolEffect, Toolset, ToolsetCall,
    ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetPolicy, ToolsetTool,
};

type ToolsetGateFn = dyn Fn(&ToolsetTool, &Value, &ToolContext) -> PermissionDecision + Send + Sync;

/// A toolset for tests: fixed tools, fixed results, the calls it received. Takes the options
/// `McpToolset` takes (`gate`, `idempotent`, `account`, `account_owner`); without a gate every
/// call asks for approval. Cheap to clone: the clone given to an agent and the one the test
/// keeps share the record of calls.
#[derive(Clone)]
pub struct ScriptedToolset {
    name: String,
    policy: Option<ToolsetPolicy>,
    tools: Vec<ToolsetTool>,
    results: HashMap<String, String>,
    account: Option<String>,
    account_owner: Option<Author>,
    target: Option<stonetread_core::ToolTarget>,
    gate: Option<Arc<ToolsetGateFn>>,
    idempotent: HashSet<String>,
    effects: BTreeMap<String, ToolEffect>,
    calls: Arc<Mutex<Vec<ToolsetCall>>>,
}

impl std::fmt::Debug for ScriptedToolset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedToolset")
            .field("name", &self.name)
            .field("tools", &self.tools.len())
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl ScriptedToolset {
    /// A toolset with this name and no tools; its tools are offered as `{name}__{tool}`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            policy: None,
            tools: Vec::new(),
            results: HashMap::new(),
            account: None,
            account_owner: None,
            target: None,
            gate: None,
            idempotent: HashSet::new(),
            effects: BTreeMap::new(),
            calls: Arc::default(),
        }
    }

    /// A tool with this bare name; its input schema is `{"type": "object"}`.
    #[must_use]
    pub fn tool(mut self, name: impl Into<String>, description: impl Into<String>) -> Self {
        self.tools.push(
            ToolsetTool::builder(name)
                .description(description)
                .input_schema(json!({ "type": "object" }))
                .build(),
        );
        self
    }

    /// What a call of the tool returns: a string as it is, anything else as compact JSON.
    /// Without it the tool returns an empty text.
    #[must_use]
    pub fn returns(mut self, tool: impl Into<String>, result: Value) -> Self {
        let text = match result {
            Value::String(text) => text,
            other => other.to_string(),
        };
        self.results.insert(tool.into(), text);
        self
    }

    /// The label of the account the toolset acts on.
    #[must_use]
    pub fn account(mut self, label: impl Into<String>) -> Self {
        self.account = Some(label.into());
        self
    }

    /// The account's owner: without `may_answer`, only they may approve its calls.
    #[must_use]
    pub fn account_owner(mut self, owner: Author) -> Self {
        self.account_owner = Some(owner);
        self
    }

    /// Bind the scripted tools to one fixed service destination.
    #[must_use]
    pub fn target(mut self, target: stonetread_core::ToolTarget) -> Self {
        self.target = Some(target);
        self
    }

    /// The toolset's gate. Without it every call asks for approval, as an `McpToolset`'s does.
    #[must_use]
    pub fn gate(
        mut self,
        f: impl Fn(&ToolsetTool, &Value, &ToolContext) -> PermissionDecision + Send + Sync + 'static,
    ) -> Self {
        self.gate = Some(Arc::new(f));
        self
    }

    /// The tools that may be run again once on their own when their result is unknown.
    #[must_use]
    pub fn idempotent<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.idempotent.extend(names.into_iter().map(Into::into));
        self
    }

    /// The calls received, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<ToolsetCall> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Declare a tool's effect independently of its gate and retry policy.
    #[must_use]
    pub fn effect(mut self, name: impl Into<String>, effect: ToolEffect) -> Self {
        self.effects.insert(name.into(), effect);
        self
    }
}

impl ScriptedToolset {
    /// Use the same declarative policy as a remote server.
    #[must_use]
    pub fn policy(mut self, policy: ToolsetPolicy) -> Self {
        self.policy = Some(policy);
        self
    }
}

impl Toolset for ScriptedToolset {
    fn name(&self) -> &str {
        &self.name
    }

    fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    fn target(&self) -> Option<&stonetread_core::ToolTarget> {
        self.target.as_ref()
    }

    fn account_owner(&self) -> Option<&Author> {
        self.account_owner.as_ref()
    }

    fn list_tools<'a>(
        &'a self,
        _start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ToolsetListing, ToolsetCallError>> {
        let tools = self.tools.iter().map(|tool| {
            tool.clone()
                .effect(self.effects.get(tool.name()).copied().unwrap_or_default())
                .idempotent(self.idempotent.contains(tool.name()))
        });
        Box::pin(futures::future::ready(Ok(ToolsetListing::new(tools))))
    }

    fn declared_policy(&self) -> Option<&ToolsetPolicy> {
        static ASK: ToolsetPolicy = ToolsetPolicy::ask();
        if self.gate.is_some() {
            None
        } else {
            Some(self.policy.as_ref().unwrap_or(&ASK))
        }
    }

    fn check_policy(&self) -> stonetread_core::Result<()> {
        if self
            .effects
            .keys()
            .any(|name| !self.tools.iter().any(|tool| tool.name() == name))
        {
            return Err(stonetread_core::Error::invalid_argument(
                "effect requires a listed tool",
            ));
        }
        if let Some(policy) = &self.policy {
            if self.gate.is_some() {
                return Err(stonetread_core::Error::invalid_argument(
                    "a toolset cannot combine policy and gate",
                ));
            }
            policy.validate(&self.name, None)?;
        }
        Ok(())
    }

    fn policy_fingerprint(&self) -> stonetread_core::Result<String> {
        let tools: Vec<_> = self.tools.iter().map(|t| t.name().to_owned()).collect();
        ToolsetPolicy::fingerprint_with_effects(
            self.declared_policy(),
            Some(&tools),
            &self.idempotent,
            &self.effects,
        )
    }

    fn gate(&self, tool: &ToolsetTool, args: &Value, cx: &ToolContext) -> PermissionDecision {
        match &self.gate {
            Some(gate) => gate(tool, args, cx),
            // The trait's default, as `McpToolset` has it.
            None => self
                .policy
                .as_ref()
                .unwrap_or(&ToolsetPolicy::ask())
                .evaluate(&self.name, tool, args, false),
        }
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        _cx: &'a ToolContext,
    ) -> BoxFuture<'a, std::result::Result<ToolsetOutput, ToolsetCallError>> {
        let listed = self.tools.iter().any(|tool| tool.name() == call.tool);
        let result = if listed {
            Ok(ToolsetOutput::new(
                self.results.get(&call.tool).cloned().unwrap_or_default(),
            ))
        } else {
            // As a server that says the tool is gone (api.md `TOOLSET_TOOL_CHANGED`).
            Err(ToolsetCallError::ToolChanged(format!(
                "the toolset `{}` has no tool `{}`",
                self.name, call.tool
            )))
        };
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
        Box::pin(futures::future::ready(result))
    }
}

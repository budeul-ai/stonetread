//! `TestToolset`: a `Toolset` whose account, tools, listing and results a
//! test sets and changes between runs; it records every call.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::Value;
use stonetread_core::{
    Author, PermissionDecision, RunStart, ToolContext, Toolset, ToolsetCall, ToolsetCallError,
    ToolsetListing, ToolsetOutput, ToolsetPolicy, ToolsetTool,
};

use super::Hold;

type GateFn = dyn Fn(&ToolsetTool, &Value, &ToolContext) -> PermissionDecision + Send + Sync;

struct State {
    account: Option<&'static str>,
    owner: Option<&'static Author>,
    tools: Vec<ToolsetTool>,
    list_fails: bool,
    allow_unknown_retry: bool,
    results: HashMap<String, Result<ToolsetOutput, ToolsetCallError>>,
    /// Results for the next calls of a tool, used once each before `results`.
    once: HashMap<String, std::collections::VecDeque<Result<ToolsetOutput, ToolsetCallError>>>,
    holds: HashMap<String, Hold>,
    gate: Option<Arc<GateFn>>,
    calls: Vec<ToolsetCall>,
    listed: usize,
}

#[derive(Clone)]
pub struct TestToolset {
    name: String,
    policy: Option<ToolsetPolicy>,
    pub target: Option<stonetread_core::ToolTarget>,
    state: Arc<Mutex<State>>,
}

/// A tool of a toolset with an object schema of these string properties.
pub fn toolset_tool(name: &str, properties: &[&str]) -> ToolsetTool {
    ToolsetTool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(super::tools::schema(properties))
        .build()
}

impl TestToolset {
    pub fn new(name: &str, tools: Vec<ToolsetTool>) -> Self {
        Self {
            name: name.to_owned(),
            policy: None,
            target: None,
            state: Arc::new(Mutex::new(State {
                account: None,
                owner: None,
                tools,
                list_fails: false,
                allow_unknown_retry: true,
                results: HashMap::new(),
                once: HashMap::new(),
                holds: HashMap::new(),
                gate: None,
                calls: Vec::new(),
                listed: 0,
            })),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    #[must_use]
    pub fn account(self, label: &str) -> Self {
        self.set_account(Some(label));
        self
    }

    #[must_use]
    pub fn owner(self, owner: Author) -> Self {
        self.state().owner = Some(Box::leak(Box::new(owner)));
        self
    }

    #[must_use]
    pub fn gate(
        self,
        gate: impl Fn(&ToolsetTool, &Value, &ToolContext) -> PermissionDecision + Send + Sync + 'static,
    ) -> Self {
        self.state().gate = Some(Arc::new(gate));
        self
    }

    /// Changes the account label (leaked: a test's few labels).
    pub fn set_account(&self, label: Option<&str>) {
        self.state().account = label.map(|label| &*Box::leak(label.to_owned().into_boxed_str()));
    }

    /// The next call of `tool` gets this, once.
    pub fn result_once(&self, tool: &str, result: Result<ToolsetOutput, ToolsetCallError>) {
        self.state()
            .once
            .entry(tool.to_owned())
            .or_default()
            .push_back(result);
    }

    pub fn result(&self, tool: &str, result: Result<ToolsetOutput, ToolsetCallError>) {
        self.state().results.insert(tool.to_owned(), result);
    }

    pub fn hold(&self, tool: &str, hold: &Hold) {
        self.state().holds.insert(tool.to_owned(), hold.clone());
    }

    pub fn remove_tool(&self, tool: &str) {
        self.state().tools.retain(|listed| listed.name() != tool);
    }

    pub fn set_schema(&self, tool: &str, schema: &Value) {
        let mut state = self.state();
        for listed in &mut state.tools {
            if listed.name() == tool {
                *listed = ToolsetTool::builder(tool)
                    .description(listed.description())
                    .input_schema(schema.clone())
                    .build();
            }
        }
    }

    pub fn fail_listing(&self, fails: bool) {
        self.state().list_fails = fails;
    }

    pub fn allow_unknown_retry(&self, allow: bool) {
        self.state().allow_unknown_retry = allow;
    }

    pub fn calls(&self) -> Vec<ToolsetCall> {
        self.state().calls.clone()
    }

    pub fn listed(&self) -> usize {
        self.state().listed
    }
}

impl TestToolset {
    /// Use the same declarative policy as a remote server.
    #[must_use]
    pub fn policy(mut self, policy: ToolsetPolicy) -> Self {
        self.policy = Some(policy);
        self
    }
}

impl Toolset for TestToolset {
    fn name(&self) -> &str {
        &self.name
    }

    fn account(&self) -> Option<&str> {
        self.state().account
    }

    fn target(&self) -> Option<&stonetread_core::ToolTarget> {
        self.target.as_ref()
    }

    fn account_owner(&self) -> Option<&Author> {
        self.state().owner
    }

    fn allows_unknown_retry(&self) -> bool {
        self.state().allow_unknown_retry
    }

    fn list_tools<'a>(
        &'a self,
        _start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        let mut state = self.state();
        state.listed += 1;
        let listed = if state.list_fails {
            Err(ToolsetCallError::NotSent("the server is down".into()))
        } else {
            Ok(ToolsetListing::new(state.tools.clone()).revision("2025-06-18"))
        };
        futures::future::ready(listed).boxed()
    }

    fn declared_policy(&self) -> Option<&ToolsetPolicy> {
        static ASK: ToolsetPolicy = ToolsetPolicy::ask();
        if self.state().gate.is_some() {
            None
        } else {
            Some(self.policy.as_ref().unwrap_or(&ASK))
        }
    }

    fn check_policy(&self) -> stonetread_core::Result<()> {
        if let Some(policy) = &self.policy {
            if self.state().gate.is_some() {
                return Err(stonetread_core::Error::invalid_argument(
                    "a toolset cannot combine policy and gate",
                ));
            }
            policy.validate(&self.name, None)?;
        }
        Ok(())
    }

    fn gate(&self, tool: &ToolsetTool, args: &Value, cx: &ToolContext) -> PermissionDecision {
        let gate = self.state().gate.clone();
        match gate {
            Some(gate) => gate(tool, args, cx),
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
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        let (hold, result) = {
            let mut state = self.state();
            state.calls.push(call.clone());
            let once = state
                .once
                .get_mut(&call.tool)
                .and_then(std::collections::VecDeque::pop_front);
            let result = once
                .or_else(|| state.results.get(&call.tool).cloned())
                .unwrap_or_else(|| Ok(ToolsetOutput::new(format!("{} ran", call.tool))));
            (state.holds.get(&call.tool).cloned(), result)
        };
        async move {
            if let Some(hold) = hold {
                hold.wait().await;
            }
            result
        }
        .boxed()
    }
}

//! `TestToolset` (phase 4 brief 4.1): a `Toolset` whose account, tools, listing and results a
//! test sets and changes between runs; it records every call.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::Value;
use stonetread_core::{
    Author, Gate, RunStart, ToolContext, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing,
    ToolsetOutput, ToolsetTool,
};

use super::Hold;

type GateFn = dyn Fn(&ToolsetTool, &ToolContext) -> Gate + Send + Sync;

struct State {
    account: Option<&'static str>,
    owner: Option<&'static Author>,
    tools: Vec<ToolsetTool>,
    list_fails: bool,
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
    state: Arc<Mutex<State>>,
}

/// A tool of a toolset with an object schema of these string properties.
pub fn toolset_tool(name: &str, properties: &[&str]) -> ToolsetTool {
    ToolsetTool::new(
        name,
        format!("The {name} tool."),
        super::tools::schema(properties),
    )
}

impl TestToolset {
    pub fn new(name: &str, tools: Vec<ToolsetTool>) -> Self {
        Self {
            name: name.to_owned(),
            state: Arc::new(Mutex::new(State {
                account: None,
                owner: None,
                tools,
                list_fails: false,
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
        gate: impl Fn(&ToolsetTool, &ToolContext) -> Gate + Send + Sync + 'static,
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
                *listed = ToolsetTool::new(tool, listed.description(), schema.clone());
            }
        }
    }

    pub fn fail_listing(&self, fails: bool) {
        self.state().list_fails = fails;
    }

    pub fn calls(&self) -> Vec<ToolsetCall> {
        self.state().calls.clone()
    }

    pub fn listed(&self) -> usize {
        self.state().listed
    }
}

impl Toolset for TestToolset {
    fn name(&self) -> &str {
        &self.name
    }

    fn account(&self) -> Option<&str> {
        self.state().account
    }

    fn account_owner(&self) -> Option<&Author> {
        self.state().owner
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
            Ok(ToolsetListing {
                tools: state.tools.clone(),
                revision: Some("2025-06-18".into()),
                stale: false,
            })
        };
        futures::future::ready(listed).boxed()
    }

    fn gate(&self, tool: &ToolsetTool, cx: &ToolContext) -> Gate {
        let gate = self.state().gate.clone();
        match gate {
            Some(gate) => gate(tool, cx),
            None => Gate::approval(format!("Run {}__{}?", self.name, tool.name())),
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
                .unwrap_or_else(|| {
                    Ok(ToolsetOutput {
                        content: format!("{} ran", call.tool),
                        is_error: false,
                    })
                });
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

//! The agent loop's parts for the harness: a shared `ScriptedProvider`,
//! fixed agents, a resolver, the application's gate, and the engine's defaults.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use stonetread_core::{
    Agent, AgentBuilder, AgentResolver, AppGateFn, ContextPolicy, DataMap, GateError,
    ModelProvider, OutputSpeed, PermissionDecision, ResolveError, RunStart, ToolCall, ToolContext,
};
use stonetread_engine::EngineBuilder;
use stonetread_model_provider::scripted::ScriptedProvider;

/// What the engines of a harness run their runs with.
#[derive(Clone)]
pub struct Parts {
    pub provider: ScriptedProvider,
    /// Providers after the scripted one.
    pub providers: Vec<Arc<dyn ModelProvider>>,
    pub agents: Vec<Agent>,
    pub resolver: Option<Arc<dyn AgentResolver>>,
    pub gate: Option<Arc<AppGateFn>>,
    pub background: Option<Arc<stonetread_engine::BackgroundTaskPolicyFn>>,
    pub lead_policy: Option<Arc<stonetread_engine::TaskLeadPolicyFn>>,
    pub data: Option<DataMap>,
    pub policy: Option<ContextPolicy>,
    pub speed: Option<OutputSpeed>,
    pub grace: Option<Duration>,
}

impl Parts {
    pub fn new(provider: &ScriptedProvider) -> Self {
        Self {
            provider: provider.clone(),
            providers: Vec::new(),
            agents: Vec::new(),
            resolver: None,
            gate: None,
            background: None,
            lead_policy: None,
            data: None,
            policy: None,
            speed: None,
            grace: None,
        }
    }

    pub fn agent(mut self, agent: Agent) -> Self {
        self.agents.push(agent);
        self
    }

    pub fn resolver(mut self, resolver: Arc<dyn AgentResolver>) -> Self {
        self.resolver = Some(resolver);
        self
    }

    pub fn provider(mut self, provider: Arc<dyn ModelProvider>) -> Self {
        self.providers.push(provider);
        self
    }

    pub fn gate(
        mut self,
        gate: impl Fn(ToolCall, ToolContext) -> Result<PermissionDecision, GateError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        let gate = Arc::new(gate);
        let app: Arc<AppGateFn> = Arc::new(move |call, cx| {
            let decided = gate(call, cx);
            futures::future::ready(decided).boxed()
        });
        self.gate = Some(app);
        self
    }

    pub fn async_gate(mut self, gate: Arc<AppGateFn>) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn data(mut self, data: DataMap) -> Self {
        self.data = Some(data);
        self
    }

    pub fn policy(mut self, policy: ContextPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    pub fn speed(mut self, speed: OutputSpeed) -> Self {
        self.speed = Some(speed);
        self
    }

    pub fn grace(mut self, grace: Duration) -> Self {
        self.grace = Some(grace);
        self
    }

    pub fn apply(&self, builder: EngineBuilder) -> EngineBuilder {
        let mut builder = builder
            .model_provider(Arc::new(self.provider.clone()))
            .background_task_policy(self.background.clone());
        if let Some(policy) = &self.lead_policy {
            builder = builder.task_lead_policy(policy.clone());
        }
        for provider in &self.providers {
            builder = builder.model_provider(provider.clone());
        }
        for agent in &self.agents {
            builder = builder.agent(agent.clone());
        }
        if let Some(resolver) = &self.resolver {
            builder = builder.agent_resolver(resolver.clone());
        }
        if let Some(gate) = &self.gate {
            builder = builder.gate(gate.clone());
        }
        if let Some(data) = &self.data {
            builder = builder.data(data.clone());
        }
        if let Some(policy) = &self.policy {
            builder = builder.context_policy(policy.clone());
        }
        if let Some(speed) = self.speed {
            builder = builder.output_speed(speed);
        }
        if let Some(grace) = self.grace {
            builder = builder.cancel_grace(grace);
        }
        builder
    }
}

/// An agent on the default script (one-agent tests).
pub fn agent(key: &str) -> AgentBuilder {
    Agent::builder(key).model("scripted")
}

/// An agent with a script of its own, `scripted:{key}`.
pub fn agent_own(key: &str) -> AgentBuilder {
    Agent::builder(key).model(format!("scripted:{key}"))
}

/// A resolver whose agents the test can change between runs, counting its calls.
#[derive(Clone, Default)]
pub struct TestResolver {
    pub agents: Arc<Mutex<Vec<Agent>>>,
    /// The next resolve fails with this.
    pub fail_next: Arc<Mutex<Vec<ResolveError>>>,
    pub calls: Arc<Mutex<Vec<RunStart>>>,
}

impl TestResolver {
    pub fn with(agents: Vec<Agent>) -> Arc<Self> {
        let resolver = Self::default();
        *resolver.agents.lock().unwrap() = agents;
        Arc::new(resolver)
    }

    pub fn set(&self, agents: Vec<Agent>) {
        *self.agents.lock().unwrap() = agents;
    }

    pub fn fail_once(&self, error: ResolveError) {
        self.fail_next.lock().unwrap().push(error);
    }

    pub fn resolves(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl AgentResolver for TestResolver {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        self.calls.lock().unwrap().push(start.clone());
        let failed = self.fail_next.lock().unwrap().pop();
        let found = self
            .agents
            .lock()
            .unwrap()
            .iter()
            .find(|agent| agent.key() == start.agent())
            .cloned();
        let result = match (failed, found) {
            (Some(error), _) => Err(error),
            (None, Some(agent)) => Ok(agent),
            (None, None) => Err(ResolveError::not_found(start.agent())),
        };
        futures::future::ready(result).boxed()
    }
}

/// A context source that adds the same instructions and hidden messages at every run, or fails.
#[derive(Clone, Default)]
pub struct TestSource {
    pub instructions: Vec<stonetread_core::Instruction>,
    pub messages: Vec<stonetread_core::Message>,
    pub fails: Option<String>,
    pub calls: Arc<Mutex<usize>>,
}

impl TestSource {
    pub fn called(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

impl stonetread_core::ContextSource for TestSource {
    fn before_run<'a>(
        &'a self,
        _start: &'a RunStart,
    ) -> BoxFuture<'a, Result<stonetread_core::ContextAddition, stonetread_core::ContextError>>
    {
        *self.calls.lock().unwrap() += 1;
        let result = match &self.fails {
            Some(message) => Err(stonetread_core::ContextError::new(message.clone())),
            None => Ok(stonetread_core::ContextAddition::new()
                .instructions(self.instructions.clone())
                .messages(self.messages.clone())),
        };
        futures::future::ready(result).boxed()
    }
}

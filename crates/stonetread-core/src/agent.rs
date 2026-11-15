//! The agent: who answers, with what instructions, model and tools.
//!
//! An agent is put together in code when a run starts, not registered ahead of time. An
//! application whose agents are data (Agent Navigator: an Agent package plus an instance's
//! own settings) builds one from that data for each run, so a change to the data shows
//! in the next run. What a run actually used is kept with the run.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::Error;
use crate::id::{AgentKey, Author};
use crate::model::ModelParams;
use crate::streaming::StreamingConfig;
use crate::tool::Tool;

/// One layer of instructions. An agent's instructions are layers from the most general to
/// the most specific, and a later layer wins where two disagree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instruction {
    /// Where the layer comes from, such as `agent`, `instance` or `project`. The model is
    /// told, so it can say which rule it followed.
    pub source: String,
    pub text: String,
}

impl Instruction {
    pub fn new(source: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            text: text.into(),
        }
    }
}

/// Which of a scope's journal entries a run is given when it starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalRead {
    /// What this agent itself did in the scope's other threads.
    #[default]
    Own,
    /// What any agent did in the scope's other threads.
    Scope,
    /// Nothing.
    None,
}

/// How a run's context is put together and kept small.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextPolicy {
    pub journal: JournalRead,
    /// The most journal entries one run is given. Older ones are left out.
    pub journal_max_entries: usize,
    /// Whether a finished run leaves a digest in the journal: what it was asked and what
    /// it answered, each cut to `digest_max_chars`.
    pub digest: bool,
    pub digest_max_chars: usize,
    /// Compact when a request would fill this much of the model's context window. 0 to 1.
    pub compact_at: f32,
    /// How many of the latest messages compaction leaves as they are.
    pub keep_recent: usize,
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            journal: JournalRead::default(),
            journal_max_entries: 20,
            digest: true,
            digest_max_chars: 600,
            compact_at: 0.75,
            keep_recent: 8,
        }
    }
}

/// Bounds on one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// The most model requests in one run. A run that reaches it fails with
    /// `max_steps_exceeded` rather than loop.
    pub max_steps: u32,
    /// The most tool calls that run at the same time.
    pub max_parallel_tools: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_steps: 24,
            max_parallel_tools: 8,
        }
    }
}

/// An agent, ready to run.
#[derive(Clone)]
pub struct Agent {
    /// Which agent this is. One agent runs once at a time in a thread.
    pub key: AgentKey,
    /// What it is called. Other participants are told this name, and it is how the agent
    /// knows itself in a thread with several agents.
    pub name: String,
    /// How its messages are signed. On the wire: `metadata.author`.
    pub author: Author,
    pub instructions: Vec<Instruction>,
    /// The model, as the model registry names it.
    pub model: String,
    pub params: ModelParams,
    pub tools: Vec<Arc<dyn Tool>>,
    /// How its output is paced. `None` takes the model's setting, then the runtime's.
    pub streaming: Option<StreamingConfig>,
    pub context: ContextPolicy,
    pub limits: Limits,
}

impl Agent {
    /// Starts an agent. `key` is also its name and how it signs, until those are set.
    pub fn builder(key: impl Into<AgentKey>, model: impl Into<String>) -> AgentBuilder {
        let key = key.into();
        AgentBuilder(Agent {
            name: key.as_str().to_owned(),
            author: Author::new(key.as_str()),
            key,
            instructions: Vec::new(),
            model: model.into(),
            params: ModelParams::default(),
            tools: Vec::new(),
            streaming: None,
            context: ContextPolicy::default(),
            limits: Limits::default(),
        })
    }

    /// The agent as data, to keep with a run: everything but the tools' code.
    #[must_use]
    pub fn snapshot(&self) -> Value {
        json!({
            "key": self.key,
            "name": self.name,
            "author": self.author,
            "instructions": self.instructions,
            "model": self.model,
            "params": self.params,
            "tools": self.tools.iter().map(|tool| tool.spec().name).collect::<Vec<_>>(),
            "streaming": self.streaming,
            "context": self.context,
            "limits": self.limits,
        })
    }
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("key", &self.key)
            .field("name", &self.name)
            .field("model", &self.model)
            .field(
                "tools",
                &self
                    .tools
                    .iter()
                    .map(|tool| tool.spec().name)
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// Builds an [`Agent`]. [`build`](Self::build) checks it.
#[derive(Debug, Clone)]
pub struct AgentBuilder(Agent);

impl AgentBuilder {
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.0.name = name.into();
        self
    }

    #[must_use]
    pub fn author(mut self, author: impl Into<Author>) -> Self {
        self.0.author = author.into();
        self
    }

    /// Adds a layer of instructions. Layers added later win over earlier ones.
    #[must_use]
    pub fn instruction(mut self, source: impl Into<String>, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.trim().is_empty() {
            self.0.instructions.push(Instruction::new(source, text));
        }
        self
    }

    #[must_use]
    pub fn params(mut self, params: ModelParams) -> Self {
        self.0.params = params;
        self
    }

    /// Whether the model thinks before it answers.
    #[must_use]
    pub fn thinking(mut self, thinking: bool) -> Self {
        self.0.params.thinking = Some(thinking);
        self
    }

    #[must_use]
    pub fn tool(mut self, tool: impl Tool + 'static) -> Self {
        self.0.tools.push(Arc::new(tool));
        self
    }

    #[must_use]
    pub fn tools(mut self, tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Self {
        self.0.tools.extend(tools);
        self
    }

    #[must_use]
    pub fn streaming(mut self, streaming: StreamingConfig) -> Self {
        self.0.streaming = Some(streaming);
        self
    }

    #[must_use]
    pub fn context(mut self, context: ContextPolicy) -> Self {
        self.0.context = context;
        self
    }

    #[must_use]
    pub fn limits(mut self, limits: Limits) -> Self {
        self.0.limits = limits;
        self
    }

    pub fn build(self) -> Result<Agent, Error> {
        let agent = self.0;
        agent.key.validate()?;
        agent.author.validate()?;
        if agent.model.trim().is_empty() {
            return Err(Error::Invalid("an agent needs a model".into()));
        }
        if agent.limits.max_steps == 0 || agent.limits.max_parallel_tools == 0 {
            return Err(Error::Invalid(
                "an agent's limits must be at least 1".into(),
            ));
        }
        if !(0.1..=1.0).contains(&agent.context.compact_at) {
            return Err(Error::Invalid(
                "`compact_at` must be between 0.1 and 1".into(),
            ));
        }
        let mut names = std::collections::HashSet::new();
        for tool in &agent.tools {
            let name = tool.spec().name;
            if !names.insert(name.clone()) {
                return Err(Error::Invalid(format!(
                    "the agent has two tools named `{name}`"
                )));
            }
        }
        Ok(agent)
    }
}

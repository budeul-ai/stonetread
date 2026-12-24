//! Admission is separate from execution. The task persists the winning limits;
//! the resolver still assembles the agent for each turn.
use super::{invalid, policies};
use futures::{FutureExt, future::BoxFuture};
use std::{
    collections::{HashMap, HashSet},
    panic::AssertUnwindSafe,
    sync::Arc,
    time::Duration,
};
use stonetread_core::{Agent, AgentKey, Author, Collaboration, ResolveError, Result, ThreadId};

/// Explicit authorization for a resolver-backed lead, before a task is stored.
pub type TaskLeadPolicyFn = dyn Fn(
        ThreadId,
        AgentKey,
        Author,
    ) -> BoxFuture<'static, Result<Option<Collaboration>, ResolveError>>
    + Send
    + Sync;

pub(crate) struct Leads {
    registered: HashMap<AgentKey, Collaboration>,
    dynamic: Option<Dynamic>,
}

struct Dynamic {
    fixed: HashSet<AgentKey>,
    policy: Arc<TaskLeadPolicyFn>,
}

impl Leads {
    pub(crate) fn new(
        agents: &[Agent],
        resolved: Vec<(AgentKey, Collaboration)>,
        policy: Option<Arc<TaskLeadPolicyFn>>,
    ) -> Result<Self> {
        Ok(Self {
            registered: policies(agents, resolved)?,
            dynamic: policy.map(|policy| Dynamic {
                fixed: agents.iter().map(|a| a.key().clone()).collect(),
                policy,
            }),
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.registered.is_empty() && self.dynamic.is_none()
    }

    pub(super) async fn resolve(
        &self,
        thread: &ThreadId,
        agent: &AgentKey,
        by: &Author,
        explicit: bool,
        timeout: Option<Duration>,
    ) -> Result<Collaboration> {
        if let Some(policy) = self.registered.get(agent) {
            return Ok(policy.clone());
        }
        // A fixed agent without collaboration and a foreground agent's
        // background target both require explicit static configuration.
        let denied = || invalid("enable collaboration on the team lead");
        let dynamic = self
            .dynamic
            .as_ref()
            .filter(|source| explicit && !source.fixed.contains(agent))
            .ok_or_else(denied)?;
        let lookup = AssertUnwindSafe(async {
            (dynamic.policy)(thread.clone(), agent.clone(), by.clone()).await
        })
        .catch_unwind();
        let result = if let Some(limit) = timeout {
            tokio::time::timeout(limit, lookup)
                .await
                .map_err(|_| ResolveError::new("task lead policy timed out"))?
        } else {
            lookup.await
        };
        let policy = result
            .map_err(|_| ResolveError::new("task lead policy panicked"))??
            .ok_or_else(denied)?;
        policy.validate()?;
        Ok(policy)
    }
}

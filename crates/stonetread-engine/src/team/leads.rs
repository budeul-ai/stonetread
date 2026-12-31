//! Admission is separate from execution. A model command needs an explicit
//! host binding before the dynamic lead's existing collaboration check.
use super::{BackgroundTaskPolicyFn, policies};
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
    fixed: HashSet<AgentKey>,
    dynamic: Option<Arc<TaskLeadPolicyFn>>,
    pub(super) background: Option<Arc<BackgroundTaskPolicyFn>>,
    allow_threadless_tasks: bool,
}

pub(super) async fn lookup<T>(
    timeout: Option<Duration>,
    call: impl Future<Output = Result<Option<T>, ResolveError>>,
) -> Result<Option<T>> {
    let lookup = AssertUnwindSafe(call).catch_unwind();
    let result = if let Some(limit) = timeout {
        tokio::time::timeout(limit, lookup)
            .await
            .map_err(|_| ResolveError::new("task policy timed out"))?
    } else {
        lookup.await
    };
    result
        .map_err(|_| ResolveError::new("task policy panicked"))?
        .map_err(Into::into)
}

impl Leads {
    pub(crate) fn new(
        agents: &[Agent],
        resolved: Vec<(AgentKey, Collaboration)>,
        policy: Option<Arc<TaskLeadPolicyFn>>,
        background: Option<Arc<BackgroundTaskPolicyFn>>,
        allow_threadless_tasks: bool,
    ) -> Result<Self> {
        if allow_threadless_tasks && background.is_none() {
            return Err(stonetread_core::Error::invalid_argument(
                "threadless launches require a background task policy",
            ));
        }
        Ok(Self {
            registered: policies(agents, resolved, background.is_some())?,
            fixed: agents.iter().map(|a| a.key().clone()).collect(),
            dynamic: policy,
            allow_threadless_tasks,
            background,
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.registered.is_empty() && self.dynamic.is_none()
    }

    pub(crate) fn permits_background(
        &self,
        launcher: &AgentKey,
        lead: &AgentKey,
        sourced: bool,
        scope: &stonetread_core::ExecutionScope,
    ) -> bool {
        if scope.conversation_id().is_none() {
            return self.allow_threadless_tasks && self.background.is_some();
        }
        self.background.is_some()
            || ((!sourced || self.fixed.contains(launcher)) && self.registered.contains_key(lead))
    }

    pub(super) async fn resolve(
        &self,
        thread: &ThreadId,
        agent: &AgentKey,
        by: &Author,
        explicit: bool,
        timeout: Option<Duration>,
    ) -> Result<Option<Collaboration>> {
        if let Some(policy) = self.registered.get(agent) {
            return Ok(Some(policy.clone()));
        }
        if self.fixed.contains(agent) || !(explicit || self.background.is_some()) {
            return Ok(None);
        }
        let Some(policy) = &self.dynamic else {
            return Ok(None);
        };
        let permitted = lookup(timeout, async {
            policy(thread.clone(), agent.clone(), by.clone()).await
        })
        .await?;
        if let Some(allowed) = &permitted {
            allowed.validate()?;
        }
        Ok(permitted)
    }
}

//! Plan independent root tasks from a complete, trusted snapshot.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::{Error, MessageId, Result, TaskSnapshot, TaskStatus};

/// One application-defined node and the nodes it depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskNode {
    node: String,
    after: Vec<String>,
    exclusive: Option<String>,
}

impl TaskNode {
    #[must_use]
    pub fn new(node: impl Into<String>) -> Self {
        Self {
            node: node.into(),
            after: Vec::new(),
            exclusive: None,
        }
    }

    /// Add prerequisites. Every prerequisite must finish with a usable result.
    #[must_use]
    pub fn after(mut self, nodes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.after.extend(nodes.into_iter().map(Into::into));
        self
    }

    /// Share one resource with other nodes in this graph, one active root at a time.
    /// The key follows the same identifier rules as node names. Setting it again
    /// replaces the previous key. Only [`Self::after`] creates a dependency.
    #[must_use]
    pub fn exclusive(mut self, resource: impl Into<String>) -> Self {
        self.exclusive = Some(resource.into());
        self
    }
}

/// A validated directed acyclic graph. Node keys use the SDK's identifier
/// rules. Declaration order breaks ties between otherwise runnable nodes.
///
/// The graph never starts, persists, cancels or retries a task. The application
/// commits reservations before submitting them with [`Runtime::start_task`](crate::Runtime::start_task).
/// Rebuild observations from those reservations and the latest [`TaskSnapshot`]s
/// on each update or reconnect. A missing response is still a reservation.
///
/// ```
/// use stonetread::{task::TaskGraph, task::TaskNode, task::TaskObservation, task::TaskAction, TaskStatus};
/// # fn example() -> stonetread::Result<()> {
/// let graph = TaskGraph::new([
///     TaskNode::new("collect"),
///     TaskNode::new("review").after(["collect"]),
/// ])?;
/// let plan = graph.plan([
///     ("collect", TaskObservation::task(TaskStatus::Completed)),
///     ("review", TaskObservation::pending()),
/// ], 1)?;
/// assert_eq!(plan.steps[1].action, TaskAction::Start);
/// # Ok(())
/// # }
/// # example().unwrap();
/// ```
#[derive(Clone, Debug)]
pub struct TaskGraph {
    names: Vec<String>,
    index: BTreeMap<String, usize>,
    parents: Vec<Vec<usize>>,
    order: Vec<usize>,
    // Each resource maps to its first declaration's index. Plans only need a
    // local occupancy bit per index, with no lookups by resource name.
    exclusive: Vec<Option<usize>>,
}

impl TaskGraph {
    /// Reject empty graphs, invalid node or resource keys, duplicate node keys,
    /// missing or repeated dependencies, self-dependencies and cycles.
    /// References can point forward.
    pub fn new(nodes: impl IntoIterator<Item = TaskNode>) -> Result<Self> {
        let nodes: Vec<_> = nodes.into_iter().collect();
        if nodes.is_empty() {
            return Err(Error::invalid_argument(
                "a task graph needs at least one node",
            ));
        }
        let mut index = BTreeMap::new();
        let mut resources = BTreeMap::new();
        let mut exclusive = vec![None; nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            MessageId::from(&node.node).validate()?;
            if let Some(resource) = &node.exclusive {
                MessageId::from(resource).validate()?;
                exclusive[i] = Some(*resources.entry(resource).or_insert(i));
            }
            if index.insert(node.node.clone(), i).is_some() {
                return Err(Error::invalid_argument("duplicate task graph node"));
            }
        }
        let mut parents = vec![Vec::new(); nodes.len()];
        let mut children = vec![Vec::new(); nodes.len()];
        for (child, node) in nodes.iter().enumerate() {
            let mut seen = BTreeSet::new();
            for dependency in &node.after {
                let Some(&parent) = index.get(dependency) else {
                    return Err(Error::invalid_argument("unknown task prerequisite"));
                };
                if parent == child || !seen.insert(parent) {
                    return Err(Error::invalid_argument(
                        "self or duplicate task prerequisite",
                    ));
                }
                parents[child].push(parent);
                children[parent].push(child);
            }
        }
        // Validate once, iteratively. Subsequent plans need only a forward pass.
        let mut remaining: Vec<_> = parents.iter().map(Vec::len).collect();
        let mut ready: VecDeque<_> = (0..nodes.len()).filter(|&i| remaining[i] == 0).collect();
        let mut order = Vec::with_capacity(nodes.len());
        while let Some(i) = ready.pop_front() {
            order.push(i);
            for &child in &children[i] {
                remaining[child] -= 1;
                if remaining[child] == 0 {
                    ready.push_back(child);
                }
            }
        }
        if order.len() != nodes.len() {
            return Err(Error::invalid_argument("cycle in task graph"));
        }
        Ok(Self {
            names: nodes.into_iter().map(|node| node.node).collect(),
            index,
            parents,
            order,
            exclusive,
        })
    }

    /// Whether a key was declared.
    #[must_use]
    pub fn contains(&self, node: &str) -> bool {
        self.index.contains_key(node)
    }

    /// Whether `node` depends on `ancestor`, directly or indirectly. False for
    /// the same node or an unknown key. Check [`Self::contains`] for membership.
    #[must_use]
    pub fn requires(&self, node: &str, ancestor: &str) -> bool {
        let (Some(&start), Some(&target)) = (self.index.get(node), self.index.get(ancestor)) else {
            return false;
        };
        let mut seen = vec![false; self.names.len()];
        let mut visit = vec![start];
        while let Some(i) = visit.pop() {
            for &parent in &self.parents[i] {
                if parent == target {
                    return true;
                }
                if !seen[parent] {
                    seen[parent] = true;
                    visit.push(parent);
                }
            }
        }
        false
    }

    /// Compute one set of actions from exactly one observation per node.
    /// The limit counts reservations and all nonterminal roots, including
    /// approval waits and cancellation requests. Zero pauses new admissions.
    /// A lower limit never cancels an existing task on its own.
    ///
    /// Active nodes hold their [exclusive resource](TaskNode::exclusive) until
    /// confirmed terminal. The first ready, available node for each free key
    /// can start within the limit. This decision covers only this snapshot.
    /// The host must commit reservations against the same revision before submission.
    pub fn plan<K: AsRef<str>>(
        &self,
        observations: impl IntoIterator<Item = (K, TaskObservation)>,
        max_active: usize,
    ) -> Result<TaskPlan> {
        self.evaluate(observations, max_active, false)
    }

    /// Request a stop for every unsettled node. Reapply this intent until
    /// [`TaskPlan::is_settled`] reports confirmed terminal observations.
    pub fn stop_all<K: AsRef<str>>(
        &self,
        observations: impl IntoIterator<Item = (K, TaskObservation)>,
    ) -> Result<TaskPlan> {
        self.evaluate(observations, 0, true)
    }

    fn evaluate<K: AsRef<str>>(
        &self,
        observations: impl IntoIterator<Item = (K, TaskObservation)>,
        max_active: usize,
        stop_all: bool,
    ) -> Result<TaskPlan> {
        let mut roots = BTreeSet::new();
        let mut by_node = vec![None; self.names.len()];
        for (key, observation) in observations {
            let Some(&i) = self.index.get(key.as_ref()) else {
                return Err(Error::invalid_argument("unknown observed node"));
            };
            if let Some(root) = &observation.root
                && !roots.insert(root.clone())
            {
                return Err(Error::invalid_argument("one task bound to multiple nodes"));
            }
            if by_node[i].replace(observation).is_some() {
                return Err(Error::invalid_argument("duplicate observed node"));
            }
        }
        let observations = by_node
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Error::invalid_argument("missing node observation"))?;
        let mut active = 0;
        let mut occupied = vec![false; observations.len()];
        let mut blocked = vec![false; observations.len()];
        let mut satisfied = vec![false; observations.len()];
        let mut steps: Vec<_> = self
            .names
            .iter()
            .zip(&observations)
            .map(|(name, o)| TaskDecision {
                node: name.clone(),
                action: TaskAction::Wait,
                status: o.status(),
                ready: false,
                blocked_by: None,
            })
            .collect();
        // Propagate failure through every descendant in one pass, even when
        // declared in reverse order or a completed result becomes unusable.
        for &i in &self.order {
            let obs = &observations[i];
            let step = &mut steps[i];
            let in_flight = obs.active();
            if in_flight {
                active += 1;
                if let Some(slot) = self.exclusive[i] {
                    occupied[slot] = true;
                }
            }
            let stopped = stop_all || obs.stop;
            if !stopped {
                step.blocked_by = self.parents[i]
                    .iter()
                    .find(|&&p| blocked[p])
                    .map(|&p| self.names[p].clone());
            }
            let prerequisites = self.parents[i].iter().all(|&p| satisfied[p]);
            let successful = obs.status() == Some(TaskStatus::Completed) && obs.usable;
            blocked[i] = stopped || step.blocked_by.is_some() || (obs.terminal() && !successful);
            satisfied[i] = !blocked[i] && successful && prerequisites;
            if obs.terminal() {
                step.action = TaskAction::Settled;
            } else if blocked[i] {
                step.action = if in_flight {
                    TaskAction::Cancel
                } else {
                    TaskAction::Skip
                };
            } else if !in_flight {
                step.ready = prerequisites;
            }
        }
        // Select only after counting later nodes that are already in flight.
        let mut capacity = max_active.saturating_sub(active);
        for (i, (step, obs)) in steps.iter_mut().zip(observations).enumerate() {
            if !step.ready || !obs.available || capacity == 0 {
                continue;
            }
            if let Some(slot) = self.exclusive[i] {
                if occupied[slot] {
                    continue;
                }
                occupied[slot] = true;
            }
            step.action = TaskAction::Start;
            capacity -= 1;
        }
        Ok(TaskPlan { steps, active })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Progress {
    Pending,
    Reserved,
    Task(TaskStatus),
    Skipped,
}

/// Facts supplied by the application. No task instructions or results are copied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskObservation {
    progress: Progress,
    root: Option<String>,
    available: bool,
    usable: bool,
    stop: bool,
}

impl TaskObservation {
    fn new(progress: Progress) -> Self {
        Self {
            progress,
            root: None,
            available: true,
            usable: true,
            stop: false,
        }
    }

    /// No submission has been reserved.
    #[must_use]
    pub fn pending() -> Self {
        Self::new(Progress::Pending)
    }

    /// A start was reserved but its outcome is not known, or the application
    /// is still settling the result. Recover the existing request before reuse.
    #[must_use]
    pub fn reserved() -> Self {
        Self::new(Progress::Reserved)
    }

    /// An observed task status. A completed task releases dependants unless
    /// the application explicitly marks its result [unusable](Self::usable).
    #[must_use]
    pub fn task(status: TaskStatus) -> Self {
        Self::new(Progress::Task(status))
    }

    /// Project a root task's status and ID. The application first verifies
    /// the requester and the association with this node's original receipt.
    pub fn from_snapshot(snapshot: &TaskSnapshot) -> Result<Self> {
        Self::from_root(
            &snapshot.id,
            &snapshot.root_id,
            snapshot.parent_id.as_deref(),
            snapshot.status,
        )
    }

    /// Project the identity fields of a snapshot without loading private text.
    pub fn from_root(
        id: &str,
        root_id: &str,
        parent_id: Option<&str>,
        status: TaskStatus,
    ) -> Result<Self> {
        if parent_id.is_some()
            || id != root_id
            || id.is_empty()
            || crate::task::TeamLink::root_of(id) != id
        {
            return Err(Error::invalid_argument("expected a root task snapshot"));
        }
        MessageId::from(id).validate()?;
        let mut obs = Self::task(status);
        obs.root = Some(id.to_owned());
        Ok(obs)
    }

    /// A node the application has confirmed will never be submitted.
    #[must_use]
    pub fn skipped() -> Self {
        Self::new(Progress::Skipped)
    }

    /// Defer an otherwise ready node without consuming a slot.
    #[must_use]
    pub const fn available(mut self, available: bool) -> Self {
        self.available = available;
        self
    }

    /// Whether a completed outcome may release successors. Cannot turn
    /// a failure, cancellation, expiry or skipped node into a success.
    #[must_use]
    pub const fn usable(mut self, usable: bool) -> Self {
        self.usable = usable;
        self
    }

    /// Supply a persistent stop request for one node. A stop request cannot
    /// by itself confirm the cancellation of a root that may have started.
    #[must_use]
    pub const fn stop(mut self, stop: bool) -> Self {
        self.stop = stop;
        self
    }

    fn status(&self) -> Option<TaskStatus> {
        match self.progress {
            Progress::Task(status) => Some(status),
            _ => None,
        }
    }

    fn active(&self) -> bool {
        self.progress == Progress::Reserved || self.status().is_some_and(|s| !s.is_terminal())
    }

    fn terminal(&self) -> bool {
        self.progress == Progress::Skipped
            || self.status().is_some_and(|status| status.is_terminal())
    }
}

/// What the host should do with one observation.
#[derive(Debug, Clone, Copy, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TaskAction {
    /// Reserve the node atomically before submitting with a stable request ID.
    Start,
    /// Keep observing, or reconcile a reservation whose response was lost.
    Wait,
    /// Request cancellation or reconcile an outstanding reservation. Never
    /// submit a new task to obtain a cancellation handle.
    Cancel,
    /// Record a terminal skip. The node has no outstanding submission.
    Skip,
    /// Keep the confirmed terminal outcome unchanged.
    Settled,
}

/// A single node's next action, in declaration order.
#[derive(Debug, Clone, Eq, PartialEq)]
#[non_exhaustive]
pub struct TaskDecision {
    pub node: String,
    pub action: TaskAction,
    /// The original runtime status, if observed.
    pub status: Option<TaskStatus>,
    /// Pending with satisfied dependencies, even if capacity, availability or
    /// an exclusive resource prevents a start.
    pub ready: bool,
    /// First direct prerequisite that prevents execution, if any.
    pub blocked_by: Option<String>,
}

/// One evaluation. A plan is a recommendation and does not reserve capacity.
#[derive(Debug, Clone, Eq, PartialEq)]
#[non_exhaustive]
pub struct TaskPlan {
    pub steps: Vec<TaskDecision>,
    /// Existing reservations and nonterminal tasks before the proposed starts.
    pub active: usize,
}

impl TaskPlan {
    /// True only after every node is observed as terminal or skipped.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.steps
            .iter()
            .all(|step| step.action == TaskAction::Settled)
    }
}

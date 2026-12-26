//! Continuation and dispatch links in one scope. Scheduling through
//! `starts_after` alone does not share either relation.

use std::collections::{BTreeMap, BTreeSet};
use stonetread_core::{
    Error, ErrorCode, ExecutionScope, MessageId, Result, RunId, RunQuery, Store,
};

/// Read-only execution links in one named conversation or standalone journal.
/// The caller authorizes access to the scope. Reload after the store advances.
/// No prompts, tool arguments, results or snapshots are retained in this view.
#[derive(Debug)]
pub struct RunRelations {
    scope: ExecutionScope,
    previous: BTreeMap<RunId, Option<RunId>>,
    next: BTreeMap<RunId, Vec<RunId>>,
    dispatch: BTreeMap<RunId, MessageId>,
    members: BTreeMap<MessageId, Vec<RunId>>,
}

impl RunRelations {
    /// Read a single scope from the store shared by the application and runtime.
    pub async fn load(store: &dyn Store, scope: &ExecutionScope) -> Result<Self> {
        scope.validate()?;
        let mut links = Self {
            scope: scope.clone(),
            previous: BTreeMap::new(),
            next: BTreeMap::new(),
            dispatch: BTreeMap::new(),
            members: BTreeMap::new(),
        };
        let mut scopes = BTreeSet::from([scope.clone()]);
        for row in store.runs(&RunQuery::new(scope)).await? {
            if let Some(link) = &row.request.team {
                scopes.insert(ExecutionScope::from(&link.thread));
            }
            if let Some(parent) = &row.request.subagent_parent {
                scopes.insert(parent.scope().clone());
            }
            let id = row.run_id;
            if row.scope != *scope
                || links
                    .previous
                    .insert(id.clone(), row.continues.clone())
                    .is_some()
            {
                return Err(Error::store("ambiguous run identity"));
            }
            if let Some(parent) = row.continues {
                links.next.entry(parent).or_default().push(id.clone());
            }
            if let Some(dispatch) = row.request.dispatch_id {
                links
                    .members
                    .entry(dispatch.clone())
                    .or_default()
                    .push(id.clone());
                links.dispatch.insert(id, dispatch);
            }
        }
        let scopes = scopes.into_iter().collect::<Vec<_>>();
        let heads = store.thread_heads(&scopes).await?;
        if heads.iter().any(|h| h.deleted_at.is_some())
            || !links.previous.is_empty()
                && scopes.iter().any(|s| !heads.iter().any(|h| h.scope == *s))
        {
            return Err(Error::new(ErrorCode::ThreadDeleted, "thread was deleted"));
        }
        links.validate()?;
        Ok(links)
    }

    fn validate(&self) -> Result<()> {
        // Each run has at most one continuation parent. Check even components
        // that are not reachable from a root, once per loaded scope.
        let mut done = BTreeSet::new();
        for seed in self.previous.keys() {
            let mut path = BTreeSet::new();
            let mut current = Some(seed);
            while let Some(id) = current {
                if done.contains(id) {
                    break;
                }
                if !path.insert(id) {
                    return Err(Error::store("cycle in continuation history"));
                }
                current = self
                    .previous
                    .get(id)
                    .ok_or_else(|| Error::store("missing continuation parent"))?
                    .as_ref();
            }
            done.extend(path);
        }
        Ok(())
    }

    /// The supplied run, followed by the actual turns it continues, newest
    /// first. Siblings in a dispatch are not predecessors.
    pub fn ancestors(&self, run: &RunId) -> Result<Vec<RunId>> {
        self.require(run)?;
        let mut path = vec![];
        let mut current = Some(run);
        while let Some(id) = current {
            path.push(id.clone());
            current = self.previous[id].as_ref();
        }
        Ok(path)
    }

    /// Include the supplied runs, their continuations and every step of the
    /// same dispatch, transitively. Useful for conservative invalidation.
    /// Membership alone does not establish the source of a tool result.
    pub fn downstream(&self, runs: &[RunId]) -> Result<BTreeSet<RunId>> {
        let mut found = BTreeSet::new();
        let mut expanded = BTreeSet::new();
        let mut pending = Vec::new();
        for id in runs {
            self.require(id)?;
            pending.push(id);
        }
        while let Some(run) = pending.pop() {
            if !found.insert(run.clone()) {
                continue;
            }
            if let Some(next) = self.next.get(run) {
                pending.extend(next);
            }
            if let Some(id) = self.dispatch.get(run)
                && expanded.insert(id)
            {
                pending.extend(&self.members[id]);
            }
        }
        Ok(found)
    }

    /// The dispatch this particular run belongs to, if any.
    pub fn dispatch_id(&self, run: &RunId) -> Result<Option<&MessageId>> {
        self.require(run)?;
        Ok(self.dispatch.get(run))
    }

    fn require(&self, run: &RunId) -> Result<()> {
        run.validate()?;
        if self.previous.contains_key(run) {
            Ok(())
        } else {
            Err(Error::run_not_found(&self.scope, run))
        }
    }
}

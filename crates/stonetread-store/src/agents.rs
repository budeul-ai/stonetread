//! Shared optimistic write rules and the in-memory definition registry.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use stonetread_core::{
    AgentKey, Author, Error, ErrorCode, Result, RunStart, StoreFuture,
    definition::{
        AgentRead, AgentRevision, AgentSource, AgentSpec, AgentStore, CandidateRef, CheckedAgent,
        RunDefinition, RunDefinitionRead, StoredAgent,
    },
};

type History = BTreeMap<AgentKey, Vec<AgentRevision>>;

#[derive(Clone, Default)]
pub struct MemoryAgents(Arc<Mutex<History>>);

pub(crate) fn page(limit: u32) -> Result<usize> {
    if !(1..=100).contains(&limit) {
        return Err(Error::invalid_argument("limit must be in 1..=100"));
    }
    Ok(limit as usize)
}

pub(crate) fn revision(raw: &str) -> Result<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == raw)
        .ok_or_else(|| Error::invalid_argument("expected a positive decimal revision"))
}
pub(crate) fn next(current: Option<(u64, bool)>, expected: Option<&str>) -> Result<u64> {
    match (current, expected) {
        (None, None) => Ok(1),
        (Some(_), None) => Err(Error::new(
            ErrorCode::AgentAlreadyExists,
            "agent key already allocated",
        )),
        (Some((n, true)), Some(raw)) if revision(raw)? == n => n
            .checked_add(1)
            .ok_or_else(|| Error::store("agent revision exhausted")),
        (Some((_, true)), Some(_)) => Err(Error::new(
            ErrorCode::AgentRevisionConflict,
            "agent revision has changed",
        )),
        _ => Err(Error::new(ErrorCode::AgentNotFound, "agent not found")),
    }
}
fn live(row: &AgentRevision) -> Option<StoredAgent> {
    Some(StoredAgent {
        spec: row.spec.clone()?,
        revision: row.revision.clone(),
    })
}
impl MemoryAgents {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    fn read(&self) -> MutexGuard<'_, History> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn write(
        &self,
        key: &AgentKey,
        spec: Option<&AgentSpec>,
        expected: Option<&str>,
        by: &Author,
    ) -> Result<String> {
        key.validate()?;
        by.validate()?;
        if let Some(s) = spec {
            s.validate()?;
        }
        let mut state = self.read();
        let current = state
            .get(key)
            .and_then(|rows| Some((rows.len() as u64, rows.last()?.spec.is_some())));
        let revision = next(current, expected)?.to_string();
        state.entry(key.clone()).or_default().push(AgentRevision {
            key: key.clone(),
            revision: revision.clone(),
            spec: spec.cloned(),
            changed_by: by.id().to_owned(),
            changed_at: time::UtcDateTime::now(),
        });
        Ok(revision)
    }
    fn save(
        &self,
        agent: CheckedAgent,
        expected: Option<&str>,
        by: &Author,
    ) -> Result<StoredAgent> {
        let spec = agent.into_spec();
        let revision = self.write(&spec.key, Some(&spec), expected, by)?;
        Ok(StoredAgent { spec, revision })
    }
}

impl AgentSource for MemoryAgents {
    fn writable_store(&self) -> Option<Arc<dyn AgentStore>> {
        Some(Arc::new(self.clone()))
    }

    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move {
            start.agent().validate()?;
            let state = self.read();
            let Some(agent) = state
                .get(start.agent())
                .and_then(|r| r.last())
                .and_then(live)
            else {
                return Ok(None);
            };
            let candidates = agent
                .spec
                .subagents
                .iter()
                .filter_map(|child| {
                    let row = state.get(&child.key)?.last()?;
                    Some(CandidateRef {
                        key: row.key.clone(),
                        revision: row.revision.clone(),
                        description: row.spec.as_ref()?.description.clone(),
                    })
                })
                .collect();
            Ok(Some(RunDefinition {
                agent,
                candidates: Some(candidates),
            }))
        })
    }

    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        Box::pin(async move {
            key.validate()?;
            Ok(self.read().get(key).and_then(|r| r.last()).and_then(live))
        })
    }
}
impl AgentStore for MemoryAgents {
    fn create<'a>(&'a self, agent: CheckedAgent, by: &'a Author) -> StoreFuture<'a, StoredAgent> {
        Box::pin(async move { self.save(agent, None, by) })
    }
    fn update<'a>(
        &'a self,
        agent: CheckedAgent,
        expected: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, StoredAgent> {
        Box::pin(async move { self.save(agent, Some(expected), by) })
    }
    fn delete<'a>(
        &'a self,
        key: &'a AgentKey,
        expected: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move { self.write(key, None, Some(expected), by).map(drop) })
    }
    fn list<'a>(
        &'a self,
        after: Option<&'a AgentKey>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredAgent>> {
        Box::pin(async move {
            if let Some(key) = after {
                key.validate()?;
            }
            Ok(self
                .read()
                .iter()
                .filter(|(k, _)| after.is_none_or(|a| *k > a))
                .filter_map(|(_, rows)| live(rows.last()?))
                .take(page(limit)?)
                .collect())
        })
    }
    fn history<'a>(
        &'a self,
        key: &'a AgentKey,
        before: Option<&'a str>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<AgentRevision>> {
        Box::pin(async move {
            key.validate()?;
            let end = before.map(revision).transpose()?.unwrap_or(u64::MAX);
            Ok(self
                .read()
                .get(key)
                .into_iter()
                .flatten()
                .rev()
                .filter(|r| r.revision.parse::<u64>().is_ok_and(|v| v < end))
                .take(page(limit)?)
                .cloned()
                .collect())
        })
    }
    fn active_revisions<'a>(
        &'a self,
        pins: &'a [(AgentKey, String)],
    ) -> StoreFuture<'a, Vec<Option<StoredAgent>>> {
        Box::pin(async move {
            let state = self.read();
            pins.iter()
                .map(|(key, id)| {
                    key.validate()?;
                    let Ok(index) = usize::try_from(revision(id)? - 1) else {
                        return Ok(None);
                    };
                    Ok(state
                        .get(key)
                        .filter(|rows| rows.last().is_some_and(|h| h.spec.is_some()))
                        .and_then(|rows| rows.get(index))
                        .and_then(live))
                })
                .collect()
        })
    }
    fn get_revision<'a>(
        &'a self,
        key: &'a AgentKey,
        id: &'a str,
    ) -> StoreFuture<'a, Option<AgentRevision>> {
        Box::pin(async move {
            key.validate()?;
            // Writes append a single entry for each revision, including deletion.
            let Ok(index) = usize::try_from(revision(id)? - 1) else {
                return Ok(None);
            };
            Ok(self
                .read()
                .get(key)
                .and_then(|rows| rows.get(index))
                .cloned())
        })
    }
}

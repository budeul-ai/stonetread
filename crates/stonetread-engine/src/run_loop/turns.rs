//! A dispatch answers one specific input. Leave the stored order alone (including the
//! sequence numbers used for compaction) and pair each input with its first response
//! only when constructing a model request.
use std::collections::{HashMap, HashSet};

use stonetread_core::{Error, MessageId, MessageQuery, Role, RunId, StoredMessage};

use super::{Exit, Live, read};

pub(super) struct Turns {
    target: MessageId,
    seq: u64,
    links: HashMap<RunId, MessageId>,
    later: HashSet<MessageId>,
}

fn ordinary(row: &StoredMessage) -> bool {
    row.role == Role::User && row.visible && row.for_agent.is_none() && row.run_id.is_none()
}

impl Turns {
    /// A dispatch cannot absorb another queued turn. Its input boundary and earlier
    /// run associations stay fixed for this attempt, including across compaction.
    pub(super) async fn load(
        live: &Live,
        target: &MessageId,
        history: &[StoredMessage],
    ) -> Result<Self, Exit> {
        let scope = &live.owned.record.scope;
        let mut inputs: Vec<_> = history
            .iter()
            .filter(|m| ordinary(m))
            .map(|m| m.id.clone())
            .collect();
        let seq = if let Some(original) = history.iter().find(|m| ordinary(m) && &m.id == target) {
            original.seq
        } else {
            // The input can already be covered by a summary from a previous run.
            let thread = scope.validate_conversation().map_err(Exit::Failed)?;
            inputs.push(target.clone());
            read(|| live.store().dispatch_snapshot(thread, target))
                .await?
                .message_seq
        };
        let links: HashMap<_, _> = read(|| live.store().dispatch_links(scope, &inputs))
            .await?
            .into_iter()
            .collect();
        let plans: HashSet<_> = links.values().collect();
        let answered: HashSet<_> = history
            .iter()
            .filter_map(|m| m.run_id.as_ref().and_then(|run| links.get(run)))
            .collect();
        let later = history
            .iter()
            .filter(|m| {
                ordinary(m) && m.seq > seq && plans.contains(&m.id) && !answered.contains(&m.id)
            })
            .map(|m| m.id.clone())
            .collect();
        Ok(Self {
            target: target.clone(),
            seq,
            links,
            later,
        })
    }

    pub(super) fn deferred(&self, m: &StoredMessage) -> bool {
        ordinary(m) && self.later.contains(&m.id)
    }

    /// Always recover this plan's actual message, not the last user row before the cut.
    pub(super) async fn restore(
        &self,
        live: &Live,
        through: u64,
    ) -> Result<Option<StoredMessage>, Exit> {
        if self.seq > through {
            return Ok(None);
        }
        let query = MessageQuery::new(&live.owned.record.scope)
            .after_seq(self.seq.saturating_sub(1))
            .through_seq(self.seq)
            .context_for(live.key())
            .roles([Role::User])
            .visible_only();
        let row = read(|| live.store().messages(&query))
            .await?
            .into_iter()
            .find(|row| {
                ordinary(row)
                    && row.seq == self.seq
                    && row.id == self.target
                    && row.is_read_by(live.key())
            })
            .ok_or_else(|| Exit::Failed(Error::store("dispatch input is unavailable")))?;
        Ok(Some(row))
    }

    pub(super) fn order(&self, rows: &mut Vec<&StoredMessage>) {
        let mut waiting = HashMap::new();
        let mut responded = HashSet::new();
        for row in rows.iter() {
            if let Some(id) = row.run_id.as_ref().and_then(|run| self.links.get(run)) {
                responded.insert(id);
            }
        }
        let mut out = Vec::with_capacity(rows.len());
        for &row in rows.iter() {
            if ordinary(row) && (row.id == self.target || responded.contains(&row.id)) {
                waiting.insert(&row.id, row);
                continue;
            }
            if let Some(id) = row.run_id.as_ref().and_then(|run| self.links.get(run))
                && let Some(question) = waiting.remove(id)
            {
                out.push(question);
            }
            out.push(row);
        }
        if let Some(question) = waiting.remove(&self.target) {
            out.push(question);
        }
        *rows = out;
    }
}

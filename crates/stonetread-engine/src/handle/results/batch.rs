//! Private result reads. Load a run's call rows and their message positions once.
//! A task journal may be shared with a later assignment. Never scan the scope.
use super::{
    History, RunHandle, RunToolOutcome, VerifiedToolResult, matches_call, message, metadata,
    needs_answer, successful, verify_reply,
};
use crate::body::StoreReads;
use std::collections::{BTreeMap, BTreeSet};
use stonetread_core::{
    Author, Error, MessageQuery, QuestionId, QuestionQuery, Result, Role, RunRecord, RunsOn,
    ToolCallQuery, ToolCallStatus,
};

type Row = (RunToolOutcome, Option<VerifiedToolResult>);
type Dated = (time::UtcDateTime, Row);

impl RunHandle {
    /// Read every recorded call of this request and its blocking continuations.
    /// Authenticate the requester and authorize access to all private results first.
    /// A failed, pending or unverifiable response has metadata but no proof.
    /// A missing source, inconsistent journal or wrong requester fails the read.
    /// This is a point-in-time view, not proof of completion or an external effect.
    pub async fn tool_results(
        &self,
        by: &Author,
    ) -> Result<Vec<(RunToolOutcome, Option<VerifiedToolResult>)>> {
        let store = &self.inner.reads();
        let mut runs = Vec::new();
        self.read_progress(by, |row| runs.push(row.clone())).await?;
        let mut rows = Vec::new();
        let result = read_batch(store, &runs, &mut rows).await;
        if let Some(run) = runs.first() {
            store.ensure_visible(run).await?;
        }
        result?;
        Ok(ordered(rows))
    }
}

pub(crate) fn ordered(mut rows: Vec<Dated>) -> Vec<Row> {
    rows.sort_unstable_by(|(ta, (a, _)), (tb, (b, _))| {
        (ta, &a.run.run_id, &a.tool_call_id).cmp(&(tb, &b.run.run_id, &b.tool_call_id))
    });
    rows.into_iter().map(|(_, row)| row).collect()
}

fn inconsistent() -> Error {
    Error::store("inconsistent tool call history")
}

pub(crate) async fn read_batch(
    store: &StoreReads,
    runs: &[RunRecord],
    rows: &mut Vec<Dated>,
) -> Result<()> {
    let mut messages = BTreeMap::new();
    let mut calls = Vec::new();
    let mut answers = BTreeMap::new();
    let mut count = 0;
    for run in runs {
        let query = MessageQuery::new(&run.scope)
            .run(&run.run_id)
            .roles([Role::Assistant, Role::Tool]);
        for row in store.messages(&query).await? {
            if row.run_id.as_ref() != Some(&run.run_id)
                || !matches!(row.role, Role::Assistant | Role::Tool)
            {
                return Err(inconsistent());
            }
            if row.role == Role::Assistant {
                count += row.tool_calls.len();
            }
            if messages.insert(row.seq, row).is_some() {
                return Err(inconsistent());
            }
        }
        let query = ToolCallQuery::new(&run.scope).run(&run.run_id);
        let records = store.tool_calls(&query).await?;
        let wanted = records
            .iter()
            .filter(|call| needs_answer(call) && call.status == ToolCallStatus::Succeeded)
            .map(|call| QuestionId::for_call(&call.tool_call_id))
            .collect::<Vec<_>>();
        if !wanted.is_empty() {
            let query = QuestionQuery::new(&run.scope).run(&run.run_id).ids(wanted);
            for q in store.questions(&query).await? {
                if answers.insert(q.question_id.clone(), q).is_some() {
                    return Err(inconsistent());
                }
            }
        }
        for call in records {
            if call.run_id != run.run_id || call.scope != run.scope {
                return Err(inconsistent());
            }
            calls.push((run, call));
        }
    }
    if calls.len() != count {
        return Err(inconsistent());
    }
    let mut seen = BTreeSet::new();
    for (origin, call) in calls {
        let source = messages
            .get(&call.message_seq)
            .filter(|m| m.role == Role::Assistant && !m.incomplete && matches_call(m, &call))
            .ok_or_else(inconsistent)?;
        if !seen.insert(call.tool_call_id.clone()) {
            return Err(inconsistent());
        }
        let meta = metadata(store, origin, &call).await?;
        if meta.runs_on == RunsOn::Toolset && meta.toolset.is_none() {
            return Err(inconsistent());
        }
        let created = call.created_at;
        let proof = if successful(origin, &call)
            && meta.reason.is_none()
            && let Some(seq) = call.result_seq.filter(|s| *s > call.message_seq)
        {
            // Client replies can arrive outside a run. Only read their exact positions.
            let reply = if call.runs_on == RunsOn::Client {
                message(store, &call.scope, seq, Role::Tool).await?
            } else {
                messages
                    .get(&seq)
                    .filter(|m| m.role == Role::Tool && !m.incomplete)
                    .cloned()
            };
            if let Some(reply) = reply {
                verify_reply(
                    store,
                    origin,
                    call,
                    meta.clone(),
                    source,
                    reply,
                    History::Batch(runs, &answers),
                )
                .await?
            } else {
                None
            }
        } else {
            None
        };
        rows.push((created, (meta, proof)));
    }
    Ok(())
}

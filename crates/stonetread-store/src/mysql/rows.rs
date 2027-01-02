//! The columns each record is read with, and how a row becomes a record. A `*_id` column is
//! the schema's BIGINT; it is read only to be used again inside the store.

use serde_json::Value;
use sqlx::Row;
use sqlx::mysql::MySqlRow;
use sqlx::types::Json;
use stonetread_core::{
    AgentKey, AgentSnapshot, AllowedBy, Author, CompactionRecord, Error, ErrorCode, ExecutionScope,
    Grant, GrantId, Message, ModelCallPurpose, ModelCallRecord, QuestionBody, QuestionKind,
    QuestionRecord, QuestionStatus, RunRecord, RunStatus, RunSummary, RunTotals, RunsOn,
    StoredEvent, StoredMessage, StoredRunRequest, ThreadRecord, ToolCallRecord, ToolCallStatus,
    Usage,
};
use time::UtcDateTime;

use super::Res;

/// An author column: '' is nobody.
pub(super) fn author(value: Option<String>) -> Option<Author> {
    value.filter(|id| !id.is_empty()).map(Author::new)
}

/// The column for an optional author: '' for nobody.
pub(super) fn author_column(author: Option<&Author>) -> String {
    author.map_or_else(String::new, |author| author.id().to_owned())
}

fn bad(what: &str, value: &str) -> super::Failure {
    Error::new(
        ErrorCode::Internal,
        format!("unknown persisted {what}: `{value}`"),
    )
    .into()
}

pub(super) fn run_status(value: &str) -> Res<RunStatus> {
    RunStatus::parse(value).ok_or_else(|| bad("run status", value))
}

fn call_status(value: &str) -> Res<ToolCallStatus> {
    ToolCallStatus::parse(value).ok_or_else(|| bad("tool call status", value))
}

fn question_kind(value: &str) -> Res<QuestionKind> {
    QuestionKind::parse(value).ok_or_else(|| bad("question kind", value))
}

fn question_status(value: &str) -> Res<QuestionStatus> {
    QuestionStatus::parse(value).ok_or_else(|| bad("question status", value))
}

/// The thread's columns (`t`).
pub(super) const THREAD_COLUMNS: &str = "t.id, t.scope_key, t.last_message_seq, t.last_event_seq, \
     t.last_pruned_event_seq, t.oldest_event_at, t.running_run_id, \
     (SELECT rr.run_key FROM st_runs rr WHERE rr.id = t.running_run_id) AS running_run_key, \
     t.state, t.archived_at, t.deleted_at, t.created_at";

/// What a thread's head needs (`thread_heads`, read every 100 ms for each followed running
/// thread): no state, which can be large and which the head does not carry (F12 of the
/// performance review).
pub(super) const HEAD_COLUMNS: &str = "t.scope_key, t.last_event_seq, t.last_pruned_event_seq, \
     (SELECT rr.run_key FROM st_runs rr WHERE rr.id = t.running_run_id) AS running_run_key, \
     t.deleted_at";

pub(super) fn thread_head(row: &MySqlRow) -> Res<stonetread_core::ThreadHead> {
    Ok(stonetread_core::ThreadHead {
        scope: ExecutionScope::from_storage_key(row.try_get("scope_key")?),
        last_event_seq: row.try_get("last_event_seq")?,
        last_pruned_event_seq: row.try_get("last_pruned_event_seq")?,
        running_run: row
            .try_get::<Option<String>, _>("running_run_key")?
            .map(Into::into),
        deleted_at: optional_utc(row, "deleted_at")?,
    })
}

pub(super) fn thread_record(row: &MySqlRow) -> Res<ThreadRecord> {
    Ok(ThreadRecord {
        scope: ExecutionScope::from_storage_key(row.try_get("scope_key")?),
        last_message_seq: row.try_get("last_message_seq")?,
        last_event_seq: row.try_get("last_event_seq")?,
        last_pruned_event_seq: row.try_get("last_pruned_event_seq")?,
        oldest_event_at: optional_utc(row, "oldest_event_at")?,
        running_run: row
            .try_get::<Option<String>, _>("running_run_key")?
            .map(Into::into),
        state: row.try_get::<Option<Value>, _>("state")?,
        archived_at: optional_utc(row, "archived_at")?,
        deleted_at: optional_utc(row, "deleted_at")?,
        created_at: utc(row, "created_at")?,
    })
}

/// A run's columns (`r`, its thread `t`), with the keys of the runs it points at.
pub(super) const RUN_COLUMNS: &str = "r.id, t.scope_key, r.run_key, r.agent_key, r.status, \
     r.requested_by, CONVERT(r.dispatch_key USING ascii) AS dispatch_key, \
     (SELECT c.run_key FROM st_runs c WHERE c.id = r.continues_run_id) AS continues_key, \
     (SELECT s.run_key FROM st_runs s WHERE s.id = r.starts_after_run_id) AS starts_after_key, \
     (SELECT m.run_key FROM st_runs m WHERE m.id = r.merged_into_run_id) AS merged_into_key, \
     r.model, r.request, r.agent_snapshot, r.input_through_seq, r.summary, r.summary_usable, r.first_event_seq, \
     r.last_event_seq, r.token_usage, r.error_code, r.error_message, r.lease_owner, r.attempt, \
     r.failed_attempts, r.lease_handed_over, r.lease_until, r.write_seq, r.cancel_requested_at, r.created_at, r.started_at, \
     r.finished_at";

/// [`RUN_COLUMNS`] without what the fenced writes never read (F7 of the performance review):
/// the request, the agent snapshot, the summary and the totals come back empty (`{}` and
/// NULL), so a write's check does not carry the run's largest values (a snapshot is kilobytes)
/// on every write. A row read this way is for the write check only: anything that reads or
/// returns a run's request or snapshot reads it with [`RUN_COLUMNS`].
pub(super) const LEAN_RUN_COLUMNS: &str = "r.id, t.scope_key, r.run_key, r.agent_key, r.status, \
     r.requested_by, CONVERT(r.dispatch_key USING ascii) AS dispatch_key, \
     (SELECT c.run_key FROM st_runs c WHERE c.id = r.continues_run_id) AS continues_key, \
     (SELECT s.run_key FROM st_runs s WHERE s.id = r.starts_after_run_id) AS starts_after_key, \
     (SELECT m.run_key FROM st_runs m WHERE m.id = r.merged_into_run_id) AS merged_into_key, \
     r.model, CAST('{}' AS JSON) AS request, CAST(NULL AS JSON) AS agent_snapshot, \
     r.input_through_seq, CAST(NULL AS JSON) AS summary, FALSE AS summary_usable, r.first_event_seq, \
     r.last_event_seq, CAST(NULL AS JSON) AS token_usage, r.error_code, r.error_message, \
     r.lease_owner, r.attempt, r.failed_attempts, r.lease_handed_over, r.lease_until, \
     r.write_seq, r.cancel_requested_at, r.created_at, r.started_at, r.finished_at";

/// Summary search does not need the stored request or agent snapshot.
pub(super) const SUMMARY_COLUMNS: &str =
    "r.id, t.scope_key, r.run_key, r.agent_key, r.summary, r.summary_usable, r.finished_at";

pub(super) fn summary_row(row: &MySqlRow) -> Res<Option<RunSummary>> {
    read_summary(
        row,
        &ExecutionScope::from_storage_key(row.try_get("scope_key")?),
        &row.try_get::<String, _>("run_key")?.into(),
        &row.try_get::<String, _>("agent_key")?.into(),
        optional_utc(row, "finished_at")?,
    )
}

fn read_summary(
    row: &MySqlRow,
    scope: &ExecutionScope,
    run_id: &stonetread_core::RunId,
    agent: &AgentKey,
    finished_at: Option<UtcDateTime>,
) -> Res<Option<RunSummary>> {
    let usable: bool = row.try_get("summary_usable")?;
    Ok(row
        .try_get::<Option<Value>, _>("summary")?
        .filter(|_| usable)
        .and_then(|summary| {
            Some(RunSummary {
                scope: scope.clone(),
                run_id: run_id.clone(),
                agent: agent.clone(),
                request: summary.get("request")?.as_str()?.to_owned(),
                response: summary.get("response")?.as_str()?.to_owned(),
                finished_at: finished_at?,
            })
        }))
}

/// A run row: its BIGINT id and the record.
pub(super) struct RunRow {
    pub id: u64,
    pub run: RunRecord,
}

pub(super) fn run_row(row: &MySqlRow) -> Res<RunRow> {
    let scope = ExecutionScope::from_storage_key(row.try_get("scope_key")?);
    let run_id: stonetread_core::RunId = row.try_get::<String, _>("run_key")?.into();
    let agent: AgentKey = row.try_get::<String, _>("agent_key")?.into();
    let finished_at: Option<UtcDateTime> = optional_utc(row, "finished_at")?;
    let summary = read_summary(row, &scope, &run_id, &agent, finished_at)?;
    let error = match row.try_get::<Option<String>, _>("error_code")? {
        Some(code) => {
            let message = row
                .try_get::<Option<String>, _>("error_message")?
                .unwrap_or_default();
            Some(match ErrorCode::parse(&code) {
                Some(known) => Error::new(known, message),
                None => Error::new(
                    ErrorCode::Internal,
                    format!("stored error {code}: {message}"),
                ),
            })
        }
        None => None,
    };
    let run = RunRecord {
        scope,
        run_id,
        agent,
        status: run_status(&row.try_get::<String, _>("status")?)?,
        requested_by: author(row.try_get("requested_by")?),
        continues: row
            .try_get::<Option<String>, _>("continues_key")?
            .map(Into::into),
        starts_after: row
            .try_get::<Option<String>, _>("starts_after_key")?
            .map(Into::into),
        merged_into: row
            .try_get::<Option<String>, _>("merged_into_key")?
            .map(Into::into),
        model: row.try_get("model")?,
        request: StoredRunRequest {
            dispatch_id: row
                .try_get::<Option<String>, _>("dispatch_key")?
                .map(Into::into),
            ..row.try_get::<Json<StoredRunRequest>, _>("request")?.0
        },
        agent_snapshot: row
            .try_get::<Option<Json<AgentSnapshot>>, _>("agent_snapshot")?
            .map(|snapshot| snapshot.0),
        input_through_seq: row.try_get("input_through_seq")?,
        summary,
        first_event_seq: row.try_get("first_event_seq")?,
        last_event_seq: row.try_get("last_event_seq")?,
        totals: row
            .try_get::<Option<Json<RunTotals>>, _>("token_usage")?
            .map(|totals| totals.0),
        error,
        lease_owner: row.try_get("lease_owner")?,
        attempt: row.try_get("attempt")?,
        failed_attempts: row.try_get("failed_attempts")?,
        lease_handed_over: row.try_get::<bool, _>("lease_handed_over")?,
        lease_until: optional_utc(row, "lease_until")?,
        write_seq: row.try_get("write_seq")?,
        cancel_requested_at: optional_utc(row, "cancel_requested_at")?,
        created_at: utc(row, "created_at")?,
        started_at: optional_utc(row, "started_at")?,
        finished_at,
    };
    Ok(RunRow {
        id: row.try_get("id")?,
        run,
    })
}

/// A message's columns (`m`, its thread `t`).
pub(super) const MESSAGE_COLUMNS: &str = "m.seq, m.body, m.created_at, \
     (SELECT mr.run_key FROM st_runs mr WHERE mr.id = m.run_id) AS run_key";

pub(super) fn stored_message(row: &MySqlRow) -> Res<StoredMessage> {
    Ok(StoredMessage {
        seq: row.try_get("seq")?,
        run_id: row.try_get::<Option<String>, _>("run_key")?.map(Into::into),
        created_at: utc(row, "created_at")?,
        message: row.try_get::<Json<Message>, _>("body")?.0,
    })
}

/// Only the immutable fields required to reconstruct a model's tool request.
pub(super) const MESSAGE_CALL_COLUMNS: &str = "c.tool_call_key, c.name, c.arguments, c.runs_on, \
    c.account, c.account_owner, c.tool_target";

pub(super) fn message_call(row: &MySqlRow) -> Res<stonetread_core::ToolCall> {
    let name: String = row.try_get("name")?;
    let runs_on: String = row.try_get("runs_on")?;
    let runs_on = RunsOn::parse(&runs_on).ok_or_else(|| bad("place a tool runs", &runs_on))?;
    let toolset = (runs_on == RunsOn::Toolset)
        .then(|| stonetread_core::split_toolset_tool(&name).map(|(set, _)| set.to_owned()))
        .flatten();
    let mut call = stonetread_core::ToolCall::new(
        row.try_get::<String, _>("tool_call_key")?,
        name,
        row.try_get::<String, _>("arguments")?,
    )
    .runs_on(runs_on);
    call.toolset = toolset;
    call.account = row.try_get("account")?;
    call.account_owner = author(row.try_get("account_owner")?);
    call.target = tool_target(row)?;
    Ok(call)
}

/// A tool call's columns (`c`, its thread `t`).
pub(super) const CALL_COLUMNS: &str = "t.scope_key, c.tool_call_key, \
     (SELECT cr.run_key FROM st_runs cr WHERE cr.id = c.run_id) AS run_key, c.message_seq, \
     c.ordinal, c.name, c.arguments, c.runs_on, c.account, c.account_owner, c.tool_target, c.status, c.retries, c.allowed_by, \
     c.grant_id, c.result_seq, c.error, c.created_at, c.started_at, c.finished_at";

fn tool_target(row: &MySqlRow) -> Res<Option<stonetread_core::ToolTarget>> {
    Ok(row
        .try_get::<Option<String>, _>("tool_target")?
        .as_deref()
        .filter(|key| !key.is_empty())
        .map(stonetread_core::ToolTarget::try_from)
        .transpose()?)
}

pub(super) fn tool_call(row: &MySqlRow) -> Res<ToolCallRecord> {
    let runs_on: String = row.try_get("runs_on")?;
    let allowed_by: Option<String> = row.try_get("allowed_by")?;
    Ok(ToolCallRecord {
        scope: ExecutionScope::from_storage_key(row.try_get("scope_key")?),
        tool_call_id: row.try_get::<String, _>("tool_call_key")?.into(),
        run_id: row.try_get::<String, _>("run_key")?.into(),
        message_seq: row.try_get("message_seq")?,
        ordinal: row.try_get("ordinal")?,
        name: row.try_get("name")?,
        arguments: row.try_get("arguments")?,
        runs_on: RunsOn::parse(&runs_on).ok_or_else(|| bad("place a tool runs", &runs_on))?,
        account: row.try_get("account")?,
        account_owner: author(row.try_get("account_owner")?),
        target: tool_target(row)?,
        status: call_status(&row.try_get::<String, _>("status")?)?,
        retries: row.try_get("retries")?,
        allowed_by: match allowed_by {
            Some(value) => Some(
                AllowedBy::parse(&value)
                    .ok_or_else(|| bad("way a call was let through", &value))?,
            ),
            None => None,
        },
        grant_id: row.try_get::<Option<u64>, _>("grant_id")?.map(GrantId),
        result_seq: row.try_get("result_seq")?,
        error: row.try_get("error")?,
        created_at: utc(row, "created_at")?,
        started_at: optional_utc(row, "started_at")?,
        finished_at: optional_utc(row, "finished_at")?,
    })
}

/// A question's columns (`q`, its thread `t`).
pub(super) const QUESTION_COLUMNS: &str = "q.id, t.scope_key, q.question_key, \
     (SELECT qr.run_key FROM st_runs qr WHERE qr.id = q.run_id) AS run_key, q.agent_key, q.kind, \
     q.blocking, q.gates_call, q.tool_call_key, q.body, q.status, q.answer, q.answered_by, \
     q.answered_at, q.answer_message_seq, \
     (SELECT qb.run_key FROM st_runs qb WHERE qb.id = q.read_by_run_id) AS read_by_key, \
     q.expires_at, q.created_at";

pub(super) fn question(row: &MySqlRow) -> Res<QuestionRecord> {
    Ok(QuestionRecord {
        scope: ExecutionScope::from_storage_key(row.try_get("scope_key")?),
        question_id: row.try_get::<String, _>("question_key")?.into(),
        run_id: row.try_get::<String, _>("run_key")?.into(),
        agent: row.try_get::<String, _>("agent_key")?.into(),
        kind: question_kind(&row.try_get::<String, _>("kind")?)?,
        blocking: row.try_get("blocking")?,
        gates_call: row.try_get("gates_call")?,
        tool_call_id: row
            .try_get::<Option<String>, _>("tool_call_key")?
            .map(Into::into),
        body: row.try_get::<Json<QuestionBody>, _>("body")?.0,
        status: question_status(&row.try_get::<String, _>("status")?)?,
        answer: row.try_get::<Option<Value>, _>("answer")?,
        answered_by: author(row.try_get("answered_by")?),
        answered_at: optional_utc(row, "answered_at")?,
        answer_message_seq: row.try_get("answer_message_seq")?,
        read_by: row
            .try_get::<Option<String>, _>("read_by_key")?
            .map(Into::into),
        expires_at: optional_utc(row, "expires_at")?,
        created_at: utc(row, "created_at")?,
    })
}

/// An event's columns (`e`).
pub(super) const EVENT_COLUMNS: &str = "e.seq, e.event_type, e.payload, e.created_at, \
     (SELECT er.run_key FROM st_runs er WHERE er.id = e.run_id) AS run_key";

pub(super) fn event(row: &MySqlRow) -> Res<StoredEvent> {
    Ok(StoredEvent {
        seq: row.try_get("seq")?,
        run_id: row.try_get::<Option<String>, _>("run_key")?.map(Into::into),
        event_type: row.try_get("event_type")?,
        payload: row.try_get("payload")?,
        created_at: utc(row, "created_at")?,
    })
}

/// A grant's columns (`g`).
pub(super) const GRANT_COLUMNS: &str = "g.id, g.agent_key, g.agent_instance, g.grant_key, g.account, g.account_owner, g.tool_target, g.requested_by, \
     g.any_requester, (SELECT gt.scope_key FROM st_execution_scopes gt WHERE gt.id = g.scope_id) AS scope_key, \
     g.granted_by, (SELECT gq.question_key FROM st_questions gq WHERE gq.id = g.question_id) AS question_key, \
     g.created_at, g.expires_at, g.revoked_at, g.revoked_by";

pub(super) fn grant(row: &MySqlRow) -> Res<Grant> {
    let account: String = row.try_get("account")?;
    Ok(Grant {
        id: GrantId(row.try_get("id")?),
        agent_instance: Some(row.try_get::<String, _>("agent_instance")?)
            .filter(|id| !id.is_empty())
            .map(Into::into),
        agent: row.try_get::<String, _>("agent_key")?.into(),
        key: row.try_get("grant_key")?,
        account: Some(account).filter(|account| !account.is_empty()),
        account_owner: author(row.try_get("account_owner")?),
        target: tool_target(row)?,
        requested_by: author(row.try_get("requested_by")?),
        any_requester: row.try_get("any_requester")?,
        thread: row
            .try_get::<Option<String>, _>("scope_key")?
            .map(ExecutionScope::from_storage_key),
        granted_by: Author::new(row.try_get::<String, _>("granted_by")?),
        question_id: row
            .try_get::<Option<String>, _>("question_key")?
            .map(Into::into),
        created_at: utc(row, "created_at")?,
        expires_at: optional_utc(row, "expires_at")?,
        revoked_at: optional_utc(row, "revoked_at")?,
        revoked_by: author(row.try_get("revoked_by")?),
    })
}

/// A compaction's columns (`k`).
pub(super) const COMPACTION_COLUMNS: &str = "k.agent_key, k.through_seq, k.summary, k.detail, \
     (SELECT kr.run_key FROM st_runs kr WHERE kr.id = k.run_id) AS run_key, k.created_at";

pub(super) fn compaction(row: &MySqlRow) -> Res<CompactionRecord> {
    Ok(CompactionRecord {
        agent: row.try_get::<String, _>("agent_key")?.into(),
        through_seq: row.try_get("through_seq")?,
        summary: row.try_get("summary")?,
        detail: row
            .try_get::<Option<Value>, _>("detail")?
            .unwrap_or(Value::Null),
        run_id: row.try_get::<Option<String>, _>("run_key")?.map(Into::into),
        created_at: utc(row, "created_at")?,
    })
}

/// A model call's columns (`mc`, its run's key as `run_key`).
pub(super) const MODEL_CALL_COLUMNS: &str = "mc.id, mc.attempt, mc.step, mc.purpose, \
     mc.input_through_seq, mc.provider, mc.model, mc.token_usage, mc.usage_estimated, mc.detail, \
     mc.created_at, mc.finished_at";

pub(super) fn model_call(row: &MySqlRow, run_id: &stonetread_core::RunId) -> Res<ModelCallRecord> {
    let purpose: String = row.try_get("purpose")?;
    Ok(ModelCallRecord {
        id: row.try_get("id")?,
        run_id: run_id.clone(),
        attempt: row.try_get("attempt")?,
        step: row.try_get("step")?,
        purpose: ModelCallPurpose::parse(&purpose)
            .ok_or_else(|| bad("model call purpose", &purpose))?,
        input_through_seq: row.try_get("input_through_seq")?,
        provider: row.try_get("provider")?,
        model: row.try_get("model")?,
        usage: row
            .try_get::<Option<Json<Usage>>, _>("token_usage")?
            .map_or_else(Usage::default, |usage| usage.0),
        usage_estimated: row.try_get("usage_estimated")?,
        detail: row.try_get::<Option<Value>, _>("detail")?,
        created_at: utc(row, "created_at")?,
        finished_at: optional_utc(row, "finished_at")?,
    })
}

fn utc(row: &MySqlRow, name: &str) -> Result<UtcDateTime, sqlx::Error> {
    row.try_get::<time::OffsetDateTime, _>(name).map(Into::into)
}
fn optional_utc(row: &MySqlRow, name: &str) -> Result<Option<UtcDateTime>, sqlx::Error> {
    row.try_get::<Option<time::OffsetDateTime>, _>(name)
        .map(|at| at.map(Into::into))
}

#[cfg(test)]
mod tests {
    use super::{LEAN_RUN_COLUMNS, RUN_COLUMNS};

    /// The column names of a list, in order: what `run_row` reads by name.
    fn names(columns: &str) -> Vec<String> {
        columns
            .split(',')
            .map(|column| {
                let column = column.trim();
                let last = column.rsplit(' ').next().unwrap_or(column);
                last.rsplit('.').next().unwrap_or(last).to_owned()
            })
            .collect()
    }

    /// F12: a thread's head is read without the thread's state.
    #[test]
    fn a_thread_head_reads_no_state() {
        assert!(!super::HEAD_COLUMNS.contains("state"));
        assert!(super::THREAD_COLUMNS.contains("t.state"));
    }

    /// F7: the write check's row carries no request, snapshot, summary or totals, and names
    /// the same columns as the full row, so one parser reads both.
    #[test]
    fn the_write_check_reads_a_lean_run_row() {
        for heavy in [
            "r.request",
            "r.agent_snapshot",
            "r.summary",
            "r.token_usage",
        ] {
            let has = |columns: &str| columns.split(',').any(|column| column.trim() == heavy);
            assert!(!has(LEAN_RUN_COLUMNS), "{heavy}");
            assert!(has(RUN_COLUMNS), "{heavy}");
        }
        assert_eq!(names(LEAN_RUN_COLUMNS), names(RUN_COLUMNS));
    }
}

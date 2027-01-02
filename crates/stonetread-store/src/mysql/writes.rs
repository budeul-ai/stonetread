//! Writes for a run. Every one takes the thread row first, then makes the write check
//! (storage.md "쓰기 확인"; W1 to W4, W7): one `UPDATE st_runs .. WHERE attempt = ? AND
//! write_seq = ? AND status = 'running'`, which is the check and the run row's lock; when it
//! changes no row, the run row is read once, in the same transaction, to say why. Locks go
//! thread row, then run rows, in every transaction of the store, so two of them never wait for
//! each other in a cycle.

use std::fmt::Write as _;
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Row};
use stonetread_core::{
    AllowedBy, Author, Error, ErrorCode, EventBatch, EventDraft, EventPlan, EventRange, Fence,
    Fenced, ModelCallFinish, ModelCallStart, NewCompaction, NewQuestion, PostQuestion,
    PostedQuestion, Prepared, QuestionId, QuestionKind, Result, Role, RunFinish, RunFinished,
    RunPreparation, RunRef, RunStatus, StepInput, StepStart, StepWrite, StepWritten, SubagentPark,
    ThreadMoment, ToolCallStart, ToolCallStarted, ToolCallStatus, ToolCallUpdate, ToolTarget,
};
use time::UtcDateTime;

use super::rows::{self, RunRow};
use super::tx::{LockedScope, Tx};
use super::{MysqlStore, Res};
use crate::rules::later;
use crate::rules::{Miss, judge};

const WRITE_CHECK: &str = "UPDATE st_runs SET write_seq = write_seq + 1 WHERE scope_id = ? \
     AND run_key = ? AND attempt = ? AND write_seq = ? AND status = 'running'";

fn unique_key_error(error: sqlx::Error, kind: &str, id: &str) -> super::Failure {
    if super::number(&error) == Some(1062) {
        Error::invalid_argument(format!("{kind} `{id}` is already in the thread")).into()
    } else {
        error.into()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Write {
    Local,
    CheckOwner,
    Finish,
}

/// The thread row, then the write check; `Err(miss)` when the write does not happen. The
/// scope lock still precedes both the fence and the database clock.
async fn checked(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    kind: Write,
) -> Res<std::result::Result<(Tx, RunRow), Miss>> {
    // W7: a run whose thread does not exist is lost.
    // A finish can open an approval. It must not race past an archive of
    // the owning conversation and leave a new orphaned question.
    let locked = if kind == Write::Local {
        LockedScope::lock(store, &run.scope).await?
    } else {
        LockedScope::linked(store, &run.scope, false).await?
    };
    let Some(mut tx) = locked else {
        return Ok(Err(Miss::Lost));
    };
    let done = sqlx::query(WRITE_CHECK)
        .bind(tx.scope.id)
        .bind(run.run_id.as_str())
        .bind(fence.attempt)
        .bind(fence.write_seq)
        .execute(&mut *tx.conn)
        .await;
    let done = match done {
        Ok(done) => done,
        Err(error) => {
            let _ = tx.conn.rollback().await;
            return Err(error.into());
        }
    };
    if done.rows_affected() == 0 {
        // W7: a run whose row was purged is lost, as is any other miss the row explains.
        let found: std::result::Result<Option<(u32, u32, String)>, sqlx::Error> = sqlx::query_as(
            "SELECT attempt, write_seq, status FROM st_runs WHERE scope_id = ? AND run_key = ?",
        )
        .bind(tx.scope.id)
        .bind(run.run_id.as_str())
        .fetch_optional(&mut *tx.conn)
        .await;
        // The check changed nothing, but the thread row and its search are held: let go.
        tx.conn.rollback().await?;
        let found = found?.and_then(|(attempt, write_seq, status)| {
            Some((attempt, write_seq, RunStatus::parse(&status)?))
        });
        return Ok(Err(
            judge(found, fence, kind == Write::Finish).unwrap_or(Miss::OutOfStep)
        ));
    }
    // F7: the fenced writes read the run's ids, keys, agent, requester, attempt, status and
    // sequence marks, never its request or snapshot.
    Ok(tx
        .run(store, &run.run_id, rows::LEAN_RUN_COLUMNS)
        .await?
        .ok_or(Miss::Lost))
}

/// The answered questions that did not wait, of this run's agent, that no run has read and
/// whose asking run had this run's requester: the input P1 and B2 read.
async fn unread_answers(tx: &mut Tx, run: &RunRow) -> Res<Vec<(u64, QuestionId)>> {
    if tx.scope.no_questions {
        return Ok(Vec::new());
    }
    let requester = rows::author_column(run.run.requested_by.as_ref());
    let rows: Vec<(u64, String)> = sqlx::query_as(
        "SELECT q.id,q.question_key FROM st_questions q FORCE INDEX (ix_questions_unread)
         JOIN st_runs original ON original.id=q.run_id
         WHERE q.scope_id=? AND q.agent_key=? AND q.status='answered' AND q.blocking=0
           AND q.read_by_run_id IS NULL AND original.requested_by=? ORDER BY q.id",
    )
    .bind(tx.scope.id)
    .bind(run.run.agent.as_str())
    .bind(requester)
    .fetch_all(&mut *tx.conn)
    .await?;
    Ok(rows.into_iter().map(|(id, key)| (id, key.into())).collect())
}

async fn mark_read(tx: &mut Tx, answers: &[(u64, QuestionId)], reader: &RunRow) -> Res<()> {
    for (id, _) in answers {
        sqlx::query("UPDATE st_questions SET read_by_run_id = ? WHERE id = ?")
            .bind(reader.id)
            .bind(id)
            .execute(&mut *tx.conn)
            .await?;
    }
    Ok(())
}

pub(super) async fn prepare_run(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    preparation: RunPreparation,
) -> Res<Fenced<Prepared>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        // P1: hidden messages are not shown and are read by this run's agent only.
        let hidden = preparation
            .hidden_messages
            .into_iter()
            .map(|mut message| {
                message.visible = false;
                message.for_agent = Some(record.run.agent.clone());
                message
            })
            .collect();
        let hidden_stored: Vec<_> = tx
            .store_messages(hidden, Some(&record))
            .await?
            .into_iter()
            .map(|stored| stored.message.id)
            .collect();
        let answers = unread_answers(&mut tx, &record).await?;
        mark_read(&mut tx, &answers, &record).await?;
        let input_through_seq = tx.scope.last_message_seq;
        sqlx::query(
            "UPDATE st_runs SET model = ?, agent_snapshot = ?, input_through_seq = ? WHERE id = ?",
        )
        .bind(&preparation.model)
        .bind(Json(&preparation.agent_snapshot))
        .bind(input_through_seq)
        .bind(record.id)
        .execute(&mut *tx.conn)
        .await?;
        Ok(Fenced::Applied(Prepared {
            input_through_seq,
            hidden_stored,
            answers_read: answers.into_iter().map(|(_, id)| id).collect(),
        }))
    }
    .await;
    tx.finish(result).await
}

/// Fenced rows omit requests. Load one only when a merge or a private
/// authorization decision actually needs the persisted bindings.
async fn load_request(tx: &mut Tx, record: &mut RunRow) -> Res<()> {
    let Json(request) = sqlx::query_scalar("SELECT request FROM st_runs WHERE id=?")
        .bind(record.id)
        .fetch_one(&mut *tx.conn)
        .await?;
    record.run.request = request;
    Ok(())
}

pub(super) async fn begin_step(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    step: StepStart,
) -> Res<Fenced<StepInput>> {
    let (mut tx, mut record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        let answers = unread_answers(&mut tx, &record).await?;
        // B2, B3: only an ordinary queued turn of the same agent and requester.
        let merge = if step.merge_queued && record.run.request.dispatch_id.is_none() {
            let requester = rows::author_column(record.run.requested_by.as_ref());
            let queued = tx.queued_run_of(&record.run.agent, &requester).await?;
            if queued.is_some() {
                load_request(&mut tx, &mut record).await?;
            }
            queued.filter(|queued| crate::rules::mergeable(&record.run, &queued.run))
        } else {
            None
        };
        let mut input_through_seq = record.run.input_through_seq;
        if !answers.is_empty() || merge.is_some() {
            input_through_seq = tx.scope.last_message_seq;
            mark_read(&mut tx, &answers, &record).await?;
            if let Some(merged) = &merge {
                sqlx::query(
                    "UPDATE st_runs SET status = 'merged', merged_into_run_id = ?, finished_at = ? \
                     WHERE id = ?",
                )
                .bind(record.id)
                .bind(time::OffsetDateTime::from(tx.now))
                .bind(merged.id)
                .execute(&mut *tx.conn)
                .await?;
                sqlx::query(
                    "UPDATE st_runs SET starts_after_run_id = ? WHERE scope_id = ? \
                     AND starts_after_run_id = ? AND status = 'queued'",
                )
                .bind(record.id)
                .bind(tx.scope.id)
                .bind(merged.id)
                .execute(&mut *tx.conn)
                .await?;
            }
            sqlx::query("UPDATE st_runs SET input_through_seq = ?, request = IF(?, JSON_REMOVE(request, '$.source'), request) WHERE id = ?")
                .bind(input_through_seq)
                .bind(merge.is_some())
                .bind(record.id)
                .execute(&mut *tx.conn)
                .await?;
        }
        // B1: always, with the boundary as it is after this call.
        let model_call_id =
            add_model_call(&mut tx, &record, &step.model_call, Some(input_through_seq)).await?;
        Ok(Fenced::Applied(StepInput {
            input_through_seq,
            answers_read: answers.into_iter().map(|(_, id)| id).collect(),
            merged: merge.into_iter().map(|merged| merged.run.run_id).collect(),
            model_call_id,
        }))
    }
    .await;
    tx.finish(result).await
}

async fn add_model_call(
    tx: &mut Tx,
    run: &RunRow,
    start: &ModelCallStart,
    input_through_seq: Option<u64>,
) -> Res<u64> {
    let done = sqlx::query(
        "INSERT INTO st_model_calls (run_id, attempt, step, purpose, input_through_seq, provider, \
         model, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(run.id)
    .bind(run.run.attempt)
    .bind(start.step)
    .bind(start.purpose.as_str())
    .bind(input_through_seq)
    .bind(&start.provider)
    .bind(&start.model)
    .bind(time::OffsetDateTime::from(tx.now))
    .execute(&mut *tx.conn)
    .await?;
    Ok(done.last_insert_id())
}

/// M3: a model call's usage, on a row of this run. Another run's row, or none, is left alone.
async fn finish_call(tx: &mut Tx, run: &RunRow, finish: ModelCallFinish) -> Res<()> {
    sqlx::query(
        "UPDATE st_model_calls SET input_tokens = ?, output_tokens = ?, token_usage = ?, \
         usage_estimated = ?, detail = ?, finished_at = ? WHERE id = ? AND run_id = ?",
    )
    .bind(u32::try_from(finish.usage.input_tokens).unwrap_or(u32::MAX))
    .bind(u32::try_from(finish.usage.output_tokens).unwrap_or(u32::MAX))
    .bind(Json(&finish.usage))
    .bind(finish.usage_estimated)
    .bind(finish.detail.map(Json))
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(finish.id)
    .bind(run.id)
    .execute(&mut *tx.conn)
    .await?;
    Ok(())
}

pub(super) async fn write_step(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    step: StepWrite,
) -> Res<Fenced<StepWritten>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        let assistant = step.messages.iter().rposition(|message| message.role == Role::Assistant);
        if !step.tool_calls.is_empty() {
            let Some(assistant) = assistant else {
                // S1: the calls have no message to belong to.
                return Err(Error::invalid_argument(
                    "tool calls need the assistant message that made them",
                )
                .into());
            };
            // S1: calls belong to a new assistant message; one already stored (K4) takes none.
            if tx.message_seq(&step.messages[assistant]).await?.is_some() {
                return Err(Error::invalid_argument(
                    "tool calls need a new assistant message: this one is already stored",
                )
                .into());
            }
        }
        let message_seqs: Vec<u64> = tx
            .keep_messages(step.messages, Some(&record))
            .await?
            .iter()
            .map(super::tx::Kept::seq)
            .collect();
        if let Some(assistant) = assistant
            && !step.tool_calls.is_empty()
        {
            // keep_messages returns one sequence for every input, including echoes.
            let message_seq = message_seqs[assistant];
            for (at, call) in step.tool_calls.into_iter().enumerate() {
                let ordinal = u16::try_from(at)
                    .map_err(|_| Error::invalid_argument("an assistant message made too many tool calls"))?;
                // `uq_tool_calls_key` refuses a key the thread has: the step is refused atomically.
                sqlx::query(
                    "INSERT INTO st_tool_calls (scope_id, message_seq, ordinal, tool_call_key, run_id, \
                     name, arguments, runs_on, status, created_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?)",
                )
                .bind(tx.scope.id)
                .bind(message_seq)
                .bind(ordinal)
                .bind(call.tool_call_id.as_str())
                .bind(record.id)
                .bind(&call.name)
                .bind(&call.arguments)
                .bind(call.runs_on.as_str())
                .bind(time::OffsetDateTime::from(tx.now))
                .execute(&mut *tx.conn)
                .await.map_err(|error| unique_key_error(error, "tool call", call.tool_call_id.as_str()))?;
            }
        }
        let events = tx.append_events(Some(record.id), step.events).await?;
        if let Some(finish) = step.model_call {
            finish_call(&mut tx, &record, finish).await?;
        }
        Ok(Fenced::Applied(StepWritten {
            message_seqs,
            events,
        }))
    }
    .await;
    tx.finish(result).await
}

async fn invocation_deadline(tx: &mut Tx) -> Res<Option<time::UtcDateTime>> {
    if !tx
        .scope
        .key
        .standalone_root()
        .is_some_and(stonetread_core::ToolInvocation::is_root)
    {
        return Ok(None);
    }
    let entry = super::input::read_entry(tx, crate::invocation::KEY).await?;
    Ok(crate::invocation::deadline(&tx.scope.key, entry.as_ref())?)
}

pub(super) async fn start_tool_calls(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    calls: Vec<ToolCallStart>,
) -> Res<Fenced<Vec<ToolCallStarted>>> {
    let kind = if crate::checks::needs_owner_check(run, &calls) {
        Write::CheckOwner
    } else {
        Write::Local
    };
    let (mut tx, mut record) = match checked(store, run, fence, kind).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        let stopped = if run
            .scope
            .standalone_root()
            .is_some_and(stonetread_core::ToolInvocation::is_root)
        {
            record.run.cancel_requested_at.is_some()
                || invocation_deadline(&mut tx)
                    .await?
                    .is_some_and(|end| end <= tx.now)
        } else if kind == Write::CheckOwner && tx.scope.parent_id.is_some() {
            // The normal write fence omits the request. Only a private batch
            // that can reuse authorization needs to recheck the owning wait.
            load_request(&mut tx, &mut record).await?;
            tx.scope.deleted
                || tx.scope.archived
                || record.run.cancel_requested_at.is_some()
                || !super::input::still_waiting(
                    &mut tx,
                    &record.run,
                    crate::checks::WaitCheck::Commit,
                )
                .await?
        } else {
            false
        };
        let mut started = Vec::new();
        for start in calls {
            started.push(start_call(&mut tx, start, record.id, stopped).await?);
        }
        Ok(Fenced::Applied(started))
    }
    .await;
    tx.finish(result).await
}

/// S2, S3, S4, S6 for one call. With `AllowedBy::Grant`, the statement that marks the call
/// running checks the grant is live, so a revoke committed just before stops it (storage.md
/// "기억한 승인으로 실행할 때").
async fn start_call(
    tx: &mut Tx,
    start: ToolCallStart,
    owner_id: u64,
    stopped: bool,
) -> Res<ToolCallStarted> {
    let found: Option<(String, u8, Option<u64>, bool)> = sqlx::query_as(
        "SELECT status, retries, result_seq, account IS NULL AND account_owner IS NULL AND tool_target IS NULL FROM st_tool_calls WHERE scope_id = ? AND tool_call_key = ?",
    )
    .bind(tx.scope.id)
    .bind(start.tool_call_id.as_str())
    .fetch_optional(&mut *tx.conn)
    .await?;
    let Some((status, retries, result_seq, unbound)) = found else {
        // S2: the whole write fails.
        return Err(Error::new(
            ErrorCode::ToolCallNotFound,
            format!("tool call `{}` is not in the thread", start.tool_call_id),
        )
        .into());
    };
    let current = ToolCallStatus::parse(&status)
        .ok_or_else(|| Error::store(format!("unknown tool call status `{status}`")))?;
    if stopped {
        if matches!(current, ToolCallStatus::Pending | ToolCallStatus::Approved) {
            sqlx::query(
                "UPDATE st_tool_calls SET status='cancelled', finished_at=? \
                 WHERE scope_id=? AND tool_call_key=?",
            )
            .bind(time::OffsetDateTime::from(tx.now))
            .bind(tx.scope.id)
            .bind(start.tool_call_id.as_str())
            .execute(&mut *tx.conn)
            .await?;
            return Ok(ToolCallStarted::WrongStatus(ToolCallStatus::Cancelled));
        }
        return Ok(ToolCallStarted::WrongStatus(current));
    }
    let from_status = if start.retry {
        current == ToolCallStatus::Approved
            || current == ToolCallStatus::Unknown && result_seq.is_none()
    } else {
        match start.allowed_by {
            AllowedBy::Gate | AllowedBy::Grant => current == ToolCallStatus::Pending,
            AllowedBy::Approval => current == ToolCallStatus::Approved,
        }
    };
    if !from_status {
        return Ok(ToolCallStarted::WrongStatus(current));
    }
    if start.retry && retries > 0 {
        return Ok(ToolCallStarted::RetryUsed);
    }
    let mut sql = String::from(
        "UPDATE st_tool_calls SET status = 'running', allowed_by = ?, grant_id = ?, \
         started_at = ?, retries = IF(?, 1, retries), error = IF(?, NULL, error), \
         account = IF(?, ?, account), account_owner = IF(?, ?, account_owner), tool_target=IF(?, ?, tool_target) WHERE scope_id = ? AND tool_call_key = ? AND status = ?",
    );
    let by_grant = start.allowed_by == AllowedBy::Grant;
    if by_grant {
        let _ = write!(sql, " AND {}", super::grants::LIVE_GRANT);
    }
    let account = start.account.as_deref();
    let owner = start.account_owner.as_ref().map(Author::id);
    let target = start.target.as_ref().map(ToolTarget::as_str);
    let mut update = sqlx::query(AssertSqlSafe(sql))
        .bind(start.allowed_by.as_str())
        .bind(start.grant_id.map(|grant| grant.0))
        .bind(time::OffsetDateTime::from(tx.now))
        .bind(start.retry)
        // S4: a retry starts with no error: this attempt gives its own.
        .bind(start.retry)
        .bind(unbound)
        .bind(account)
        .bind(unbound)
        .bind(owner)
        .bind(unbound)
        .bind(target)
        .bind(tx.scope.id)
        .bind(start.tool_call_id.as_str())
        .bind(current.as_str());
    if by_grant {
        update = update
            .bind(owner_id)
            .bind(start.grant_id.map(|grant| grant.0))
            // Grants use empty strings for missing selectors, calls use NULL.
            .bind(account.unwrap_or_default())
            .bind(owner.unwrap_or_default())
            .bind(target.unwrap_or_default())
            .bind(account)
            .bind(owner)
            .bind(target)
            .bind(time::OffsetDateTime::from(tx.now));
    }
    let done = update.execute(&mut *tx.conn).await?;
    Ok(if done.rows_affected() == 1 {
        ToolCallStarted::Started
    } else {
        ToolCallStarted::GrantGone
    })
}

pub(super) async fn update_tool_calls(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    updates: Vec<ToolCallUpdate>,
    events: Vec<EventDraft>,
) -> Res<Fenced<Vec<bool>>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        let mut changed = Vec::new();
        for update in updates {
            changed.push(tx.update_call(&record, update).await?);
        }
        tx.append_events(Some(record.id), events).await?;
        Ok(Fenced::Applied(changed))
    }
    .await;
    tx.finish(result).await
}

async fn insert_question(
    tx: &mut Tx,
    run: &RunRow,
    new: NewQuestion,
    blocking: bool,
    expires_at: Option<UtcDateTime>,
) -> Res<()> {
    sqlx::query(
        "INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, blocking, \
         gates_call, tool_call_key, body, status, expires_at, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?)",
    )
    .bind(new.question_id.as_str())
    .bind(tx.scope.id)
    .bind(run.id)
    .bind(run.run.agent.as_str())
    .bind(new.kind.as_str())
    .bind(blocking)
    .bind(new.gates_call)
    .bind(
        new.tool_call_id
            .as_ref()
            .map(|call| call.as_str().to_owned()),
    )
    .bind(Json(&new.body))
    .bind(expires_at.map(time::OffsetDateTime::from))
    .bind(time::OffsetDateTime::from(tx.now))
    .execute(&mut *tx.conn)
    .await
    .map_err(|error| unique_key_error(error, "question", new.question_id.as_str()))?;
    tx.scope.no_questions = false;
    Ok(())
}

pub(super) async fn post_question(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    post: PostQuestion,
) -> Res<Fenced<PostedQuestion>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        let id = post.question.question_id.clone();
        // Q1: a question id once per thread; asking again in the same order writes nothing. A
        // posted question never blocks.
        if tx.question(id.as_str()).await?.is_none() {
            let expires_at = post
                .question
                .expires_in
                .map(|expires_in| later(tx.now, expires_in));
            insert_question(&mut tx, &record, post.question, false, expires_at).await?;
            tx.store_message(post.card, Some(&record)).await?;
        }
        if let Some(result) = post.result {
            tx.update_call(&record, result).await?;
        }
        tx.append_events(Some(record.id), post.events).await?;
        Ok(Fenced::Applied(PostedQuestion { id }))
    }
    .await;
    tx.finish(result).await
}

/// SP1: the step's `delegate_task` calls wait for their sub-agents, with their questions.
pub(super) async fn park_subagents(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    park: SubagentPark,
) -> Res<Fenced<()>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        // SP3: in an archived thread, or for a run that was asked to stop, the calls are
        // parked closed, as K6 or X1 would close them. Their plan ends with them.
        let archived = tx.scope.archived || record.run.cancel_requested_at.is_some();
        if archived
            && !park.questions.is_empty()
            && let Some(id) = &record.run.request.dispatch_id
        {
            super::dispatch::cancel(&mut tx, id, &record.run.run_id).await?;
        }
        for mut new in park.questions {
            // SP1: never a gate's question.
            new.gates_call = false;
            // SP1: the call's own `subagent` question, there already (a lost reply), is not
            // written again and its call stays as it is; any other question of that id is not
            // this call's.
            if let Some((_, had)) = tx.question(new.question_id.as_str()).await? {
                if had.kind == QuestionKind::Subagent && had.tool_call_id == new.tool_call_id {
                    continue;
                }
                return Err(Error::invalid_argument(format!(
                    "question `{}` is already in the thread for another wait",
                    new.question_id
                ))
                .into());
            }
            let call = new
                .tool_call_id
                .as_ref()
                .map_or_else(String::new, |call| call.as_str().to_owned());
            let known: Option<String> = sqlx::query_scalar(
                "SELECT status FROM st_tool_calls WHERE scope_id = ? AND tool_call_key = ? \
                 FOR UPDATE",
            )
            .bind(tx.scope.id)
            .bind(&call)
            .fetch_optional(&mut *tx.conn)
            .await?;
            let Some(status) = known else {
                // SP2.
                return Err(Error::invalid_argument(format!(
                    "question `{}` names a call that is not in the thread",
                    new.question_id
                ))
                .into());
            };
            // SP2: only a call that has not begun waits for a sub-agent.
            if status != "pending" {
                return Err(Error::invalid_argument(format!(
                    "call `{call}` is {status}, not pending: it cannot wait for a sub-agent"
                ))
                .into());
            }
            sqlx::query(
                "UPDATE st_tool_calls SET status = ?, \
                 finished_at = IF(? = 'cancelled', ?, finished_at) \
                 WHERE scope_id = ? AND tool_call_key = ?",
            )
            .bind(if archived {
                "cancelled"
            } else {
                "awaiting_subagent"
            })
            .bind(if archived {
                "cancelled"
            } else {
                "awaiting_subagent"
            })
            .bind(time::OffsetDateTime::from(tx.now))
            .bind(tx.scope.id)
            .bind(&call)
            .execute(&mut *tx.conn)
            .await?;
            let question_id = new.question_id.clone();
            let expires_at = new.expires_in.map(|expires_in| later(tx.now, expires_in));
            insert_question(&mut tx, &record, new, true, expires_at).await?;
            if archived {
                sqlx::query(
                    "UPDATE st_questions SET status = 'cancelled' \
                     WHERE scope_id = ? AND question_key = ?",
                )
                .bind(tx.scope.id)
                .bind(question_id.as_str())
                .execute(&mut *tx.conn)
                .await?;
            }
        }
        tx.append_events(Some(record.id), park.events).await?;
        Ok(Fenced::Applied(()))
    }
    .await;
    tx.finish(result).await
}

pub(super) async fn save_compaction(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    compaction: NewCompaction,
) -> Res<Fenced<()>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        // M1, `uq_compactions_through`: the same thread, agent and range again does not write
        // the summary again.
        // Rebuilding an invalidated legacy compaction at the same cut replaces it once.
        // A valid compaction remains immutable.
        sqlx::query(
            "INSERT INTO st_compactions (scope_id, agent_key, through_seq, summary, detail, run_id, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?) AS incoming
             ON DUPLICATE KEY UPDATE
             summary = IF(context_usable,st_compactions.summary,incoming.summary),
             detail = IF(context_usable,st_compactions.detail,incoming.detail),
             run_id = IF(context_usable,st_compactions.run_id,incoming.run_id),
             created_at = IF(context_usable,st_compactions.created_at,incoming.created_at), context_usable = TRUE",
        )
        .bind(tx.scope.id)
        .bind(compaction.agent.as_str())
        .bind(compaction.through_seq)
        .bind(&compaction.summary)
        .bind(Json(&compaction.detail))
        .bind(record.id)
        .bind(time::OffsetDateTime::from(tx.now))
        .execute(&mut *tx.conn)
        .await?;
        // Its model call row is finished even when the summary was there already (M3).
        if let Some(finish) = compaction.model_call {
            finish_call(&mut tx, &record, finish).await?;
        }
        Ok(Fenced::Applied(()))
    }
    .await;
    tx.finish(result).await
}

/// M2.
pub(super) async fn start_model_call(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    call: ModelCallStart,
) -> Res<Fenced<u64>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        let id = add_model_call(&mut tx, &record, &call, None).await?;
        Ok(Fenced::Applied(id))
    }
    .await;
    tx.finish(result).await
}

/// M3.
pub(super) async fn finish_model_call(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    finish: ModelCallFinish,
) -> Res<Fenced<()>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Local).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let result: Res<_> = async {
        finish_call(&mut tx, &record, finish).await?;
        Ok(Fenced::Applied(()))
    }
    .await;
    tx.finish(result).await
}

/// F6: close outstanding calls on failure, report cancellations and reserve the run
/// that reads early results, if the parent can still continue.
async fn finish_subagents(
    tx: &mut Tx,
    record: &RunRow,
    status: RunStatus,
    queued: &mut Vec<stonetread_core::RunId>,
) -> Res<Vec<stonetread_core::ThreadNews>> {
    if tx.scope.no_questions {
        return Ok(Vec::new());
    }
    // F6: a run that failed or was stopped leaves no call parked.
    if matches!(status, RunStatus::Failed | RunStatus::Cancelled) {
        tx.close_parked(record.id).await?;
    }
    // F1: the plan sees this run still in progress, and this run's new interrupts. F6: and
    // its parked calls closed while it ran or by this finish, which nothing has told.
    let parked = tx
        .run_questions_where(record.id, "q.kind = 'subagent'")
        .await?;
    let (stopped, resume) = crate::rules::subagent_finish(
        &record.run,
        status,
        tx.scope.archived || tx.scope.deleted,
        parked.iter().map(|(_, question)| question),
    );
    if resume
        && let Some(carrier) = tx.pick_carrier(record.id).await?
        && !queued.contains(&carrier)
    {
        queued.push(carrier);
    }
    Ok(stopped)
}

pub(super) async fn finish_run(
    store: &MysqlStore,
    run: &RunRef,
    fence: Fence,
    finish: RunFinish,
    plan: EventPlan<'_>,
) -> Res<Fenced<RunFinished>> {
    let (mut tx, record) = match checked(store, run, fence, Write::Finish).await? {
        Ok(go) => go,
        Err(miss) => return Ok(miss.fenced()),
    };
    let mut finish = finish;
    let parent_closed = tx.scope.parent_id.is_some() && (tx.scope.deleted || tx.scope.archived);
    let dropped = crate::finish::stopped(&mut finish, &record.run, parent_closed);
    let result: Res<_> = async {
        let first_written = tx.append_events(Some(record.id), finish.events).await?;
        tx.store_messages(finish.messages, Some(&record)).await?;
        for update in finish.tool_call_updates {
            tx.update_call(&record, update).await?;
        }
        tx.cancel_waiting_calls(&dropped).await?;
        add_questions(
            &mut tx,
            &record,
            finish.questions,
            finish.client_tool_timeout,
        )
        .await?;
        write_contents(
            &mut tx,
            &record,
            finish.state.as_ref(),
            &finish.activities,
            &finish.observers,
            finish.observer_hold,
        )
        .await?;
        if let Some(model_call) = finish.model_call {
            finish_call(&mut tx, &record, model_call).await?;
        }
        // F3: only a run that succeeded queues the reading run.
        let mut queued = if finish.status == RunStatus::Succeeded {
            queue_readers(&mut tx, &record).await?
        } else {
            Vec::new()
        };
        let stopped = finish_subagents(&mut tx, &record, finish.status, &mut queued).await?;
        let moment = ThreadMoment {
            scope: tx.scope.key.clone(),
            running_run: if tx.scope.running_run_id == Some(record.id) {
                Some(record.run.run_id.clone())
            } else {
                tx.running_run_key().await?
            },
            open_interrupts: tx.open_interrupts().await?,
            news: stopped,
            finished_status: Some(finish.status),
        };
        let drafts = crate::checks::planned_events(plan, &moment)?;
        let terminal = tx.append_events(Some(record.id), drafts).await?;
        let last_event_seq = tx.scope.last_event_seq;
        let first_event_seq = record
            .run
            .first_event_seq
            .or(first_written.or(terminal).map(|range| range.first_seq));
        let head = RunFinishHead {
            status: finish.status,
            error: finish.error.as_ref(),
            totals: &finish.totals,
        };
        close_run(
            &mut tx,
            &record,
            &head,
            finish.summary.as_ref(),
            first_event_seq,
        )
        .await?;
        let Some(finished) = tx.run(&run.run_id).await? else {
            return Err(Error::store("the finishing run went missing").into());
        };
        let mut queued_runs = advance_dispatch(&mut tx, &finished).await?;
        for run_id in &queued {
            // Once: F3 may have picked the carrier the plan readies as a reader.
            if queued_runs.iter().any(|run| &run.run_id == run_id) {
                continue;
            }
            if let Some(found) = tx.run(run_id).await? {
                queued_runs.push(found.run);
            }
        }
        Ok(Fenced::Applied(RunFinished {
            events: EventRange {
                first_seq: first_event_seq.unwrap_or(last_event_seq),
                last_seq: last_event_seq,
            },
            run: finished.run,
            queued: queued_runs,
        }))
    }
    .await;
    tx.finish(result).await
}

/// The finished run's dispatch step: it waits, ends, goes on with the run its sub-agents'
/// results reserved (C4), or readies the next step. The runs this readies are returned.
async fn advance_dispatch(tx: &mut Tx, finished: &RunRow) -> Res<Vec<stonetread_core::RunRecord>> {
    let Some(id) = &finished.run.request.dispatch_id else {
        return Ok(Vec::new());
    };
    let carrier = tx
        .runs_where("r.queued_dispatch = ?", &[id.as_str()])
        .await?
        .into_iter()
        .find(|row| row.run.continues.as_ref() == Some(&finished.run.run_id));
    let change = crate::dispatch::Change::Finish {
        status: finished.run.status,
        waits: tx.run_step_waits(finished.id).await?,
        carrier: carrier.as_ref().map(|row| row.run.run_id.clone()),
        reason: finished
            .run
            .error
            .as_ref()
            .map(|e| e.code().as_str().to_owned()),
    };
    let mut readied: Vec<_> = super::dispatch::change(tx, id, &finished.run.run_id, change)
        .await?
        .into_iter()
        .collect();
    if let Some(carrier) = carrier
        && super::dispatch::read(tx, id)
            .await?
            .is_some_and(|plan| plan.ready_for(&carrier.run.run_id))
    {
        readied.push(carrier.run);
    }
    // A plan that ended with this run: nothing will start its reserved run.
    super::dispatch::cancel_queued(tx, id).await?;
    Ok(readied)
}

/// F1: the run's own row (status, error, summary, totals, end, events, the lease cleared) and
/// the thread's `running_run_id` cleared.
async fn close_run(
    tx: &mut Tx,
    record: &RunRow,
    finish: &RunFinishHead<'_>,
    summary: Option<&(String, String)>,
    first_event_seq: Option<u64>,
) -> Res<()> {
    let summary =
        summary.map(|(request, response)| json!({ "request": request, "response": response }));
    sqlx::query(
        "UPDATE st_runs SET status = ?, error_code = ?, error_message = ?, summary = ?, \
         token_usage = ?, finished_at = ?, lease_owner = NULL, lease_until = NULL, \
         last_event_seq = ?, first_event_seq = ? WHERE id = ?",
    )
    .bind(finish.status.as_str())
    .bind(finish.error.map(|error| error.code().as_str()))
    .bind(finish.error.map(|error| error.message().to_owned()))
    .bind(summary.map(Json))
    .bind(Json(finish.totals))
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(tx.scope.last_event_seq)
    .bind(first_event_seq)
    .bind(record.id)
    .execute(&mut *tx.conn)
    .await?;
    sqlx::query(
        "UPDATE st_execution_scopes SET running_run_id = NULL WHERE id = ? AND running_run_id = ?",
    )
    .bind(tx.scope.id)
    .bind(record.id)
    .execute(&mut *tx.conn)
    .await?;
    Ok(())
}

/// What `close_run` reads of a finish.
struct RunFinishHead<'a> {
    status: RunStatus,
    error: Option<&'a Error>,
    totals: &'a stonetread_core::RunTotals,
}

/// F1: the thread's shared state (when given), the final content of the activity messages, and
/// one outbox row per observer.
async fn write_contents(
    tx: &mut Tx,
    record: &RunRow,
    state: Option<&Value>,
    activities: &[(stonetread_core::MessageId, stonetread_core::JsonObject)],
    observers: &[String],
    observer_hold: Duration,
) -> Res<()> {
    if let Some(state) = state {
        sqlx::query("UPDATE st_execution_scopes SET state = ? WHERE id = ? AND deleted_at IS NULL")
            .bind(Json(state))
            .bind(tx.scope.id)
            .execute(&mut *tx.conn)
            .await?;
    }
    for (message_id, content) in activities {
        // The one rewrite of a message row storage.md allows.
        sqlx::query(
            "UPDATE st_messages SET body = JSON_SET(body, '$.activity.content', CAST(? AS JSON)) \
             WHERE scope_id = ? AND for_agent_key = '' AND message_key = ? AND role = 'activity' \
             AND JSON_CONTAINS_PATH(body, 'one', '$.activity')",
        )
        .bind(Value::Object(content.clone()).to_string())
        .bind(tx.scope.id)
        .bind(message_id.as_str())
        .execute(&mut *tx.conn)
        .await?;
    }
    outbox_rows(tx, record.id, observers, observer_hold).await
}

pub(super) async fn outbox_rows(
    tx: &mut Tx,
    id: u64,
    observers: &[String],
    observer_hold: Duration,
) -> Res<()> {
    let next_attempt_at = later(tx.now, observer_hold);
    for observer in observers {
        // `st_observer_outbox`'s primary key refuses a name given twice.
        sqlx::query(
            "INSERT INTO st_observer_outbox (run_id, observer, next_attempt_at, created_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(observer)
        .bind(time::OffsetDateTime::from(next_attempt_at))
        .bind(time::OffsetDateTime::from(tx.now))
        .execute(&mut *tx.conn)
        .await?;
    }
    Ok(())
}

/// F3: the answers of the finishing run's agent that no run has read get the run that reads
/// them (C3). The runs picked or made, once each.
async fn queue_readers(tx: &mut Tx, finishing: &RunRow) -> Res<Vec<stonetread_core::RunId>> {
    if tx.scope.no_questions {
        return Ok(Vec::new());
    }
    // C3 needs only the asking run id. No question payload, run key
    // translation or history scan; keep the question id order.
    let unread: Vec<u64> = sqlx::query_scalar(
        "SELECT q.run_id FROM st_questions q FORCE INDEX (ix_questions_unread) \
         JOIN st_runs a ON a.id = q.run_id AND a.scope_id = q.scope_id \
         WHERE q.scope_id=? AND q.agent_key=? AND q.status='answered' AND q.blocking=0 \
           AND q.read_by_run_id IS NULL ORDER BY q.id",
    )
    .bind(tx.scope.id)
    .bind(finishing.run.agent.as_str())
    .fetch_all(&mut *tx.conn)
    .await?;
    let mut queued = Vec::new();
    for asking in unread {
        if let Some(reader) = tx.pick_reader(asking, Some(finishing.id)).await?
            && !queued.contains(&reader)
        {
            queued.push(reader);
        }
    }
    Ok(queued)
}

/// F2 and F5 for the blocking questions a run ends on.
async fn add_questions(
    tx: &mut Tx,
    run: &RunRow,
    questions: Vec<NewQuestion>,
    client_tool_timeout: Duration,
) -> Res<()> {
    let deadline = if questions.is_empty() {
        None
    } else {
        invocation_deadline(tx).await?
    };
    let mut new_client_tools = Vec::new();
    for new in questions {
        if tx.question(new.question_id.as_str()).await?.is_some() {
            // `uq_questions_key`: the whole finish fails.
            return Err(Error::invalid_argument(format!(
                "question `{}` is already in the thread",
                new.question_id
            ))
            .into());
        }
        if new.blocking
            && let Some(call) = &new.tool_call_id
        {
            let waits = match new.kind {
                QuestionKind::ClientTool => "awaiting_client",
                _ => "awaiting_approval",
            };
            sqlx::query(
                "UPDATE st_tool_calls SET status = ? WHERE scope_id = ? AND tool_call_key = ? \
                 AND status IN ('pending', 'unknown')",
            )
            .bind(waits)
            .bind(tx.scope.id)
            .bind(call.as_str())
            .execute(&mut *tx.conn)
            .await?;
        }
        if new.kind == QuestionKind::ClientTool {
            new_client_tools.push(new.question_id.to_string());
        }
        let expires_at = crate::invocation::clip(
            new.expires_in.map(|expires_in| later(tx.now, expires_in)),
            deadline,
        );
        let blocking = new.blocking;
        insert_question(tx, run, new, blocking, expires_at).await?;
    }
    // F5: the client tool clock runs only while the thread has no pending interrupt.
    if tx.interrupt_count().await? > 0 {
        sqlx::query(
            "UPDATE st_questions SET expires_at = NULL WHERE scope_id = ? AND status = 'pending' \
             AND kind = 'client_tool'",
        )
        .bind(tx.scope.id)
        .execute(&mut *tx.conn)
        .await?;
    } else if !new_client_tools.is_empty() {
        let sql = format!(
            "UPDATE st_questions SET expires_at = ? WHERE scope_id = ? AND question_key IN ({})",
            super::tx::text_members(new_client_tools.len())
        );
        let mut update = sqlx::query(AssertSqlSafe(sql))
            .bind(time::OffsetDateTime::from(later(
                tx.now,
                client_tool_timeout,
            )))
            .bind(tx.scope.id);
        let new_client_tools = super::tx::text_parameters(new_client_tools);
        for key in &new_client_tools {
            update = update.bind(key.as_str());
        }
        update.execute(&mut *tx.conn).await?;
    }
    Ok(())
}

// ---- the write cycle ----

/// A string as a MySQL literal that cannot be anything else: its bytes in hex, read in
/// `charset`.
fn literal(value: &str, charset: &str) -> String {
    format!("CONVERT(X'{}' USING {charset})", hex::encode(value))
}

/// W6: every batch in one transaction and one round trip, its commit included (storage.md
/// "쓰기 주기"). Each batch is judged on its own by its own write check; a batch that does not
/// match writes nothing. The values are written into the statements as hex literals, since a
/// text protocol batch takes no parameters.
pub(super) async fn flush_events(
    store: &MysqlStore,
    batches: Vec<EventBatch>,
) -> Result<Vec<Fenced<EventRange>>> {
    // M-10: no batch, nothing to send.
    if batches.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(empty) = batches.iter().find(|batch| batch.events.is_empty()) {
        return Err(Error::invalid_argument(format!(
            "a batch for run `{}` has no events",
            empty.run.run_id
        )));
    }
    let scripts = flush_scripts(flush_statements(&batches, store.clock.micros()));
    let began = std::time::Instant::now();
    let mut tried = 0;
    loop {
        tried += 1;
        match run_flush(store, &scripts, batches.len()).await {
            Ok(found) => {
                return Ok(found
                    .into_iter()
                    .zip(&batches)
                    .map(|(found, batch)| match found {
                        Flushed::Applied(last) => {
                            let n = u64::try_from(batch.events.len()).unwrap_or(u64::MAX);
                            Fenced::Applied(EventRange {
                                first_seq: last + 1 - n,
                                last_seq: last,
                            })
                        }
                        Flushed::Missed(row) => judge(row, batch.fence, false)
                            .unwrap_or(Miss::OutOfStep)
                            .fenced(),
                    })
                    .collect());
            }
            Err(error) if super::again(&error, tried, began) => {
                super::tell_retry(&error, tried);
                tokio::time::sleep(super::pause(tried)).await;
            }
            Err(error) => return Err(store.failed(error).await),
        }
    }
}

/// What one batch of a flush found.
enum Flushed {
    /// Written; the last event's sequence number.
    Applied(u64),
    /// Not written; the run row as it is.
    Missed(Option<(u32, u32, RunStatus)>),
}

/// The most text one round trip of a write cycle sends (M-1): far under the server's 64 MB
/// packet. A normal cycle is a few kilobytes and one round trip; only a cycle above this is
/// split into several, all in its one transaction.
const SCRIPT_BUDGET: usize = 16 * 1024 * 1024;

/// The statements of one write cycle, in order, the first opening its transaction and the last
/// answering and committing. The batches go in the order of their thread's row id, and each
/// takes its thread row before its write check: thread row, then run row, as in every other
/// transaction, and two cycles take their thread rows in one order. A batch's events go in as
/// few multi-row inserts as the size budget allows. The variables keep each batch's index, so
/// the last `SELECT` answers in the order the batches came.
fn flush_statements(batches: &[EventBatch], offset: i64) -> Vec<String> {
    let now = format!("(UTC_TIMESTAMP(6) + INTERVAL {offset} MICROSECOND)");
    // `READ COMMITTED` for this transaction, whatever pool the connection came from (an
    // application's may be at `REPEATABLE READ`), at no cost: it is part of the round trip.
    let mut statements = vec![
        "SET TRANSACTION ISOLATION LEVEL READ COMMITTED".to_owned(),
        "START TRANSACTION".to_owned(),
    ];
    let mut order: Vec<usize> = (0..batches.len()).collect();
    order.sort_by_key(|&i| (batches[i].run.scope.storage_key(), i));
    for i in order {
        let batch = &batches[i];
        // A thread that does not exist: no row can match, and the batch is lost (W7).
        let thread = format!("@thread{i}");
        let scope_key = literal(&batch.run.scope.storage_key(), "ascii");
        let run_key = literal(batch.run.run_id.as_str(), "ascii");
        let n = batch.events.len();
        // The thread row first (`INTO` a variable: no result set), then the write check.
        statements.extend([
            format!("SET @thread{i} = NULL"),
            format!("SELECT id FROM st_execution_scopes WHERE scope_key = {scope_key} FOR UPDATE INTO @thread{i}"),
            format!(
                "UPDATE st_runs SET write_seq = write_seq + 1 WHERE scope_id = {thread} \
                 AND run_key = {run_key} AND attempt = {attempt} AND write_seq = {write_seq} \
                 AND status = 'running'",
                attempt = batch.fence.attempt,
                write_seq = batch.fence.write_seq,
            ),
            format!("SET @ok{i} = ROW_COUNT()"),
            format!(
                "SET @run{i} = (SELECT id FROM st_runs WHERE scope_id = {thread} \
                 AND run_key = {run_key})"
            ),
            format!(
                "SET @row{i} = (SELECT CONCAT(attempt, ',', write_seq, ',', status) \
                 FROM st_runs WHERE scope_id = {thread} AND run_key = {run_key})"
            ),
            format!(
                "UPDATE st_execution_scopes SET last_event_seq = LAST_INSERT_ID(last_event_seq + {n}), \
                 oldest_event_at = COALESCE(oldest_event_at, {now}) \
                 WHERE id = {thread} AND @ok{i} = 1"
            ),
            format!("SET @last{i} = IF(@ok{i} = 1, LAST_INSERT_ID(), NULL)"),
        ]);
        // One insert of many rows (a row constructor each), cut where the budget says.
        let head = format!(
            "INSERT INTO st_events (scope_id, seq, run_id, event_type, payload, created_at) \
             SELECT {thread}, @last{i} - v.back, @run{i}, v.event_type, \
             CAST(v.payload AS JSON), {now} FROM (VALUES "
        );
        let tail = format!(") AS v (back, event_type, payload) WHERE @ok{i} = 1");
        let mut insert = String::new();
        for (k, event) in batch.events.iter().enumerate() {
            let row = format!(
                "ROW({back}, {event_type}, {payload})",
                back = n - 1 - k,
                event_type = literal(&event.event_type, "ascii"),
                payload = literal(&event.payload.to_string(), "utf8mb4"),
            );
            if !insert.is_empty() && insert.len() + row.len() > SCRIPT_BUDGET {
                statements.push(format!("{head}{insert}{tail}"));
                insert.clear();
            }
            if !insert.is_empty() {
                insert.push_str(", ");
            }
            insert.push_str(&row);
        }
        statements.push(format!("{head}{insert}{tail}"));
    }
    let answers: Vec<String> = (0..batches.len())
        .map(|i| format!("@ok{i}, @last{i}, @row{i}"))
        .collect();
    statements.push(format!("SELECT {}", answers.join(", ")));
    statements.push("COMMIT".to_owned());
    statements
}

/// The statements as scripts of at most the budget each (one statement larger than the budget
/// is a script of its own): one script for a normal cycle.
fn flush_scripts(statements: Vec<String>) -> Vec<String> {
    let mut scripts = Vec::new();
    let mut script = String::new();
    for statement in statements {
        if !script.is_empty() && script.len() + statement.len() + 2 > SCRIPT_BUDGET {
            scripts.push(std::mem::take(&mut script));
        }
        script.push_str(&statement);
        script.push_str(";\n");
    }
    scripts.push(script);
    scripts
}

/// One try of a flush, in a task of its own that owns the connection until the script has
/// ended. The script opens its own transaction, which sqlx does not know of: a caller dropped
/// mid-script (a timeout, an abort) would otherwise leave it open on a pooled connection, its
/// locks held, and a later `BEGIN` there would commit half of it. The task always goes on to
/// the commit or to the rollback; the write is made even when nobody waits for its answer (a
/// repeat with the same fence is then `AlreadyApplied`).
async fn run_flush(
    store: &MysqlStore,
    scripts: &[String],
    n: usize,
) -> std::result::Result<Vec<Flushed>, sqlx::Error> {
    let pool = store.pool.clone();
    let scripts = scripts.to_vec();
    tokio::spawn(async move { flush_on(&pool, scripts, n).await })
        .await
        .map_err(|ended| sqlx::Error::Protocol(format!("the write cycle's task ended: {ended}")))?
}

/// The script on one connection, and a rollback when it fails half-way.
async fn flush_on(
    pool: &sqlx::MySqlPool,
    scripts: Vec<String>,
    n: usize,
) -> std::result::Result<Vec<Flushed>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let mut found = Ok(Vec::new());
    for script in scripts {
        found = sqlx::raw_sql(AssertSqlSafe(script))
            .fetch_all(&mut *conn)
            .await;
        if found.is_err() {
            break;
        }
    }
    let rows = match found {
        Ok(rows) => rows,
        Err(error) => {
            // After a lock wait timeout the transaction is still open; after a deadlock InnoDB
            // rolled it back already. Either way nothing of it stays: a connection whose
            // rollback fails is closed, not given back with the script's transaction open.
            if sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await.is_err()
                || super::read_only(&error)
            {
                conn.close_on_drop();
            }
            return Err(error);
        }
    };
    let Some(row) = rows.first() else {
        return Err(sqlx::Error::Protocol(
            "the write cycle returned no row".into(),
        ));
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let ok: Option<i64> = row.try_get(3 * i)?;
        let last: Option<u64> = row.try_get::<Option<u64>, _>(3 * i + 1).or_else(|_| {
            row.try_get::<Option<i64>, _>(3 * i + 1)
                .map(|value| value.and_then(|value| u64::try_from(value).ok()))
        })?;
        let found: Option<String> = row.try_get::<Option<String>, _>(3 * i + 2).or_else(|_| {
            row.try_get::<Option<Vec<u8>>, _>(3 * i + 2)
                .map(|value| value.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
        })?;
        out.push(match (ok, last) {
            (Some(1), Some(last)) => Flushed::Applied(last),
            _ => Flushed::Missed(found.and_then(|found| parse_row(&found))),
        });
    }
    Ok(out)
}

fn parse_row(found: &str) -> Option<(u32, u32, RunStatus)> {
    let mut parts = found.splitn(3, ',');
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        RunStatus::parse(parts.next()?)?,
    ))
}

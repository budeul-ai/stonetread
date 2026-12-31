//! `Questions`, the half that writes from outside a run: answers with their checks, client tool
//! results, people's messages, expiry and stop (overview.md "`Questions`의 run 밖의 반"; runtime.md
//! "`receive`가 저장하는 것", "누가 답할 수 있는가"; storage.md "답"), and the half a run uses to
//! leave questions: pure builders of `NewQuestion`s and cards. The writes are
//! the port's (`post_question`) and the finish's (`RunFinish::questions`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use serde_json::Value;

use stonetread_core::{
    AgentKey, Answer, AnswerKind, Author, CancelOutcome, CancelTarget, ClientToolResult,
    ClosedQuestions, DEFAULT_TOOL_RESULT_LIMIT, Error, ErrorCode, EventTranslator, ExecutionScope,
    ExpiredQuestion, InputOutcome, MayAnswerFn, Message, MessageId, QuestionId, QuestionKind,
    QuestionMessage, QuestionQuery, QuestionRecord, QuestionStatus, Result, RunId, RunRef, Store,
    ThreadInput, ThreadMoment, ToolSpec,
};

use crate::limits;

pub(crate) struct Questions {
    stop_observers: Vec<String>,
    store: Arc<dyn Store>,
    translator: Arc<dyn EventTranslator>,
    may_answer: Option<Arc<MayAnswerFn>>,
    visibility: QuestionVisibility,
    client_tool_timeout: Duration,
    hook_timeout: Option<Duration>,
}

/// What `receive`, `append`, `answer` and `submit_tool_results` hand over: what arrived from
/// outside a run.
pub(crate) struct OutsideInput {
    pub(crate) scope: ExecutionScope,
    /// Who sent it. `None` for `submit_tool_results`, and for `append`, whose messages carry
    /// their own authors.
    pub(crate) by: Option<Author>,
    pub(crate) answers: Vec<Answer>,
    pub(crate) tool_results: Vec<ClientToolResult>,
    pub(crate) messages: Vec<Message>,
    /// `receive` and `append`: skip; `answer`: fail.
    pub(crate) closed: ClosedQuestions,
    /// The screen's client tools, `receive` only: the queued runs this input picks or makes take
    /// them (D1b). `None` from `answer`, `append` and `submit_tool_results`: those runs
    /// inherit at their start.
    pub(crate) client_tools: Option<Vec<ToolSpec>>,
}

impl OutsideInput {
    /// Nothing yet, from nobody: no answers, results, messages or client tools.
    pub(crate) fn new(scope: &ExecutionScope, closed: ClosedQuestions) -> Self {
        Self {
            scope: scope.clone(),
            by: None,
            answers: Vec::new(),
            tool_results: Vec::new(),
            messages: Vec::new(),
            closed,
            client_tools: None,
        }
    }
}

/// One answer to check for who may give it and what it may remember.
struct Check<'q> {
    question: &'q QuestionRecord,
    answer: Answer,
    answerer: Option<Author>,
}

/// The run body can check access to a previous question without getting a store writer.
#[derive(Clone)]
pub(crate) struct QuestionVisibility {
    pub(crate) check: Option<Arc<stonetread_core::MayViewQuestionFn>>,
    pub(crate) hook_timeout: Option<Duration>,
}

impl QuestionVisibility {
    /// A custom answer hook can depend on the submitted answer. Never call it with a fake answer.
    pub(crate) async fn allows(&self, q: &stonetread_core::PendingQuestion, by: &Author) -> bool {
        if !q.blocking || !q.gates_call || by.validate().is_err() {
            return false;
        }
        let Some(check) = &self.check else {
            return q.default_may_answer(by);
        };
        let result = AssertUnwindSafe(async { check(q, by).await }).catch_unwind();
        let decision = match self.hook_timeout {
            Some(timeout) => tokio::time::timeout(timeout, result).await.ok(),
            None => Some(result.await),
        };
        if let Some(Ok(Ok(visible))) = decision {
            visible
        } else {
            tracing::warn!("approval visibility check failed");
            false
        }
    }

    pub(crate) async fn allows_target(&self, target: &stonetread_core::store::RetryTarget) -> bool {
        self.allows(&target.approval, &target.approved_by).await
            && self.allows(&target.retry, &target.approved_by).await
    }
}

impl Questions {
    pub(crate) async fn may_view_question(
        &self,
        q: &stonetread_core::PendingQuestion,
        by: &Author,
    ) -> bool {
        self.visibility.allows(q, by).await
    }

    pub(crate) async fn allows_target(&self, target: &stonetread_core::store::RetryTarget) -> bool {
        self.visibility.allows_target(target).await
    }

    pub(crate) fn custom_question_policy(&self) -> bool {
        self.may_answer.is_some() || self.visibility.check.is_some()
    }

    pub(crate) fn has_approval_policy(&self) -> bool {
        self.may_answer.is_some() && self.visibility.check.is_some()
    }

    pub(crate) fn new(
        store: Arc<dyn Store>,
        translator: Arc<dyn EventTranslator>,
        may_answer: Option<Arc<MayAnswerFn>>,
        visibility: QuestionVisibility,
        settings: &crate::EngineSettings,
        stop_observers: Vec<String>,
    ) -> Self {
        Self {
            store,
            translator,
            may_answer,
            visibility,
            client_tool_timeout: settings.limits.client_tool_timeout,
            hook_timeout: settings.limits.hook_timeout,
            stop_observers,
        }
    }

    /// The checks, then one `record_input` (storage.md "답": "전부 쓰거나 하나도 쓰지 않는다").
    /// The answers skipped by the checks are in the outcome's `skipped`.
    pub(crate) async fn record(&self, input: OutsideInput) -> Result<InputOutcome> {
        let (input, skipped) = self.prepare(input).await?;
        self.commit(input, skipped).await
    }

    pub(crate) async fn commit(
        &self,
        input: ThreadInput,
        skipped: Vec<QuestionId>,
    ) -> Result<InputOutcome> {
        let plan = |moment: &ThreadMoment| self.translator.news(moment);
        let mut outcome = self.store.record_input(input, &plan).await?;
        for id in skipped {
            if !outcome.skipped.contains(&id) {
                outcome.skipped.push(id);
            }
        }
        Ok(outcome)
    }

    // Only a single private turn may be answered in a delegated submission.
    // An exact RunRef (answer_run) must not bypass the store capability check.
    fn delegation(&self, questions: &[QuestionRecord]) -> Result<Option<RunRef>> {
        let Some(asked) = questions.iter().find(|q| q.body.origin.is_delegated()) else {
            return Ok(None);
        };
        if !self.store.supports_delegated_approvals() {
            return Err(Error::invalid_argument(
                "this store does not support delegated approvals",
            ));
        }
        if questions.iter().any(|q| {
            !q.body.origin.is_delegated() || q.run_id != asked.run_id || q.scope != asked.scope
        }) {
            return Err(Error::invalid_argument(
                "delegated answers must belong to a single asking run",
            ));
        }
        Ok(Some(RunRef::new(&asked.scope, &asked.run_id)))
    }

    pub(crate) async fn prepare(
        &self,
        input: OutsideInput,
    ) -> Result<(ThreadInput, Vec<QuestionId>)> {
        let OutsideInput {
            scope,
            by,
            answers,
            tool_results,
            messages,
            closed,
            client_tools,
        } = input;

        // 1. Every question the answers, the messages and the client tool results name, in one
        // read.
        let questions = self
            .named(&scope, &answers, &messages, &tool_results)
            .await?;
        let delegated = self.delegation(&questions)?;

        // 2 and 3. Closed questions are skipped or fail the call; an answer to a question that
        // does not wait becomes the person's message (api.md "`answer()`").
        let Sorted {
            skipped,
            kept,
            replies,
            mut checks,
        } = sort(&questions, answers, by.as_ref(), closed)?;
        let ordinary = classify_messages(&questions, &messages, by.as_ref(), &mut checks);

        // 4 and 5, answer by answer: may this person answer, and was remembering offered.
        for check in &checks {
            self.check_may_answer(check.question, &check.answer, check.answerer.as_ref())
                .await?;
            check_remember(check)?;
            if let AnswerKind::Reply(value) = &check.answer.kind
                && let Some(schema) = &check.question.body.response_schema
            {
                stonetread_core::limits::check_schema_value(schema, value)?;
            }
        }
        // 4b. With the application's `may_answer` and a person named, a client tool result is
        // checked like an answer; without either it is not.
        if self.may_answer.is_some()
            && let Some(by) = &by
        {
            for result in &tool_results {
                let id = QuestionId::for_call(&result.tool_call_id);
                let Some(question) = pending(&questions, &id) else {
                    continue;
                };
                let answer = Answer::reply(id, Value::String(result.content.clone()));
                self.check_may_answer(question, &answer, Some(by)).await?;
            }
        }

        // A client's result is cut as a server tool's is, at the limit of the agent
        // whose run made the call: one read of that run.
        let mut by_run: HashMap<RunId, usize> = HashMap::new();
        let mut cut = Vec::with_capacity(tool_results.len());
        for mut result in tool_results {
            let id = QuestionId::for_call(&result.tool_call_id);
            let made_by = questions
                .iter()
                .find(|question| question.question_id == id)
                .map(|question| question.run_id.clone());
            let limit = match made_by {
                Some(run_id) => {
                    if let Some(limit) = by_run.get(&run_id) {
                        *limit
                    } else {
                        let run = RunRef {
                            scope: scope.clone(),
                            run_id: run_id.clone(),
                        };
                        let limit = self
                            .store
                            .run(&run)
                            .await?
                            .and_then(|record| record.agent_snapshot)
                            .map_or(DEFAULT_TOOL_RESULT_LIMIT, |snapshot| {
                                snapshot.context_policy.tool_result_limit
                            });
                        by_run.insert(run_id, limit);
                        limit
                    }
                }
                // A result for a call that does not wait: the store ignores it.
                None => DEFAULT_TOOL_RESULT_LIMIT,
            };
            result.content = limits::tool_result(result.content, limit);
            cut.push(result);
        }
        let tool_results = cut;
        // Every field set: `ThreadInput::new`'s 60 s clock is not the engine's.
        let mut input = ThreadInput::new(scope)
            .answers(kept)
            .tool_results(tool_results)
            .reply_messages(replies)
            .messages(messages)
            .closed(closed)
            .client_tool_timeout(self.client_tool_timeout);
        input.delegated = delegated;
        input.by = by;
        input.client_tools = client_tools;
        input.question_messages.extend(ordinary);
        Ok((input, skipped))
    }

    /// The questions the answers and the messages name.
    async fn named(
        &self,
        scope: &ExecutionScope,
        answers: &[Answer],
        messages: &[Message],
        tool_results: &[ClientToolResult],
    ) -> Result<Vec<QuestionRecord>> {
        let mut ids: Vec<QuestionId> = answers
            .iter()
            .map(|answer| answer.question_id.clone())
            .chain(
                messages
                    .iter()
                    .filter_map(|message| message.question_id.clone()),
            )
            .chain(
                tool_results
                    .iter()
                    .map(|result| QuestionId::for_call(&result.tool_call_id)),
            )
            .collect();
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.store
            .questions(&QuestionQuery::new(scope).ids(ids))
            .await
    }

    /// runtime.md "누가 답할 수 있는가": the application's `may_answer`, or the default rule.
    async fn check_may_answer(
        &self,
        question: &QuestionRecord,
        answer: &Answer,
        by: Option<&Author>,
    ) -> Result<()> {
        let by = by.ok_or_else(|| not_allowed(question, None))?;
        if question
            .scope
            .standalone_root()
            .is_some_and(stonetread_core::ToolInvocation::is_root)
            && (!question.to_pending().default_may_answer(by)
                || !self.may_view_question(&question.to_pending(), by).await)
        {
            return Err(not_allowed(question, Some(by)));
        }
        if question.body.origin.is_delegated()
            && !self.may_view_question(&question.to_pending(), by).await
        {
            return Err(not_allowed(question, Some(by)));
        }
        question.check_observation_answer(answer)?;
        let allowed = match &self.may_answer {
            Some(may_answer) => {
                let check = hook_allows(may_answer.as_ref(), question, answer, by);
                match self.hook_timeout {
                    Some(timeout) => {
                        tokio::time::timeout(timeout, check)
                            .await
                            .unwrap_or_else(|_| {
                                tracing::warn!("approval answer check timed out");
                                false
                            })
                    }
                    None => check.await,
                }
            }
            None => question.to_pending().default_may_answer(by),
        };
        if allowed {
            Ok(())
        } else {
            Err(not_allowed(question, Some(by)))
        }
    }

    /// `cancel` with the news plan; the stop that closes the thread's last interrupt restarts
    /// the client tool clock (core F5).
    pub(crate) async fn cancel(&self, target: CancelTarget) -> Result<CancelOutcome> {
        let plan = |moment: &ThreadMoment| self.translator.news(moment);
        if self.stop_observers.is_empty() {
            self.store
                .cancel(target, self.client_tool_timeout, &plan)
                .await
        } else {
            self.store
                .cancel_observed(
                    target,
                    self.client_tool_timeout,
                    &plan,
                    &self.stop_observers,
                )
                .await
        }
    }

    /// `expire_question` with the news plan.
    pub(crate) async fn expire(
        &self,
        scope: &ExecutionScope,
        question_id: &QuestionId,
    ) -> Result<Option<ExpiredQuestion>> {
        let plan = |moment: &ThreadMoment| self.translator.news(moment);
        self.store
            .expire_question(scope, question_id, self.client_tool_timeout, &plan)
            .await
    }

    /// A finished sub-agent's result, delivered to its parent's thread (core A11): the result's
    /// tool message, the call's end and the answered question, from `by`, the sub-agent.
    pub(crate) async fn deliver_subagent(
        &self,
        scope: &ExecutionScope,
        by: Author,
        result: stonetread_core::SubagentResult,
    ) -> Result<InputOutcome> {
        let plan = |moment: &ThreadMoment| self.translator.news(moment);
        let mut input = ThreadInput::new(scope.clone())
            .subagent_results([result])
            .client_tool_timeout(self.client_tool_timeout);
        input.by = Some(by);
        self.store.record_input(input, &plan).await
    }

    /// `delete_thread` with the news plan.
    /// `archive_thread` with the news plan: the parked calls it closes are told (core K6).
    pub(crate) async fn archive_thread(&self, scope: &ExecutionScope) -> Result<CancelOutcome> {
        let plan = |moment: &ThreadMoment| self.translator.news(moment);
        self.store.archive_thread(scope, &plan).await
    }

    pub(crate) async fn delete_thread(&self, scope: &ExecutionScope) -> Result<CancelOutcome> {
        let plan = |moment: &ThreadMoment| self.translator.news(moment);
        self.store.delete_thread(scope, &plan).await
    }
}

/// What the answers come to before the checks of who may answer.
struct Sorted<'q> {
    /// Named a question that is closed or unknown, with `ClosedQuestions::Skip`.
    skipped: Vec<QuestionId>,
    /// Answers to questions that wait, for `record_input`.
    kept: Vec<Answer>,
    /// Answers to questions that do not wait, as the person's messages.
    replies: Vec<Message>,
    checks: Vec<Check<'q>>,
}

fn pending<'q>(questions: &'q [QuestionRecord], id: &QuestionId) -> Option<&'q QuestionRecord> {
    questions
        .iter()
        .find(|question| &question.question_id == id && question.status == QuestionStatus::Pending)
}

/// Checks permission and the submitted choice for each answer.
fn sort<'q>(
    questions: &'q [QuestionRecord],
    answers: Vec<Answer>,
    by: Option<&Author>,
    closed: ClosedQuestions,
) -> Result<Sorted<'q>> {
    let mut sorted = Sorted {
        skipped: Vec::new(),
        kept: Vec::new(),
        replies: Vec::new(),
        checks: Vec::new(),
    };
    for answer in answers {
        let Some(question) = pending(questions, &answer.question_id) else {
            // An unknown question is treated as a closed one.
            match closed {
                ClosedQuestions::Skip => {
                    sorted.skipped.push(answer.question_id);
                    continue;
                }
                ClosedQuestions::Fail => {
                    return Err(Error::question_not_pending(&answer.question_id));
                }
            }
        };
        if question.kind == QuestionKind::ClientTool {
            return Err(Error::invalid_argument(format!(
                "question `{}` is a client tool call: its result comes as a client tool result, not an answer",
                question.question_id
            )));
        }
        if question.kind == QuestionKind::Subagent {
            return Err(Error::invalid_argument(format!(
                "question `{}` waits for a sub-agent: only the engine gives its result",
                question.question_id
            )));
        }
        if question.blocking
            && question.kind == QuestionKind::Input
            && matches!(answer.kind, AnswerKind::Approve)
        {
            // 3b: an input is answered with a reply or a rejection.
            return Err(Error::invalid_argument(format!(
                "question `{}` asks for input: it is answered with a reply or a refusal, not an approval",
                question.question_id
            )));
        }
        sorted.checks.push(Check {
            question,
            answer: answer.clone(),
            answerer: by.cloned(),
        });
        if question.blocking {
            sorted.kept.push(answer);
            continue;
        }
        let AnswerKind::Reply(value) = &answer.kind else {
            return Err(Error::invalid_argument(format!(
                "question `{}` does not wait: it is answered with a reply, not an approval or a refusal",
                question.question_id
            )));
        };
        let content = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let mut message = Message::user(content);
        message.author = by.cloned();
        message.question_id = Some(question.question_id.clone());
        sorted.replies.push(message);
    }
    Ok(sorted)
}

/// A linked message may answer only a question which was checked before the transaction.
fn classify_messages<'q>(
    questions: &'q [QuestionRecord],
    messages: &[Message],
    by: Option<&Author>,
    checks: &mut Vec<Check<'q>>,
) -> BTreeMap<(Option<AgentKey>, MessageId), QuestionMessage> {
    let mut ordinary = BTreeMap::new();
    let mut classified = HashSet::new();
    for message in messages {
        let Some(id) = message.question_id.as_ref() else {
            continue;
        };
        // K4 stores only the first message with this identity. Later copies must not
        // change how that message is stored, even if they instead name a closed question.
        let first = classified.insert((&message.for_agent, &message.id));
        if let Some(question) = pending(questions, id).filter(|q| !q.blocking) {
            checks.push(Check {
                question,
                answer: Answer::reply(id.clone(), Value::String(message.content.clone())),
                answerer: message.author.clone().or_else(|| by.cloned()),
            });
        } else if first {
            ordinary.insert(
                (message.for_agent.clone(), message.id.clone()),
                QuestionMessage::Ordinary,
            );
        }
    }
    ordinary
}

async fn hook_allows(
    may_answer: &MayAnswerFn,
    question: &QuestionRecord,
    answer: &Answer,
    by: &Author,
) -> bool {
    if let Ok(Ok(allowed)) =
        AssertUnwindSafe(async { may_answer(&question.to_pending(), answer, by).await })
            .catch_unwind()
            .await
    {
        allowed
    } else {
        tracing::warn!("approval answer check failed");
        false
    }
}

/// Remembering is offered only by an approval whose body offers a key, and taken only with
/// `Approve` (core A4).
fn check_remember(check: &Check<'_>) -> Result<()> {
    let Some(scope) = check.answer.remember else {
        return Ok(());
    };
    let question = check.question;
    let offered = question.kind == QuestionKind::Approval
        && question
            .body
            .remember
            .as_ref()
            .is_some_and(|offer| offer.allows(scope));
    if offered && check.answer.approves() {
        Ok(())
    } else {
        Err(Error::new(
            ErrorCode::RememberNotOffered,
            format!(
                "question `{}` offers nothing to remember with this answer",
                question.question_id
            ),
        ))
    }
}

fn not_allowed(question: &QuestionRecord, by: Option<&Author>) -> Error {
    let who = by.map_or_else(|| "nobody".to_owned(), |by| format!("`{by}`"));
    Error::new(
        ErrorCode::AnswerNotAllowed,
        format!("{who} may not answer question `{}`", question.question_id),
    )
}

// ---- the in-run half: builders ----

/// What a question of a call shows of the call.
pub(crate) struct CallShown<'a> {
    pub(crate) id: &'a stonetread_core::ToolCallId,
    pub(crate) tool: &'a str,
    pub(crate) arguments: &'a str,
    pub(crate) toolset: Option<&'a str>,
    pub(crate) account: Option<&'a str>,
    pub(crate) account_owner: Option<&'a Author>,
    pub(crate) target: Option<&'a stonetread_core::ToolTarget>,
    pub(crate) authorization: Option<&'a str>,
}

/// An approval (`input == false`) or a gate's input for a call: blocking, gating the call. The
/// remember offer is dropped for a run nobody asked for (storage.md "기억한 승인": "시킨 사람이
/// 없는 run에는 기억할 것을 내놓지 않고").
pub(crate) fn gate_question(
    call: &CallShown<'_>,
    ask: &stonetread_core::Ask,
    input: bool,
    requested_by: Option<&Author>,
    question_timeout: Option<Duration>,
) -> stonetread_core::NewQuestion {
    let remember = if input || requested_by.is_none() {
        None
    } else {
        ask.offer().cloned().map(|mut offer| {
            // Beyond the store's maximum is "never" in practice.
            offer.expires_in = offer
                .expires_in
                .map(|after| limits::duration("a remember offer's expiry", after));
            offer
        })
    };
    stonetread_core::NewQuestion {
        question_id: QuestionId::for_call(call.id),
        kind: if input {
            QuestionKind::Input
        } else {
            QuestionKind::Approval
        },
        blocking: true,
        gates_call: true,
        tool_call_id: Some(call.id.clone()),
        body: stonetread_core::QuestionBody {
            agent_instance: None,
            origin: stonetread_core::CallOrigin::default(),
            message: ask.message.clone(),
            choices: Vec::new(),
            response_schema: if input {
                ask.response_schema.clone()
            } else {
                None
            },
            tool: Some(call.tool.to_owned()),
            arguments: Some(call.arguments.to_owned()),
            requested_by: requested_by.cloned(),
            toolset: call.toolset.map(str::to_owned),
            account: call.account.map(str::to_owned),
            account_owner: call.account_owner.cloned(),
            target: call.target.cloned(),
            remember,
            authorization_fingerprint: call.authorization.map(str::to_owned),
            subagent: None,
        },
        expires_in: ask
            .expires_in
            .map(|after| limits::duration("a gate's expiry", after))
            .or(question_timeout),
    }
}

/// A waiting `ask_user`'s question: blocking, not gating a call.
pub(crate) fn waiting_ask_user(
    call: &stonetread_core::ToolCallId,
    question: &str,
    choices: Vec<String>,
    requested_by: Option<&Author>,
    question_timeout: Option<Duration>,
) -> stonetread_core::NewQuestion {
    stonetread_core::NewQuestion {
        question_id: QuestionId::for_call(call),
        kind: QuestionKind::Input,
        blocking: true,
        gates_call: false,
        tool_call_id: Some(call.clone()),
        body: stonetread_core::QuestionBody {
            message: question.to_owned(),
            choices,
            tool: Some("ask_user".to_owned()),
            requested_by: requested_by.cloned(),
            ..stonetread_core::QuestionBody::default()
        },
        expires_in: question_timeout,
    }
}

/// A question that does not wait: `ask_user` without waiting (`n` = 1) or a tool's `n`-th
/// `cx.post_question` in this execution of the call.
pub(crate) fn posted(
    call: &stonetread_core::ToolCallId,
    n: u32,
    question: &stonetread_core::Question,
    requested_by: Option<&Author>,
    question_timeout: Option<Duration>,
) -> stonetread_core::NewQuestion {
    stonetread_core::NewQuestion {
        question_id: QuestionId::posted(call, n),
        kind: QuestionKind::Input,
        blocking: false,
        gates_call: false,
        tool_call_id: Some(call.clone()),
        body: stonetread_core::QuestionBody {
            message: question.message.clone(),
            choices: question.choices.clone(),
            response_schema: question.response_schema.clone(),
            requested_by: requested_by.cloned(),
            ..stonetread_core::QuestionBody::default()
        },
        expires_in: question
            .expires_in
            .map(|after| limits::duration("a posted question's expiry", after))
            .or(question_timeout),
    }
}

/// A client tool call's question: blocking, not gating; the store sets its clock (F5).
pub(crate) fn client_tool(
    call: &CallShown<'_>,
    requested_by: Option<&Author>,
) -> stonetread_core::NewQuestion {
    stonetread_core::NewQuestion {
        question_id: QuestionId::for_call(call.id),
        kind: QuestionKind::ClientTool,
        blocking: true,
        gates_call: false,
        tool_call_id: Some(call.id.clone()),
        body: stonetread_core::QuestionBody {
            message: String::new(),
            tool: Some(call.tool.to_owned()),
            arguments: Some(call.arguments.to_owned()),
            requested_by: requested_by.cloned(),
            ..stonetread_core::QuestionBody::default()
        },
        expires_in: None,
    }
}

/// A parked `delegate_task` call's question: blocking, not gating, with the sub-agent's task; it
/// expires after the sub-agent's timeout (subagents.md "세워 두기").
pub(crate) fn subagent(
    call: &CallShown<'_>,
    task: stonetread_core::SubagentTask,
    requested_by: Option<&Author>,
    timeout: Duration,
) -> stonetread_core::NewQuestion {
    stonetread_core::NewQuestion {
        question_id: QuestionId::for_call(call.id),
        kind: QuestionKind::Subagent,
        blocking: true,
        gates_call: false,
        tool_call_id: Some(call.id.clone()),
        body: stonetread_core::QuestionBody {
            message: String::new(),
            tool: Some(call.tool.to_owned()),
            arguments: Some(call.arguments.to_owned()),
            requested_by: requested_by.cloned(),
            subagent: Some(task),
            ..stonetread_core::QuestionBody::default()
        },
        expires_in: Some(timeout),
    }
}

/// "Run it again?" for a call whose result is unknown: blocking, gating, nothing to remember;
/// `requested_by` is the requester of the run that made the call.
pub(crate) fn retry(
    call: &CallShown<'_>,
    said: Option<&str>,
    requested_by: Option<&Author>,
    question_timeout: Option<Duration>,
) -> stonetread_core::NewQuestion {
    stonetread_core::NewQuestion {
        question_id: QuestionId::retry_of(call.id),
        kind: QuestionKind::Retry,
        blocking: true,
        gates_call: true,
        tool_call_id: Some(call.id.clone()),
        body: stonetread_core::QuestionBody {
            message: crate::sentences::retry_question(call.tool, said),
            tool: Some(call.tool.to_owned()),
            arguments: Some(call.arguments.to_owned()),
            requested_by: requested_by.cloned(),
            toolset: call.toolset.map(str::to_owned),
            account: call.account.map(str::to_owned),
            account_owner: call.account_owner.cloned(),
            target: call.target.cloned(),
            authorization_fingerprint: call.authorization.map(str::to_owned),
            ..stonetread_core::QuestionBody::default()
        },
        expires_in: question_timeout,
    }
}

/// The card of a question that does not wait: an activity message that names the question only
/// (storage.md "질문": "카드의 메시지 행은 어느 질문인지만 갖고"); id `card-` + the question's id.
pub(crate) fn card(question: &QuestionId, author: &Author) -> Message {
    let mut content = stonetread_core::JsonObject::new();
    content.insert("question_id".into(), Value::String(question.to_string()));
    Message::activity("stonetread.question", content)
        .id(format!("card-{question}"))
        .author(author.clone())
}

/// The question as the card event and `may_answer` see it.
pub(crate) fn as_pending(
    question: &stonetread_core::NewQuestion,
    agent: &stonetread_core::AgentKey,
    scope: &ExecutionScope,
    run: &stonetread_core::RunId,
) -> stonetread_core::PendingQuestion {
    let body = &question.body;
    let mut pending = stonetread_core::PendingQuestion::new(
        question.question_id.clone(),
        question.kind,
        agent.clone(),
        run.clone(),
    );
    pending.scope.clone_from(scope);
    pending.agent_instance.clone_from(&body.agent_instance);
    pending.origin.clone_from(&body.origin);
    pending.blocking = question.blocking;
    pending.gates_call = question.gates_call;
    pending.requested_by.clone_from(&body.requested_by);
    pending.message.clone_from(&body.message);
    pending.choices.clone_from(&body.choices);
    pending.response_schema.clone_from(&body.response_schema);
    pending.tool.clone_from(&body.tool);
    pending.arguments.clone_from(&body.arguments);
    pending.tool_call_id.clone_from(&question.tool_call_id);
    pending.toolset.clone_from(&body.toolset);
    pending.account.clone_from(&body.account);
    pending.account_owner.clone_from(&body.account_owner);
    pending.target.clone_from(&body.target);
    pending.remember.clone_from(&body.remember);
    pending.subagent.clone_from(&body.subagent);
    pending
}

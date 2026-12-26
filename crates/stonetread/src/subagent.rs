//! What an application reads of the tasks a conversation handed to sub-agents
//! (subagents.md "앱이 읽는 것").

use stonetread_core::{
    AgentKey, Error, ExecutionScope, MessageQuery, QuestionKind, QuestionQuery, Result, RunRef,
    RunStatus, Store, StoredMessage, ThreadId, ToolCallId,
};

/// One task a conversation handed to a sub-agent with `delegate_task` (`Runtime::subagent_runs`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentRun {
    /// The `delegate_task` call.
    pub tool_call_id: ToolCallId,
    /// The sub-agent's key.
    pub agent: AgentKey,
    /// The parent's run that made the call.
    pub parent: RunRef,
    /// The child run, in a standalone scope of its own: `Runtime::run_handle` and
    /// `Runtime::run_messages` read it.
    pub run: RunRef,
    /// The child run's status now; `None` before the child is admitted (a moment after the
    /// call is parked, or until a takeover admits it).
    pub status: Option<RunStatus>,
}

/// Every task the thread handed to a sub-agent, oldest first.
pub(crate) async fn runs(store: &dyn Store, thread_id: &ThreadId) -> Result<Vec<SubagentRun>> {
    thread_id.validate()?;
    let scope = ExecutionScope::from(thread_id);
    let questions = store
        .questions(&QuestionQuery::new(&scope).kind(QuestionKind::Subagent))
        .await?;
    let mut runs = Vec::new();
    for question in questions {
        let (Some(task), Some(call)) = (question.body.subagent, question.tool_call_id) else {
            continue;
        };
        let run = RunRef {
            scope: ExecutionScope::standalone(&task.run_id),
            run_id: task.run_id,
        };
        let status = store.run(&run).await?.map(|record| record.status);
        runs.push(SubagentRun {
            tool_call_id: call,
            agent: task.agent,
            parent: RunRef {
                scope: scope.clone(),
                run_id: question.run_id,
            },
            run,
            status,
        });
    }
    stonetread_engine::visibility::ensure_thread(store, thread_id).await?;
    Ok(runs)
}

/// The messages stored in a standalone run's scope.
pub(crate) async fn messages(store: &dyn Store, run: &RunRef) -> Result<Vec<StoredMessage>> {
    run.scope.validate()?;
    run.run_id.validate()?;
    // No authenticated viewer accompanies this API. Keep both the source
    // and the continuation of a host invocation behind its owner view.
    if run
        .scope
        .standalone_root()
        .is_some_and(stonetread_core::ToolInvocation::is_root)
    {
        return Err(Error::run_not_found(&run.scope, &run.run_id));
    }
    if run.scope.standalone_root() != Some(&run.run_id) {
        return Err(Error::invalid_argument(
            "`run_messages` reads a standalone run's own messages; a conversation's are read with `stored_messages`",
        ));
    }
    let record = store
        .run(run)
        .await?
        .ok_or_else(|| Error::run_not_found(&run.scope, &run.run_id))?;
    let messages = store
        .messages(&MessageQuery::new(run.scope.clone()))
        .await?;
    stonetread_engine::visibility::ensure_run(store, &record).await?;
    Ok(messages)
}

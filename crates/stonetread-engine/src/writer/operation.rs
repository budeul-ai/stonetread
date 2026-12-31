//! Each request owns its typed reply channel. Its store call and its recovery
//! must both produce the channel's T, even when different writes share a queue.

use stonetread_core::{
    Author, EventBatch, EventDraft, Fence, Fenced, ModelCallFinish, ModelCallStart, NewCompaction,
    PostQuestion, PostedQuestion, Prepared, Result, RunEvent, RunFinish, RunFinished,
    RunPreparation, RunRef, RunScope, StepInput, StepStart, StepWrite, ToolCallStart,
    ToolCallStarted, ToolCallUpdate,
};

use super::{Completion, Failure, Jobs, Reply, recovery};
use crate::plans;

// The command and the barrier queue hold a single box per write.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Write {
    Flush(Reply<()>),
    Prepare(RunPreparation, Reply<Prepared>),
    BeginStep(StepStart, Reply<StepInput>),
    CommitStep(StepWrite, Reply<()>),
    #[cfg(feature = "testing")]
    StepWithReceipt(StepWrite, Reply<stonetread_core::StepWritten>),
    StartToolCalls(Vec<ToolCallStart>, Reply<Vec<ToolCallStarted>>),
    UpdateToolCalls(Vec<ToolCallUpdate>, Vec<RunEvent>, Reply<Vec<bool>>),
    PostQuestion(PostQuestion, Vec<RunEvent>, Reply<PostedQuestion>),
    ParkSubagents(Vec<stonetread_core::NewQuestion>, Vec<RunEvent>, Reply<()>),
    SaveCompaction(NewCompaction, Reply<()>),
    StartModelCall(ModelCallStart, Reply<u64>),
    FinishModelCall(ModelCallFinish, Reply<()>),
    /// The only non-terminal write permitted after a refusal.
    SettleRefusedCompaction(ModelCallFinish, Reply<()>),
    Finish(RunFinish, Reply<RunFinished>),
}

impl Write {
    /// Explicitly choose whether a new command consumes the events before its barrier.
    pub(super) fn carries_events(&self) -> bool {
        match self {
            Self::Flush(_)
            | Self::CommitStep(..)
            | Self::UpdateToolCalls(..)
            | Self::PostQuestion(..)
            | Self::ParkSubagents(..)
            | Self::Finish(..) => true,
            #[cfg(feature = "testing")]
            Self::StepWithReceipt(..) => true,
            Self::Prepare(..)
            | Self::BeginStep(..)
            | Self::StartToolCalls(..)
            | Self::SaveCompaction(..)
            | Self::StartModelCall(..)
            | Self::FinishModelCall(..)
            | Self::SettleRefusedCompaction(..) => false,
        }
    }

    /// Translation and recovery metadata are fixed once, outside the retry loop.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn execute(
        self,
        jobs: &Jobs,
        run: &RunRef,
        fence: Fence,
        author: &Author,
        mut events: Vec<EventDraft>,
    ) -> Completion {
        let store = &*jobs.store;
        let scope = RunScope {
            scope: &run.scope,
            run_id: &run.run_id,
            author,
        };
        let translate = |event: &RunEvent| jobs.translator.run_event(&scope, event);
        match self {
            Self::Flush(reply) => {
                let batch = EventBatch {
                    run: run.clone(),
                    fence,
                    events,
                };
                jobs.commit(
                    reply,
                    batch,
                    |batch| async move {
                        let mut results = store.flush_events(vec![batch]).await?;
                        Ok(results.pop().unwrap_or(Fenced::OutOfStep).map(drop))
                    },
                    async { Ok(()) },
                )
                .await
            }
            Self::Prepare(input, reply) => {
                let hidden = input.hidden_messages.iter().map(|m| m.id.clone()).collect();
                jobs.commit(
                    reply,
                    input,
                    |input| store.prepare_run(run, fence, input),
                    recovery::prepared(&jobs.reads, run, hidden),
                )
                .await
            }
            Self::BeginStep(step, reply) => {
                let number = step.model_call.step;
                jobs.commit(
                    reply,
                    step,
                    |step| store.begin_step(run, fence, step),
                    recovery::step_input(&jobs.reads, run, fence, number),
                )
                .await
            }
            Self::CommitStep(mut step, reply) => {
                // Publish a refresh signal only inside the durable write. The
                // client must re-read the authorized message to see its files.
                if run.scope.conversation_id().is_some()
                    && let Some(answer) = step.messages.last()
                    && answer.role == stonetread_core::Role::Assistant
                    && answer.visible
                    && answer.for_agent.is_none()
                    && !answer.incomplete
                    && answer.tool_calls.is_empty()
                    && answer.attachments().next().is_some()
                {
                    events.extend(translate(&RunEvent::Custom {
                        name: "stonetread.attachments".into(),
                        value: serde_json::json!({"messageId":answer.id}),
                    }));
                }
                events.append(&mut step.events);
                step.events = events;
                // Production waits only for the commit. Never reload the conversation for an ack.
                jobs.commit(
                    reply,
                    step,
                    |step| async move { Ok(store.write_step(run, fence, step).await?.map(drop)) },
                    async { Ok(()) },
                )
                .await
            }
            #[cfg(feature = "testing")]
            Self::StepWithReceipt(mut step, reply) => {
                events.append(&mut step.events);
                step.events = events;
                let ids = step.messages.iter().map(|m| m.id.clone()).collect();
                jobs.commit(
                    reply,
                    step,
                    |step| store.write_step(run, fence, step),
                    recovery::step_written(&jobs.reads, run, ids),
                )
                .await
            }
            Self::StartToolCalls(calls, reply) => {
                let ids = calls.iter().map(|call| call.tool_call_id.clone()).collect();
                jobs.commit(
                    reply,
                    calls,
                    |calls| store.start_tool_calls(run, fence, calls),
                    recovery::started(&jobs.reads, run, ids),
                )
                .await
            }
            Self::UpdateToolCalls(updates, given, reply) => {
                events.extend(given.iter().flat_map(translate));
                let wanted = updates
                    .iter()
                    .map(|u| (u.tool_call_id.clone(), u.status))
                    .collect();
                jobs.commit(
                    reply,
                    (updates, events),
                    |(updates, events)| store.update_tool_calls(run, fence, updates, events),
                    recovery::updated(&jobs.reads, run, wanted),
                )
                .await
            }
            Self::PostQuestion(mut post, given, reply) => {
                events.append(&mut post.events);
                events.extend(given.iter().flat_map(translate));
                post.events = events;
                let id = post.question.question_id.clone();
                jobs.commit(
                    reply,
                    post,
                    |post| store.post_question(run, fence, post),
                    async { Ok(PostedQuestion { id }) },
                )
                .await
            }
            Self::ParkSubagents(questions, given, reply) => {
                events.extend(given.iter().flat_map(translate));
                // Replaying an already committed park only acknowledges the original write.
                jobs.commit(
                    reply,
                    stonetread_core::SubagentPark { questions, events },
                    |park| store.park_subagents(run, fence, park),
                    async { Ok(()) },
                )
                .await
            }
            Self::SaveCompaction(input, reply) => {
                jobs.commit(
                    reply,
                    input,
                    |input| store.save_compaction(run, fence, input),
                    async { Ok(()) },
                )
                .await
            }
            Self::StartModelCall(start, reply) => {
                let read = recovery::model_call(&jobs.reads, run, fence, start.purpose, start.step);
                jobs.commit(
                    reply,
                    start,
                    |start| store.start_model_call(run, fence, start),
                    read,
                )
                .await
            }
            Self::FinishModelCall(finish, reply) | Self::SettleRefusedCompaction(finish, reply) => {
                jobs.commit(
                    reply,
                    finish,
                    |finish| store.finish_model_call(run, fence, finish),
                    async { Ok(()) },
                )
                .await
            }
            Self::Finish(mut finish, reply) => {
                events.append(&mut finish.events);
                finish.events = events;
                // The plan uses the status ultimately written by the store (F1).
                let plan = plans::terminal(
                    jobs.translator.clone(),
                    run.scope.clone(),
                    run.run_id.clone(),
                    author.clone(),
                    finish.status,
                    finish.error.clone(),
                );
                jobs.commit(
                    reply,
                    finish,
                    |finish| store.finish_run(run, fence, finish, &*plan),
                    recovery::finished(&jobs.reads, run),
                )
                .await
            }
        }
    }
}

impl Jobs {
    /// The sender stays outside the cancellable work. Only the writer may wake
    /// the caller, after it has advanced the fence or published the failure.
    async fn commit<I: Clone, T: Send + 'static, F: Future<Output = Result<Fenced<T>>>>(
        &self,
        reply: Reply<T>,
        input: I,
        write: impl Fn(I) -> F,
        recover: impl Future<Output = Result<T>>,
    ) -> Completion {
        let operation = async {
            match self.with_retries(None, input, write).await? {
                Fenced::Applied(value) => Ok(value),
                Fenced::AlreadyApplied => {
                    // The commit is certain. A failed read must never retry or refuse that write.
                    self.bounded(self.write_timeout, recover)
                        .await
                        .map_err(Failure::Recovery)
                }
                Fenced::Lost | Fenced::OutOfStep => Err(Failure::Lost),
            }
        };
        let result = tokio::select! {
            result = operation => result,
            () = self.stop.cancelled() => Err(Failure::shutdown()),
        };
        Completion::with_reply(reply, result)
    }
}

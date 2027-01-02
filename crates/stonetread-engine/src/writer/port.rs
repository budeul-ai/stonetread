//! The caller side of a run's event and write barriers.
use stonetread_core::{
    Author, ModelCallFinish, ModelCallStart, NewCompaction, OutputSpeed, PostQuestion,
    PostedQuestion, Prepared, RunEvent, RunFinish, RunFinished, RunPreparation, StepInput,
    StepStart, StepWrite, ToolCallStart, ToolCallStarted, ToolCallUpdate,
};
#[cfg(feature = "testing")]
use stonetread_core::{RunRef, StepWritten};
use tokio::sync::{mpsc, oneshot};

use super::{Command, Key, Reply, Write};
use crate::body::RunLost;
use crate::limits;

/// One run's handle on the engine's `RunWriter`, for one attempt. Cheap to clone: tools of the
/// run share it.
///
/// A write handed to it is made whether or not the caller still waits for it: dropping the
/// future does not cancel it (rule 8), so a body never puts a port call under a
/// `select!` branch that can drop it, except when the run is lost. A port of an attempt this
/// engine no longer holds gets `RunLost` (rule 5). After a lost reply a write answers from what
/// the store reads back, which over-approximates for `start_tool_calls` and `update_tool_calls`.
#[derive(Clone)]
pub struct RunPort {
    key: Key,
    commands: mpsc::UnboundedSender<Command>,
    /// Deliver a delegated run’s finish to its parent.
    subagent: bool,
}

impl std::fmt::Debug for RunPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunPort")
            .field("run", &self.key.0)
            .field("attempt", &self.key.1)
            .finish_non_exhaustive()
    }
}

impl RunPort {
    pub(crate) fn new(key: Key, commands: mpsc::UnboundedSender<Command>) -> Self {
        Self {
            key,
            commands,
            subagent: false,
        }
    }

    pub(crate) fn for_subagent(mut self, subagent: bool) -> Self {
        self.subagent = subagent;
        self
    }

    pub(crate) fn is_subagent(&self) -> bool {
        self.subagent
    }

    #[cfg(feature = "testing")]
    /// The run.
    #[must_use]
    pub fn run_ref(&self) -> &RunRef {
        &self.key.0
    }

    #[cfg(feature = "testing")]
    /// The attempt this port writes for.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.key.1
    }

    /// The speed text and reasoning go out at (runtime.md "속도"), for what is emitted after
    /// this call. The body sets it once it knows the agent and the model; unlimited until then.
    pub fn set_output_speed(&self, speed: OutputSpeed) {
        let _ = self.commands.send(Command::Speed(self.key.clone(), speed));
    }

    /// The run's agent as its messages are signed (key and display name), for the
    /// translator's `RunScope`. Until it is set: the snapshot's, or the agent key named with
    /// the key.
    pub fn set_author(&self, author: Author) {
        let _ = self
            .commands
            .send(Command::Author(self.key.clone(), author));
    }

    /// An event of the run. It goes through the throttle and is written by the next write cycle
    /// or the next structural write, whichever comes first. Never waits; on a full backlog it is
    /// dropped and counted (rule 6).
    pub fn emit(&self, event: RunEvent) {
        // A closed channel means the engine is gone; the event has nowhere to go.
        let _ = self.commands.send(Command::Emit(self.key.clone(), event));
    }

    /// Stops pacing: what is waiting goes out at once (runtime.md "중지").
    pub fn hurry(&self) {
        let _ = self.commands.send(Command::Hurry(self.key.clone()));
    }

    /// Resolves when everything emitted so far is in the store.
    pub async fn drained(&self) -> std::result::Result<(), RunLost> {
        self.write(Write::Flush).await
    }

    /// Resolves when the run's unwritten events are below the limit (storage.md "쓰기 주기":
    /// "DB가 느리면 run이 기다린다"). A body that emits a lot awaits this between pieces.
    pub async fn room(&self) -> std::result::Result<(), RunLost> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Room(self.key.clone(), reply))
            .map_err(|_| RunLost)?;
        answer.await.map_err(|_| RunLost)?
    }

    /// Right after the start: the agent snapshot, hidden messages and the first boundary
    /// (core P1).
    pub async fn prepare(
        &self,
        preparation: RunPreparation,
    ) -> std::result::Result<Prepared, RunLost> {
        self.write(|reply| Write::Prepare(preparation, reply)).await
    }

    /// A step begins: its model call row, and new input read (core B1, B2).
    pub async fn begin_step(&self, step: StepStart) -> std::result::Result<StepInput, RunLost> {
        self.write(|reply| Write::BeginStep(step, reply)).await
    }

    /// A step's messages, calls and events, including the stored sequence numbers (core S1).
    #[cfg(feature = "testing")]
    pub async fn write_step(&self, step: StepWrite) -> std::result::Result<StepWritten, RunLost> {
        self.write(|reply| Write::StepWithReceipt(step, reply))
            .await
    }

    /// The agent loop needs only an acknowledgement, even after a lost reply.
    pub(crate) async fn commit_step(&self, step: StepWrite) -> std::result::Result<(), RunLost> {
        self.write(|reply| Write::CommitStep(step, reply)).await
    }

    /// Marks calls running before their tools start (core S2 to S6).
    pub async fn start_tool_calls(
        &self,
        calls: Vec<ToolCallStart>,
    ) -> std::result::Result<Vec<ToolCallStarted>, RunLost> {
        self.write(|reply| Write::StartToolCalls(calls, reply))
            .await
    }

    /// A tool's result, its status and its events, in one write (core S5).
    pub async fn update_tool_calls(
        &self,
        updates: Vec<ToolCallUpdate>,
        events: Vec<RunEvent>,
    ) -> std::result::Result<Vec<bool>, RunLost> {
        let updates = updates.into_iter().map(cut_update).collect();
        self.write(|reply| Write::UpdateToolCalls(updates, events, reply))
            .await
    }

    /// Park a step's delegated calls with their questions and events in a single write.
    pub async fn park_subagents(
        &self,
        questions: Vec<stonetread_core::NewQuestion>,
        events: Vec<RunEvent>,
    ) -> std::result::Result<(), RunLost> {
        self.write(|reply| Write::ParkSubagents(questions, events, reply))
            .await
    }

    /// A question that does not wait, with its card and its events (core Q1). `post.events` is
    /// filled by the writer.
    pub async fn post_question(
        &self,
        post: PostQuestion,
        events: Vec<RunEvent>,
    ) -> std::result::Result<PostedQuestion, RunLost> {
        self.write(|reply| Write::PostQuestion(post, events, reply))
            .await
    }

    /// A compaction summary, finishing its model call row in the same write (core M1).
    pub async fn save_compaction(
        &self,
        compaction: NewCompaction,
    ) -> std::result::Result<(), RunLost> {
        self.write(|reply| Write::SaveCompaction(compaction, reply))
            .await
    }

    /// A model call's row, written when its request starts (core M2); returns the row's id. A
    /// step's row is written by `begin_step` instead; this is for compaction.
    pub async fn start_model_call(
        &self,
        start: ModelCallStart,
    ) -> std::result::Result<u64, RunLost> {
        self.write(|reply| Write::StartModelCall(start, reply))
            .await
    }

    /// Finishes a row started before (core M3): its usage, or the estimate when the response
    /// did not finish.
    pub async fn finish_model_call(
        &self,
        finish: ModelCallFinish,
    ) -> std::result::Result<(), RunLost> {
        self.write(|reply| Write::FinishModelCall(finish, reply))
            .await
    }

    /// Only the compaction counters can precede the failed finish. The main step
    /// is closed by the finish itself. Never retry the rejected detail.
    pub(crate) async fn settle_refused_compaction(
        &self,
        mut call: ModelCallFinish,
    ) -> std::result::Result<(), RunLost> {
        call.detail = None;
        self.write(|reply| Write::SettleRefusedCompaction(call, reply))
            .await
    }

    /// `finish_run` with the terminal event; the lifecycle's, not a body's.
    pub(crate) async fn finish(
        &self,
        mut finish: RunFinish,
    ) -> std::result::Result<RunFinished, RunLost> {
        // Error texts are cut, never refused.
        finish.error = finish.error.map(limits::error);
        finish.tool_call_updates = finish
            .tool_call_updates
            .into_iter()
            .map(cut_update)
            .collect();
        self.write(|reply| Write::Finish(finish, reply)).await
    }

    /// The variant constructor determines T. Losing a slot drops all of its queued senders.
    async fn write<T>(
        &self,
        request: impl FnOnce(Reply<T>) -> Write,
    ) -> std::result::Result<T, RunLost> {
        let (reply, answer) = oneshot::channel();
        let span = tracing::debug_span!(target: "stonetread_db", "stonetread.db.writer");
        self.commands
            .send(Command::Write(
                self.key.clone(),
                Box::new((request(reply), span)),
            ))
            .map_err(|_| RunLost)?;
        answer.await.map_err(|_| RunLost)?
    }
}

/// A call's update with its error text cut.
fn cut_update(mut update: ToolCallUpdate) -> ToolCallUpdate {
    update.error = update.error.map(|text| limits::error_text(&text));
    update
}

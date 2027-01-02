//! StoneTread's run lifecycle: the engine at the centre (overview.md "전체 구조").
//!
//! It decides who runs when and where: it queues runs and starts them one at a time per thread
//! ([`Engine::run`]), holds a lease on each run it owns and gives up a run that is not its own
//! any more, writes everything a run produces through one writer per process with the store's
//! write check, lets text out at the run's speed, finishes runs with their terminal event,
//! tells the observers, takes over runs whose owner died, and sweeps for what is owed
//! (runtime.md "run lifecycle"). What a run does once it is owned here is the agent loop (the
//! `testing` feature lets the lifecycle's tests put a scripted body in its place).
//!
//! The engine owns the writer. Callers retain their own authorized handles to the store.

mod assemble;
mod body;
mod budget;
mod carrying;
mod clock;
mod compactor;
mod context;
mod dispatch;
pub use dispatch::DispatchHandle;
mod engine;
mod files;
mod gates;
mod gen_ai;
mod handle;
mod relations;
pub use handle::{RunToolOutcome, ToolDispatch, ToolResultRef, VerifiedToolResult};
pub use relations::RunRelations;
mod input;
mod invocation;
pub use invocation::ToolInvocationSnapshot;
mod lease;
mod limits;
mod merge;
mod observers;
mod plans;
mod questions;
mod queue;
mod recheck;
mod run_loop;
pub mod sentences;
mod settings;
mod skills;
mod status;
mod subagents;
mod summarizer;
mod takeover;
mod team;
pub use team::{
    BackgroundAction, BackgroundDecision, BackgroundRequest, BackgroundTaskPolicyFn, FinishedTask,
    QuestionPage, QuestionTaskContext, QuestionsFor, RetryAccess, TaskEvent, TaskHandle,
    TaskInputKey, TaskInputObservation, TaskInputReceipt, TaskInputStatus, TaskLeadPolicyFn,
    TaskMember, TaskNotice, TaskObserverFn, TaskOrigin, TaskRequest, TaskSnapshot, TaskStatus,
    TaskToolOutcome, ToolOutcomeReason, WaitingTask,
};
#[cfg(feature = "testing")]
mod testing;
mod throttle;
mod tokenizer;
mod tool_host;
mod tools;
mod trace;
#[doc(hidden)]
pub mod visibility;
mod wait;
mod writer;

// The body seam: what the lifecycle tests drive a scripted body through. The agent loop is the
// only body an application gets.
#[cfg(feature = "testing")]
pub use body::{
    OutputSoFar, OwnedRun, Ownership, RunBody, RunEnd, RunLost, RunSignals, StoreReads,
};
pub use engine::{Engine, EngineBuilder};
pub use handle::{RunHandle, RunProgress};
pub use input::{AcceptedMessage, ExternalMessage, Incoming, Received};
pub use run_loop::current_run_data;
pub use settings::{EngineSettings, ExecutionLimits, WorkerSettings};
pub use status::WorkerStatus;
#[cfg(feature = "testing")]
pub use testing::TestControl;
pub use tokenizer::TokenCounter;
#[cfg(feature = "testing")]
pub use writer::RunPort;

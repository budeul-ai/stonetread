//! StoneTread's runtime layer.
//!
//! A [`Runtime`] starts runs. A run is one agent answering one request in one thread: it
//! reads the thread as the agent sees it, asks the model, runs the tools the model calls,
//! and repeats until the model answers. What it produces goes out through the output
//! layer, and what it leaves behind goes into the storage layer.
//!
//! Three things shape it:
//!
//! - **A run is not tied to a connection.** [`Runtime::run`] returns as soon as the run
//!   exists; the run goes on in its own task and ends when its work ends or
//!   [`Runtime::cancel`] is called.
//! - **One agent, many threads.** An agent runs in any number of threads at once, and
//!   once at a time in each. Runs in flight do not see one another. When a run finishes,
//!   it leaves a digest in its scope's journal in the same transaction, and the agent's
//!   next run in any other thread of the scope starts with it.
//! - **A run that needs a person ends.** A tool whose gate asks for approval or input
//!   ends the run on an interrupt. Nothing waits in memory; the answer starts a new run
//!   that continues from what the store holds.

mod context;
mod digest;
mod run;
mod runtime;
pub mod tools;

pub use context::Names;
pub use run::RunResult;
pub use runtime::{Input, RunHandle, RunRequest, Runtime, RuntimeConfig};

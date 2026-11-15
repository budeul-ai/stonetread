//! The runtime: where runs are started, resumed and stopped.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use chrono::Utc;
use stonetread_core::agent::Agent;
use stonetread_core::error::Error;
use stonetread_core::event::{Answer, RunEvent};
use stonetread_core::id::{AgentKey, Author, InterruptId, MessageId, RunId, ThreadId};
use stonetread_core::message::Message;
use stonetread_core::model::{ModelRegistry, ToolSpec, Usage};
use stonetread_core::store::{NewRun, NewThread, RunFinish, RunStatus, Store, ThreadRecord};
use stonetread_agui::{Hub, RunEmitter, RunOutput};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::context::Names;
use crate::run::{Progress, RunResult, RunTask};

/// Settings for a [`Runtime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeConfig {
    /// How often the runtime tells the store its runs are alive.
    pub heartbeat_every: Duration,
    /// A run whose runtime has been silent this long is taken to have died with it, and is
    /// closed as failed by the next runtime that starts. Keep it several heartbeats long.
    pub abandoned_after: Duration,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self { heartbeat_every: Duration::from_secs(10), abandoned_after: Duration::from_secs(60) }
    }
}

/// What a run answers.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// New messages: what a person wrote, or the results of tools the client ran. They
    /// are added to the thread and announced to everyone watching, then the agent answers.
    Messages(Vec<Message>),
    /// Nothing new: the agent answers the thread as it stands.
    Continue,
    /// Answers to the questions the agent's last run in the thread ended on. All of its
    /// open questions have to be answered together.
    Answers { answers: Vec<Answer>, by: Option<Author> },
}

impl Input {
    /// One message from a person.
    pub fn text(text: impl Into<String>, author: impl Into<Author>) -> Self {
        Self::Messages(vec![Message::user(MessageId::generate(), text).by(author)])
    }
}

/// A run to start.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub thread: ThreadId,
    pub agent: Agent,
    pub input: Input,
    /// The run's id. A client that names its runs passes the name; otherwise one is made.
    pub run_id: Option<RunId>,
    /// Who asked for the work. Kept with the run and given to tools.
    pub initiator: Option<Author>,
    /// Tools the client runs itself. When the agent calls one, the run ends and the
    /// client answers with the result.
    pub client_tools: Vec<ToolSpec>,
    /// What each participant is called, for the model. One that is not named here is
    /// called by its author id.
    pub names: Names,
}

impl RunRequest {
    pub fn new(thread: impl Into<ThreadId>, agent: Agent, input: Input) -> Self {
        Self {
            thread: thread.into(),
            agent,
            input,
            run_id: None,
            initiator: None,
            client_tools: Vec::new(),
            names: Names::new(),
        }
    }

    #[must_use]
    pub fn run_id(mut self, run_id: impl Into<RunId>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    #[must_use]
    pub fn initiator(mut self, initiator: impl Into<Author>) -> Self {
        self.initiator = Some(initiator.into());
        self
    }

    #[must_use]
    pub fn client_tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.client_tools = tools;
        self
    }

    #[must_use]
    pub fn name(mut self, author: impl Into<Author>, name: impl Into<String>) -> Self {
        self.names.insert(author.into(), name.into());
        self
    }
}

/// A run that has been started. The run goes on whether or not this is kept.
#[derive(Debug)]
pub struct RunHandle {
    id: RunId,
    done: oneshot::Receiver<RunResult>,
}

impl RunHandle {
    #[must_use]
    pub fn id(&self) -> &RunId {
        &self.id
    }

    /// Waits for the run to end.
    pub async fn wait(self) -> Result<RunResult, Error> {
        self.done.await.map_err(|_| Error::Invalid("the runtime stopped before the run ended".into()))
    }
}

struct Active {
    cancel: CancellationToken,
    thread: ThreadId,
    agent: AgentKey,
}

struct Inner {
    store: Arc<dyn Store>,
    hub: Hub,
    models: ModelRegistry,
    /// This process, as the store knows it.
    worker: String,
    active: Mutex<HashMap<RunId, Active>>,
}

impl Inner {
    fn active(&self) -> MutexGuard<'_, HashMap<RunId, Active>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The runtime layer's entry point. Cheap to clone; clones share everything.
///
/// A runtime owns the runs it starts: each is a task of its own, recorded in the store
/// under this runtime's name and kept alive there by a heartbeat. Several runtimes can
/// share one store; a run belongs to the one that started it.
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

impl Runtime {
    /// Starts a runtime. Runs that an earlier runtime left in flight when it died are
    /// closed as failed first, so their threads are not left waiting on them.
    pub async fn start(
        store: Arc<dyn Store>,
        hub: Hub,
        models: ModelRegistry,
        config: RuntimeConfig,
    ) -> Result<Self, Error> {
        let silent_since = Utc::now()
            - chrono::Duration::from_std(config.abandoned_after)
                .map_err(|_| Error::Invalid("`abandoned_after` is too long".into()))?;
        for run in store.close_abandoned_runs(silent_since).await? {
            tracing::warn!(run = %run.id, thread = %run.thread, "closed a run whose runtime had stopped");
            // Tell whoever replays the thread that the run ended, so it does not look alive.
            let output = RunOutput { parent: None, ..RunOutput::default() };
            if let Ok(emitter) = hub.resume_run(&run.thread, &run.id, output).await {
                emitter.emit(RunEvent::RunFailed {
                    code: "worker_lost".into(),
                    message: "the process running this stopped".into(),
                    usage: Usage::default(),
                });
            }
        }
        let inner = Arc::new(Inner {
            store,
            hub,
            models,
            worker: format!("runtime-{}", uuid::Uuid::now_v7()),
            active: Mutex::new(HashMap::new()),
        });
        tokio::spawn(heartbeat(Arc::downgrade(&inner), config.heartbeat_every));
        Ok(Self { inner })
    }

    #[must_use]
    pub fn hub(&self) -> &Hub {
        &self.inner.hub
    }

    #[must_use]
    pub fn store(&self) -> &Arc<dyn Store> {
        &self.inner.store
    }

    #[must_use]
    pub fn models(&self) -> &ModelRegistry {
        &self.inner.models
    }

    /// Makes sure a thread exists, in the scope given. A thread keeps the scope it was
    /// created in.
    pub async fn ensure_thread(&self, thread: NewThread) -> Result<ThreadRecord, Error> {
        thread.id.validate()?;
        thread.scope.validate()?;
        self.inner.store.ensure_thread(thread).await
    }

    /// Starts a run and returns as soon as it exists. The work goes on in a task of its
    /// own: watch it through the hub, or wait for it with the handle.
    ///
    /// Fails without starting anything when the agent is already running in the thread
    /// ([`Error::AgentBusy`]) or is waiting for an answer there ([`Error::AwaitingAnswer`]).
    /// New messages are added to the thread before that is checked, so they are kept
    /// either way and read by the agent's next run.
    pub async fn run(&self, request: RunRequest) -> Result<RunHandle, Error> {
        let RunRequest { thread, agent, input, run_id, initiator, client_tools, names } = request;
        let inner = &self.inner;
        let run_id = run_id.unwrap_or_else(RunId::generate);
        run_id.validate()?;
        if inner.store.thread(&thread).await?.is_none() {
            return Err(Error::ThreadNotFound(thread));
        }
        let model = inner.models.resolve(&agent.model)?;

        let open: Vec<InterruptId> = inner
            .store
            .pending_interrupts(&thread)
            .await?
            .into_iter()
            .filter(|record| record.agent == agent.key)
            .map(|record| record.interrupt.id)
            .collect();
        let (answered, parent) = match input {
            Input::Answers { answers, by } => {
                let unanswered: Vec<InterruptId> = open
                    .into_iter()
                    .filter(|id| !answers.iter().any(|answer| &answer.interrupt == id))
                    .collect();
                if answers.is_empty() || !unanswered.is_empty() {
                    return Err(Error::AwaitingAnswer { thread, interrupts: unanswered });
                }
                let answered = inner.store.answer_interrupts(&thread, &answers, by.as_ref()).await?;
                let parent = answered.first().map(|record| record.run.clone());
                (answered, parent)
            }
            _ if !open.is_empty() => return Err(Error::AwaitingAnswer { thread, interrupts: open }),
            Input::Messages(messages) => {
                for message in messages {
                    message.id.validate()?;
                    inner.hub.append_message(&thread, message).await?;
                }
                (Vec::new(), None)
            }
            Input::Continue => (Vec::new(), None),
        };

        let record = inner
            .store
            .create_run(NewRun {
                id: run_id.clone(),
                thread: thread.clone(),
                agent: agent.key.clone(),
                parent: parent.clone(),
                initiator,
                model: model.model.clone(),
                agent_snapshot: agent.snapshot(),
                worker: inner.worker.clone(),
            })
            .await?;
        let output = RunOutput {
            author: Some(agent.author.clone()),
            model: Some(model.model.clone()),
            parent,
            streaming: agent.streaming.or(model.info.streaming),
        };
        let emitter = match inner.hub.open_run(&thread, &run_id, output).await {
            Ok(emitter) => emitter,
            Err(error) => {
                abandon(&inner.store, &run_id, &error).await;
                return Err(error);
            }
        };

        let cancel = CancellationToken::new();
        inner.active().insert(
            run_id.clone(),
            Active { cancel: cancel.clone(), thread: thread.clone(), agent: agent.key.clone() },
        );
        let task = RunTask {
            store: Arc::clone(&inner.store),
            emitter: emitter.clone(),
            agent,
            model,
            record,
            client_tools,
            names,
            answered,
            cancel,
            progress: Progress::default(),
        };
        let (done_tx, done) = oneshot::channel();
        let work = tokio::spawn(task.execute());
        let inner = Arc::clone(inner);
        let id = run_id.clone();
        tokio::spawn(async move {
            let result = match work.await {
                Ok(result) => result,
                // The run's own task panicked. Close the run so nothing waits on it.
                Err(panic) => crashed(&inner.store, &emitter, &id, &panic.to_string()).await,
            };
            inner.active().remove(&id);
            let _ = done_tx.send(result);
        });
        Ok(RunHandle { id: run_id, done })
    }

    /// Asks a run to stop. Returns false when this runtime is not running it. The run
    /// ends as cancelled, keeping what it had written.
    #[must_use]
    pub fn cancel(&self, run: &RunId) -> bool {
        match self.inner.active().get(run) {
            Some(active) => {
                active.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// The runs this runtime is running in a thread.
    #[must_use]
    pub fn running_in(&self, thread: &ThreadId) -> Vec<(RunId, AgentKey)> {
        self.inner
            .active()
            .iter()
            .filter(|(_, active)| &active.thread == thread)
            .map(|(run, active)| (run.clone(), active.agent.clone()))
            .collect()
    }
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("worker", &self.inner.worker)
            .field("running", &self.inner.active().len())
            .finish_non_exhaustive()
    }
}

fn failed(code: &str, message: &str) -> RunFinish {
    RunFinish {
        status: RunStatus::Failed,
        error: Some((code.to_owned(), message.to_owned())),
        usage: Usage::default(),
        steps: 0,
        state: None,
        digest: None,
        interrupts: Vec::new(),
    }
}

/// Closes a run that was recorded and could not be started.
async fn abandon(store: &Arc<dyn Store>, run: &RunId, error: &Error) {
    if let Err(store_error) = store.finish_run(run, failed(error.code(), &error.to_string())).await {
        tracing::error!(%run, error = %store_error, "a run that could not start could not be closed either");
    }
}

/// Closes a run whose task panicked, in the store and for the clients.
async fn crashed(store: &Arc<dyn Store>, emitter: &RunEmitter, run: &RunId, detail: &str) -> RunResult {
    tracing::error!(%run, detail, "a run's task panicked");
    let (code, message) = ("internal_error", "the run stopped because of an internal error");
    if let Err(error) = store.finish_run(run, failed(code, message)).await {
        tracing::error!(%run, %error, "a crashed run could not be closed");
    }
    emitter.emit(RunEvent::RunFailed { code: code.into(), message: message.into(), usage: Usage::default() });
    RunResult {
        id: run.clone(),
        status: RunStatus::Failed,
        outcome: None,
        error: Some((code.into(), message.into())),
        usage: Usage::default(),
        steps: 0,
        answer: String::new(),
    }
}

/// Tells the store, every `every`, that this runtime's runs are alive.
async fn heartbeat(inner: Weak<Inner>, every: Duration) {
    loop {
        tokio::time::sleep(every).await;
        let Some(inner) = inner.upgrade() else { return };
        let runs: Vec<RunId> = inner.active().keys().cloned().collect();
        if runs.is_empty() {
            continue;
        }
        if let Err(error) = inner.store.heartbeat(&inner.worker, &runs).await {
            tracing::warn!(%error, "the heartbeat could not be written");
        }
    }
}

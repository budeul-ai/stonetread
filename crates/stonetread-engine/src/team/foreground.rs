//! A foreground run can launch an authorized independent team. Only
//! addresses and status cross into the public transcript. In particular, an
//! instruction from the team's private inbox never becomes a tool result.
use super::{
    Engine, TaskInput, TaskOrigin, TaskRequest, Team,
    commands::spec,
    decode, load, root_of,
    state::{invalid, text},
};
use crate::run_loop::Live;
use crate::tools::Exec;
use futures::future::BoxFuture;
use serde_json::json;
use sha2::{Digest, Sha256};
use stonetread_core::{
    AgentKey, Author, Collaboration, Error, ResolveError, Result, ThreadId, ToolSpec,
};

pub(crate) fn foreground_specs(scope: &stonetread_core::ExecutionScope) -> Vec<ToolSpec> {
    let text = json!({"type":"string","minLength":1,"maxLength":16384});
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    let start = spec(
        "start_task",
        "Launch the configured background team. Pass a self-contained instruction. Returns immediately. The requester sees progress and results separately. Do not poll, repeat the launch or claim completion.",
        json!({"instruction":text}),
        &["instruction"],
    );
    if scope.conversation_id().is_none() {
        return vec![start];
    }
    vec![
        start,
        spec(
            "list_tasks",
            "List up to 64 background tasks belonging to this requester and lead, active first. Use their task_id to update or stop one. Private results remain in the task view.",
            json!({}),
            &[],
        ),
        spec(
            "steer_task",
            "Send an update to an active background task in this conversation. It will read the instruction at its next opportunity.",
            json!({"task_id":id,"message":text}),
            &["task_id", "message"],
        ),
        spec(
            "cancel_task",
            "Cancel one of the requester's background tasks and its descendants. Only do this when requested.",
            json!({"task_id":id}),
            &["task_id"],
        ),
    ]
}

/// Model input is a proposal. Only the host selects the destination,
/// authenticated requester, execution key, permissions and limits.
#[derive(Clone, Debug)]
pub enum BackgroundAction {
    /// Untrusted model-proposed text. Replace or constrain it before submission.
    Start { instruction: String },
    /// Select the one conversation whose roots may be examined.
    List,
    /// Check access to a root before disclosing any task in its tree.
    Inspect { task_id: String, agent: AgentKey },
    /// Authorize the exact new instruction for this task and effective root lead.
    Steer {
        task_id: String,
        agent: AgentKey,
        message: String,
    },
    /// Authorize cancellation of this task and its descendants.
    Cancel { task_id: String, agent: AgentKey },
}

/// Facts for the current foreground call. For an operation on an existing
/// task, `action.agent` is the persisted effective lead, not a model argument.
#[derive(Clone, Debug)]
pub struct BackgroundRequest {
    pub origin: TaskOrigin,
    pub requested_by: Author,
    /// Stable across attempts of this call. A host can instead use a stable
    /// per-input key to restrict the number of roots per authenticated request.
    pub request_id: String,
    pub action: BackgroundAction,
}

/// An explicit grant for a single model command. Return None to refuse.
pub enum BackgroundDecision {
    /// Construct with [`Self::start`].
    Start(Box<TaskRequest>),
    /// Allow a listing or the exact inspected/control operation in this room.
    Access(ThreadId),
}

impl BackgroundDecision {
    /// A private instruction for the original requester. The host may set
    /// context, skills, reply reference, time and delegation limits. Automatic
    /// publication, appending a new public question and grant reuse are refused.
    #[must_use]
    pub fn start(request: TaskRequest) -> Self {
        Self::Start(Box::new(request))
    }
}

/// Authorize one background command. The host must support repeated checks.
pub type BackgroundTaskPolicyFn = dyn Fn(BackgroundRequest) -> BoxFuture<'static, Result<Option<BackgroundDecision>, ResolveError>>
    + Send
    + Sync;

fn denied() -> Error {
    invalid("background task is not permitted")
}

impl BackgroundRequest {
    async fn decision(&self, engine: &Engine) -> Result<Option<BackgroundDecision>> {
        let inner = &engine.inner;
        inner.open()?;
        if let Some(policy) = &inner.collaborators.background {
            return super::leads::lookup(inner.settings.limits.hook_timeout, async {
                policy(self.clone()).await
            })
            .await
            .map_err(|_| denied());
        }
        let thread = self.origin.run.scope.validate_conversation()?;
        Ok(Some(match &self.action {
            BackgroundAction::Start { instruction } => BackgroundDecision::start(TaskRequest::new(
                thread,
                self.origin.lead.clone(),
                &self.requested_by,
                &self.request_id,
                instruction,
            )),
            _ => BackgroundDecision::Access(thread.clone()),
        }))
    }

    async fn start(&self, engine: &Engine) -> Result<TaskRequest> {
        let Some(BackgroundDecision::Start(task)) = self.decision(engine).await? else {
            return Err(denied());
        };
        if task.by != self.requested_by
            || !matches!(task.input, TaskInput::Instruction(..))
            || task.options.publish_result
            || task.options.reuse_thread_grants
            || task.options.reuse_resource_grants
        {
            return Err(denied());
        }
        Ok(*task)
    }

    pub(super) async fn recheck(
        &self,
        engine: &Engine,
        approved: &TaskRequest,
        limits: &Collaboration,
    ) -> Result<()> {
        if &self.start(engine).await? != approved {
            return Err(denied());
        }
        // Resolving the host binding and capturing context can outlive the
        // lead's authorization. Never persist the superseded collaboration.
        let current = engine
            .inner
            .collaborators
            .resolve(
                &approved.thread,
                &approved.agent,
                &approved.by,
                false,
                engine.inner.settings.limits.hook_timeout,
            )
            .await?;
        if current.as_ref() != Some(limits) {
            return Err(denied());
        }
        engine.inner.open()
    }

    async fn access(&self, engine: &Engine) -> Result<Option<ThreadId>> {
        match self.decision(engine).await? {
            Some(BackgroundDecision::Access(thread)) => {
                thread.validate()?;
                Ok(Some(thread))
            }
            _ => Ok(None),
        }
    }

    // Dynamic lead keys identify individual assignments. Match their stable
    // launcher and logical lead before the host sees even a task identifier.
    fn matches(&self, engine: &Engine, team: &Team, root: &str) -> bool {
        let launcher_instance = team.origin.as_ref().map_or_else(
            || team.options.agent_instance.as_ref(),
            |origin| origin.agent_instance.as_ref(),
        );
        if team.by.id() != self.requested_by.id()
            || launcher_instance != self.origin.agent_instance.as_ref()
        {
            return false;
        }
        if engine.inner.collaborators.background.is_none() {
            return team
                .job(root)
                .is_ok_and(|job| job.view.agent == self.origin.lead.as_str());
        }
        team.origin.as_ref().is_some_and(|original| {
            original.run.scope == self.origin.run.scope
                && original.launcher == self.origin.launcher
                && original.lead == self.origin.lead
        })
    }

    async fn allowed(&self, engine: &Engine, thread: &ThreadId, agent: &AgentKey) -> Result<bool> {
        let inner = &engine.inner;
        if inner
            .collaborators
            .resolve(
                thread,
                agent,
                &self.requested_by,
                false,
                inner.settings.limits.hook_timeout,
            )
            .await?
            .is_none()
        {
            return Ok(false);
        }
        Ok(self.access(engine).await?.as_ref() == Some(thread))
    }

    async fn control(
        &mut self,
        engine: &Engine,
        exec: &Exec,
        attempt: u32,
    ) -> Result<serde_json::Value> {
        let id = text(exec.args["task_id"].as_str().unwrap_or_default())?;
        if id.len() > 128 {
            return Err(denied());
        }
        let root = root_of(id);
        let row = load(&engine.inner, root).await.map_err(|_| denied())?;
        let team = decode(&row)?;
        if row.root != root || !team.jobs.contains_key(id) || !self.matches(engine, &team, root) {
            return Err(denied());
        }
        let agent = AgentKey::from(team.job(root)?.view.agent.as_str());
        self.action = if exec.name == "steer_task" {
            BackgroundAction::Steer {
                task_id: id.to_owned(),
                agent: agent.clone(),
                message: text(exec.args["message"].as_str().unwrap_or_default())?.to_owned(),
            }
        } else {
            BackgroundAction::Cancel {
                task_id: id.to_owned(),
                agent: agent.clone(),
            }
        };
        if !self.allowed(engine, &row.thread, &agent).await? {
            return Err(denied());
        }
        // The owner, effective lead and task were checked against this
        // revision. Mutations still go through the fenced team writer.
        crate::visibility::ensure_thread(&*engine.inner.store, &row.thread).await?;
        let handle = super::TaskHandle {
            inner: engine.inner.clone(),
            thread: row.thread,
            id: id.to_owned(),
        };
        let origin = Some((&self.origin.run, attempt));
        if let BackgroundAction::Steer { message, .. } = &self.action {
            handle
                .steer_from(&self.requested_by, &self.request_id, message, origin)
                .await?;
        } else {
            handle.cancel_from(origin).await?;
        }
        Ok(json!({"task_id":id,"accepted":true}))
    }

    async fn list(&mut self, engine: &Engine) -> Result<serde_json::Value> {
        let thread = self.access(engine).await?.ok_or_else(denied)?;
        let mut pending = Vec::new();
        let mut roots = std::collections::HashMap::new();
        engine
            .scan_teams(&thread, |record| {
                let team = decode(record)?;
                if self.matches(engine, &team, &record.root) {
                    let lead = AgentKey::from(team.job(&record.root)?.view.agent.as_str());
                    roots.insert(record.root.clone(), (lead, None));
                    // Drop private messages, instructions and results before calling
                    // the access policy. Keep only the metadata needed by this page.
                    for job in team.jobs.into_values() {
                        let v = job.view;
                        pending.push((v.id, v.root_id, v.agent, v.status));
                    }
                }
                Ok(())
            })
            .await?;
        pending.sort_by_key(|v| v.3.is_terminal());
        let mut rows = Vec::new();
        let mut more = false;
        for (id, root, agent, status) in pending {
            let (key, access) = roots.get_mut(&root).ok_or_else(denied)?;
            if access.is_none() {
                self.action = BackgroundAction::Inspect {
                    task_id: root.clone(),
                    agent: key.clone(),
                };
                *access = Some(self.allowed(engine, &thread, key).await?);
            }
            if *access != Some(true) {
                continue;
            }
            if rows.len() == 64 {
                more = true;
                break;
            }
            let name = if engine.inner.collaborators.background.is_none() {
                agent.as_str()
            } else if id == root {
                self.origin.lead.as_str()
            } else {
                "subagent"
            };
            rows.push(json!({"task_id":id,"root_id":root,"agent":name,"status":status}));
        }
        self.action = BackgroundAction::List;
        if self.access(engine).await?.as_ref() != Some(&thread) {
            return Err(denied());
        }
        crate::visibility::ensure_thread(&*engine.inner.store, &thread).await?;
        Ok(json!({"tasks":rows,"more":more}))
    }
}

pub(super) async fn execute(live: &Live, exec: &Exec) -> Result<String> {
    // Tool schemas guide the model. Never forward extra fields to a host
    // callback, even when a provider accepts non-strict tool arguments.
    let fields = match exec.name.as_str() {
        "list_tasks" => 0,
        "start_task" | "cancel_task" => 1,
        "steer_task" => 2,
        _ => return Err(denied()),
    };
    if exec
        .args
        .as_object()
        .is_none_or(|args| args.len() != fields)
    {
        return Err(denied());
    }
    let record = &live.owned.record;
    if record.scope.conversation_id().is_none() && exec.name != "start_task" {
        return Err(denied());
    }
    let owner = record.requested_by.as_ref().ok_or_else(denied)?;
    let lead = live.snapshot.background_agent.as_ref().ok_or_else(denied)?;
    let engine = Engine {
        inner: live.owned.engine.upgrade().ok_or_else(Error::shut_down)?,
    };
    if !engine.inner.collaborators.permits_background(
        &record.agent,
        lead,
        live.snapshot.definition_revision.is_some(),
        &record.scope,
    ) {
        return Err(denied());
    }
    // Different model conversations can select the same host room. Fixed
    // launches stay in the originating thread, preserving their existing key.
    let mut id = Sha256::new();
    if engine.inner.collaborators.background.is_some() {
        id.update(record.scope.storage_key().as_bytes());
        id.update([0]);
    }
    id.update(record.run_id.as_str().as_bytes());
    id.update([0]);
    id.update(exec.key.as_str().as_bytes());
    let mut call = BackgroundRequest {
        origin: TaskOrigin::from_run(live, exec, lead).await?,
        requested_by: owner.clone(),
        request_id: format!("chat-{}", hex::encode(id.finalize())),
        action: BackgroundAction::List,
    };
    let result = match exec.name.as_str() {
        "start_task" => {
            call.action = BackgroundAction::Start {
                instruction: text(exec.args["instruction"].as_str().unwrap_or_default())?
                    .to_owned(),
            };
            let request = call.start(&engine).await?;
            let task = engine
                .start_task_from(request, Some((&call, record.attempt)))
                .await?;
            json!({"task_id":task.id(),"accepted":true})
        }
        "list_tasks" => call.list(&engine).await?,
        "steer_task" | "cancel_task" => call.control(&engine, exec, record.attempt).await?,
        _ => return Err(invalid("unknown background command")),
    };
    Ok(result.to_string())
}

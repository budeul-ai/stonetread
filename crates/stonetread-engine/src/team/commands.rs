//! Model-facing commands. Sender, task tree and requester are engine-bound.
//! Only a successful, fenced model call can produce the tool call ID used here.
use super::{
    TaskStatus, Team, board, kick,
    state::{Job, Wait, invalid, text},
    update,
};
use crate::run_loop::{Exit, Live, read};
use crate::tools::Exec;
use serde_json::{Value, json};
use stonetread_core::{
    AgentSnapshot, Collaboration, Error, ErrorCode, Result, RunStatus, ToolSpec,
};

pub(super) fn spec(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> ToolSpec {
    let mut parameters = json!({"type":"object","required":required,"additionalProperties":false});
    parameters["properties"] = properties;
    ToolSpec::builder(name)
        .description(description)
        .parameters(parameters)
        .build()
}

pub(crate) fn specs(snapshot: &AgentSnapshot, policy: &Collaboration, depth: u32) -> Vec<ToolSpec> {
    let string = json!({"type":"string","minLength":1});
    let mut tools = vec![
        spec(
            "list_agents",
            "List task IDs, instance IDs, roles and current states visible in this team.",
            json!({}),
            &[],
        ),
        spec(
            "send_message",
            "Send an update to a live task ID or parent. A report is not a final answer. Do not send approval decisions.",
            json!({"target":string,"message":string}),
            &["target", "message"],
        ),
        spec(
            "wait_agent",
            "Yield until any or all selected child tasks finish. Pass [] for outstanding children. With no children, wait for a message. A timeout does not stop work. Results arrive in a team update.",
            json!({
                "tasks":{"type":"array","items":string},"mode":{"type":"string","enum":["any","all"]},
                "timeout_ms":{"type":"integer","minimum":1,"maximum":86_400_000}
            }),
            &["tasks", "mode", "timeout_ms"],
        ),
    ];
    if !snapshot.subagents.is_empty() && depth < policy.max_depth {
        let agents: Vec<_> = snapshot
            .subagents
            .iter()
            .map(|agent| agent.key.as_str())
            .collect();
        let options = snapshot
            .subagents
            .iter()
            .map(|agent| format!("{}: {}", agent.key, agent.description))
            .collect::<Vec<_>>()
            .join("\n");
        let spawn = format!(
            "Start a worker in the background and return its task_id and instance_id now. \
            Continue independent work, then wait_agent. Give self-contained instructions.\n{options}"
        );
        tools.extend([
            spec(
                "spawn_agent",
                &spawn,
                json!({"agent":{"type":"string","enum":agents},"task":string}),
                &["agent", "task"],
            ),
            spec(
                "followup_task",
                "Start a fresh task on a finished child instance with its previous context.",
                json!({"instance_id":string,"task":string}),
                &["instance_id", "task"],
            ),
            spec(
                "interrupt_agent",
                "Cancel one of your child tasks and its descendants. Keeps its journal.",
                json!({"target":string}),
                &["target"],
            ),
            spec(
                "close_agent",
                "Stop your child and retire the instance. It cannot accept more work.",
                json!({"instance_id":string}),
                &["instance_id"],
            ),
        ]);
    }
    if policy.shared_tasks {
        tools.extend(board::specs());
    }
    tools
}

fn arg<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    text(args[name].as_str().unwrap_or_default())
}

impl Team {
    fn spawn(
        &mut self,
        id: &str,
        exec: &Exec,
        snapshot: &AgentSnapshot,
        now: i64,
    ) -> Result<Value> {
        let parent = self.job(id)?;
        if !self.capacity(parent)?.spawn {
            return Err(invalid("team size or depth limit reached"));
        }
        let followup = exec.name == "followup_task";
        let previous = if followup {
            let instance = arg(&exec.args, "instance_id")?;
            if self.closed_instances.contains(instance) {
                return Err(invalid("instance is closed"));
            }
            if self.jobs.values().any(|job| {
                job.view.instance_id == instance
                    && (!job.view.status.is_terminal() || self.stops.contains(&job.view.id))
            }) {
                return Err(invalid("instance is busy"));
            }
            Some(
                self.jobs
                    .values()
                    .find(|job| {
                        job.view.instance_id == instance
                            && job.view.parent_id.as_deref() == Some(id)
                    })
                    .ok_or_else(|| invalid("unknown child instance"))?,
            )
        } else {
            None
        };
        let agent = match previous {
            Some(job) => job.view.agent.as_str(),
            None => arg(&exec.args, "agent")?,
        };
        let target = snapshot
            .subagents
            .iter()
            .find(|a| a.key.as_str() == agent)
            .ok_or_else(|| invalid("unregistered subagent"))?;
        let task_id = format!("{}.{}", parent.view.root_id, self.jobs.len());
        let instance = previous.map_or_else(|| task_id.clone(), |job| job.view.instance_id.clone());
        let instruction = arg(&exec.args, "task")?.to_owned();
        let view = super::TaskSnapshot {
            agent_instance: self.options.delegate_instances.get(agent).cloned(),
            id: task_id.clone(),
            root_id: parent.view.root_id.clone(),
            request_id: None,
            parent_id: Some(id.into()),
            instance_id: instance.clone(),
            requested_by: parent.view.requested_by.clone(),
            agent: agent.into(),
            instruction: instruction.clone(),
            status: TaskStatus::Queued,
            result: None,
            parts: Vec::new(),
            error: None,
            progress: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
        };
        let mut job = Job::new(
            view,
            parent.depth + 1,
            parent
                .deadline
                .min(now.saturating_add(i64::try_from(target.timeout_ms).unwrap_or(i64::MAX))),
        );
        job.refuse_questions = parent.refuse_questions || target.refuse_questions;
        if followup {
            job.enqueue(instruction);
        }
        self.jobs.insert(task_id.clone(), job);
        Ok(json!({"task_id":task_id,"instance_id":instance}))
    }

    fn wait_for(&mut self, id: &str, args: &Value, now: i64) -> Result<Value> {
        let all = args["mode"] == "all";
        let mut tasks = args["tasks"]
            .as_array()
            .ok_or_else(|| invalid("tasks must be a list"))?
            .iter()
            .map(|v| v.as_str().unwrap_or_default().to_owned())
            .collect::<Vec<_>>();
        let children = self.children(id);
        let job = self.job_mut(id)?;
        if tasks.is_empty() {
            tasks = children
                .iter()
                .filter(|key| !job.read.contains(*key))
                .cloned()
                .collect();
        }
        if tasks.iter().any(|key| !children.contains(key)) {
            return Err(invalid("wait only for your child tasks"));
        }
        if !all {
            tasks.retain(|key| !job.read.contains(key));
        }
        if tasks.is_empty() && !children.is_empty() {
            return Ok(json!({"remaining":0}));
        }
        tasks.sort();
        tasks.dedup();
        let timeout = args["timeout_ms"]
            .as_i64()
            .unwrap_or(30000)
            .clamp(1, 86_400_000);
        job.waiting = Some(Wait {
            all: all && !tasks.is_empty(),
            tasks,
            until: now.saturating_add(timeout),
        });
        Ok(json!({"waiting":true}))
    }

    fn command(
        &mut self,
        id: &str,
        exec: &Exec,
        snapshot: &AgentSnapshot,
        now: i64,
    ) -> Result<Value> {
        let args = &exec.args;
        match exec.name.as_str() {
            "spawn_agent" | "followup_task" => self.spawn(id, exec, snapshot, now),
            "list_agents" => {
                let current = self.job(id)?;
                let agents: Vec<_> = self
                    .jobs
                    .values()
                    .filter(|job| {
                        self.policy.peer_messaging
                            || job.view.id == id
                            || job.view.parent_id.as_deref() == Some(id)
                            || current.view.parent_id.as_ref() == Some(&job.view.id)
                    })
                    .map(|job| {
                        let view = &job.view;
                        json!({"task_id":view.id,"instance_id":view.instance_id,
                       "agent":view.agent,"status":view.status,"parent_id":view.parent_id,
                       "closed":self.closed_instances.contains(&view.instance_id)})
                    })
                    .collect();
                Ok(json!({"agents":agents,"self":id}))
            }
            "send_message" => {
                let target = arg(args, "target")?;
                let message = arg(args, "message")?;
                let parent = self.job(id)?.view.parent_id.clone();
                let to = if target == "parent" {
                    parent
                        .as_deref()
                        .ok_or_else(|| invalid("root has no parent"))?
                } else {
                    target
                };
                let to_parent = parent.as_deref() == Some(to);
                if id == to
                    || (!to_parent
                        && self.job(to)?.view.parent_id.as_deref() != Some(id)
                        && !self.policy.peer_messaging)
                {
                    return Err(invalid("messaging this task is not permitted"));
                }
                self.send(id, to, message, false)?;
                if to_parent {
                    self.job_mut(id)?.view.progress.push(message.to_owned());
                }
                Ok(json!({"sent":true}))
            }
            "wait_agent" => self.wait_for(id, args, now),
            "close_agent" => {
                let instance = arg(args, "instance_id")?;
                let tasks: Vec<_> = self
                    .jobs
                    .values()
                    .filter(|job| {
                        job.view.instance_id == instance
                            && job.view.parent_id.as_deref() == Some(id)
                    })
                    .map(|job| job.view.id.clone())
                    .collect();
                if tasks.is_empty() {
                    return Err(invalid("unknown child instance"));
                }
                for task in tasks {
                    self.stop(&task, TaskStatus::Cancelled, None);
                }
                self.closed_instances.insert(instance.to_owned());
                Ok(json!({"closed":instance}))
            }
            "interrupt_agent" => {
                let target = arg(args, "target")?;
                if self.job(target)?.view.parent_id.as_deref() != Some(id) {
                    return Err(invalid("only a parent can stop its child"));
                }
                self.stop(target, TaskStatus::Cancelled, None);
                let status = self.job(target)?.view.status;
                if status == TaskStatus::Cancelled {
                    Ok(json!({"cancelled":target}))
                } else {
                    Ok(json!({"task_id":target,"status":status}))
                }
            }
            name if self.policy.shared_tasks => self.board.execute(id, name, args, now),
            _ => Err(invalid("unavailable collaboration command")),
        }
    }
}

/// Opt-in sharing is bounded by the parent's model input. Never forward a
/// summary, files, hidden messages, raw tool data, or another task's mailbox.
async fn conversation(live: &Live, exec: &Exec) -> Result<Option<String>> {
    use stonetread_core::{MessageQuery, Role, SubagentContext};
    if exec.name != "spawn_agent"
        || !live.snapshot.subagents.iter().any(|agent| {
            agent.context == SubagentContext::Conversation
                && exec.args["agent"] == agent.key.as_str()
        })
    {
        return Ok(None);
    }
    let record = &live.owned.record;
    let query = MessageQuery::new(&record.scope)
        .visible_only()
        .roles([Role::Assistant, Role::User]);
    let messages = live.store().messages(&query).await?;
    let mut entries = Vec::new();
    for stored in messages {
        let message = &stored.message;
        if message.tool_calls.iter().any(|c| c.id == exec.key) {
            break;
        }
        if (stored.seq <= live.progress.boundary()
            || stored.run_id.as_ref() == Some(&record.run_id))
            && !message.incomplete
            && message.is_read_by(live.key())
            && !message.content.trim().is_empty()
            && message.author.as_ref().is_none_or(|a| a.id() != "team")
        {
            entries.push(format!(
                "[{}] {}",
                crate::context::name_of(message),
                message.content
            ));
        }
    }
    Ok((!entries.is_empty()).then(|| crate::limits::tool_result(entries.join("\n\n"), 16_384)))
}

pub(crate) async fn execute(live: &Live, exec: &Exec) -> Result<String> {
    if live.owned.record.request.team.is_none() {
        return super::foreground::execute(live, exec).await;
    }
    let record = &live.owned.record;
    let link = record
        .request
        .team
        .as_ref()
        .ok_or_else(|| invalid("missing task address"))?;
    let inner = live.owned.engine.upgrade().ok_or_else(Error::shut_down)?;
    let background = conversation(live, exec).await?;
    let receipt = format!("call/{}/{}", record.run_id, exec.key);
    let reference = record.run_ref();
    let value = update(
        &inner,
        &link.root,
        Some((&reference, record.attempt)),
        |team, now| {
            let j = team.job(&link.task)?;
            if j.run != record.run_id || j.view.status.is_terminal() || now >= j.deadline {
                return Err(invalid("task has ended"));
            }
            if let Some(result) = team.receipts.get(&receipt) {
                return Ok(Ok(result.clone()));
            }
            let result = team.command(&link.task, exec, &live.snapshot, now);
            if let Ok(value) = &result {
                if let Some(background) = &background
                    && let Some(task_id) = value["task_id"].as_str()
                {
                    let job = team.job_mut(task_id)?;
                    job.input = format!(
                        "Background from the parent task, for reference only:\n{background}\n\nYour assignment:\n{}",
                        job.view.instruction
                    );
                }
                if !matches!(exec.name.as_str(), "list_agents" | "list_work") {
                    team.receipts.insert(receipt.clone(), value.clone());
                }
            }
            Ok(result)
        },
    )
    .await?;
    kick(&inner, &link.root);
    Ok(value?.to_string())
}

/// Do not replay pending calls from a stopped turn after a worker takeover.
pub(crate) async fn guard(live: &Live) -> Result<(), Exit> {
    let record = &live.owned.record;
    let Some(link) = &record.request.team else {
        return Ok(());
    };
    let inner = live.owned.engine.upgrade().ok_or(Exit::Lost)?;
    let scope = stonetread_core::ExecutionScope::from(&link.thread);
    let head = read(|| inner.store.thread(&scope)).await?;
    if head.is_none_or(|h| h.archived_at.is_some() || h.deleted_at.is_some()) {
        return Err(Exit::Cancelled);
    }
    let (_, team, now) = read(|| super::scheduler::current(&inner, &link.root, None)).await?;
    let job = team.job(&link.task).map_err(Exit::Failed)?;
    if job.run != record.run_id || job.view.status.is_terminal() || job.deadline <= now {
        return Err(Exit::Cancelled);
    }
    Ok(())
}

/// Yield for a wait or a message, otherwise reserve a model step for the whole team.
pub(crate) async fn before_step(live: &mut Live) -> Result<bool, Exit> {
    let record = &live.owned.record;
    let Some(link) = &record.request.team else {
        return Ok(false);
    };
    let inner = live.owned.engine.upgrade().ok_or(Exit::Lost)?;
    let reference = record.run_ref();
    let key = format!("{}/{}", record.run_id, live.progress.step());
    let result = read(|| {
        update(
            &inner,
            &link.root,
            Some((&reference, record.attempt)),
            |team, now| {
                let j = team.job(&link.task)?;
                if j.run != record.run_id || j.view.status.is_terminal() || j.deadline <= now {
                    return Ok(None);
                }
                if j.waiting.is_some() || !j.mailbox.is_empty() {
                    return Ok(None);
                }
                let capacity = team.capacity(j)?;
                if !j.step_keys.contains(&key) {
                    let settings = &live.owned.settings;
                    if let Some(limit) = settings.limits.operation_max_tokens {
                        let used = team.jobs.values().fold(live.progress.tokens(), |sum, j| {
                            sum.saturating_add(j.view.input_tokens)
                                .saturating_add(j.view.output_tokens)
                        });
                        if used >= limit {
                            return Err(crate::budget::exhausted("team token"));
                        }
                    }
                    let max_steps = settings
                        .limits
                        .operation_max_model_calls
                        .unwrap_or(u32::MAX)
                        .min(team.policy.max_steps);
                    if team.steps >= max_steps {
                        return Err(crate::budget::exhausted("team model step"));
                    }
                    if !capacity.step {
                        return Err(crate::budget::exhausted("subtree model step"));
                    }
                    team.steps += 1;
                    team.job_mut(&link.task)?.step_keys.insert(key.clone());
                }
                Ok(Some(team.child_tools(&link.task, capacity.spawn)))
            },
        )
    })
    .await;
    // Team writes fence an expired lease immediately, even when the local renewal loop
    // has not yet noticed a pause. Never turn a lost reservation into a failed task.
    if let Err(Exit::Failed(error)) = &result
        && error.code() == ErrorCode::InvalidArgument
    {
        let Some(current) = read(|| live.store().run(&reference)).await? else {
            return Err(Exit::Lost);
        };
        if current.attempt != record.attempt
            || current.status != RunStatus::Running
            || current.lease_handed_over
        {
            return Err(Exit::Lost);
        }
        if current.cancel_requested_at.is_some() {
            return Err(Exit::Cancelled);
        }
        // The lease may already have been renewed since the failed write. Older
        // stores do not mark this error, so also check the current store clock.
        if std::error::Error::source(error).is_some_and(
            <dyn std::error::Error + 'static>::is::<stonetread_core::store::ExpiredTeamLease>,
        ) {
            return Err(Exit::Lost);
        }
        let now = read(|| live.store().now()).await?;
        if current.lease_until.is_none_or(|end| end <= now) {
            return Err(Exit::Lost);
        }
    }
    let Some(child_tools) = result? else {
        return Ok(true);
    };
    live.table.child_tools = child_tools;
    Ok(false)
}

//! Common transition function. Every mutation runs inside the conversation transaction.
use serde::{Deserialize, Serialize};
use stonetread_core::{
    Author, DispatchAdmission, DispatchPlan, DispatchSnapshot, DispatchStatus as Status,
    DispatchStep, Error, ExecutionScope, Message, Result, Role, RunId, RunRecord, RunStatus,
    StepStatus as Step, StoredRunRequest, ThreadId,
};
use time::UtcDateTime;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub snapshot: DispatchSnapshot,
    author: Author,
    proof: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    has_files: bool,
    plan: DispatchPlan,
    position: usize,
}

pub(crate) enum Change {
    Start,
    Continue {
        next: RunId,
        waits: Waits,
    },
    /// The waits of the step's run changed and no run was picked to carry it on (a question
    /// expired while others are still pending).
    Waiting(Waits),
    Finish {
        status: RunStatus,
        waits: Waits,
        /// The queued run of this plan that continues the finishing run: a sub-agent's last
        /// result came in while the run still ran and reserved it (C4).
        carrier: Option<RunId>,
        reason: Option<String>,
    },
    Cancel,
    Expire,
}

/// What the run of a step still waits for: its pending blocking questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Waits {
    /// Nothing: the step can go on.
    Nothing,
    /// Only its sub-agents (subagents.md "실행 계획 안의 `delegate_task`"): the step still works and
    /// nobody is asked anything, so the plan is not `waiting_input`.
    Subagents,
    /// A person or the client: an approval, an input or a client tool result.
    Input,
}

impl Waits {
    /// From the run's pending blocking questions: how many there are, and how many of them
    /// are not `subagent` questions.
    pub(crate) fn of(pending: usize, for_input: usize) -> Self {
        if for_input > 0 {
            Self::Input
        } else if pending > 0 {
            Self::Subagents
        } else {
            Self::Nothing
        }
    }
}

pub(crate) fn missing() -> Error {
    Error::invalid_argument("dispatch not found in this conversation")
}

impl Record {
    pub fn new(thread: &ThreadId, msg: &Message, plan: &DispatchPlan) -> Result<Self> {
        thread.validate()?;
        crate::checks::input_message(msg)?;
        if msg.role != Role::User
            || msg.question_id.is_some()
            || msg.incomplete
            || msg.for_agent.is_some()
            || !msg.in_context
            || !msg.visible
            || !msg.tool_calls.is_empty()
            || msg.tool_call_id.is_some()
            || msg.activity.is_some()
            || msg.allowed_by.is_some()
            || msg.approved_by.is_some()
        {
            return Err(Error::invalid_argument(
                "dispatch needs an ordinary public user message",
            ));
        }
        let author = msg
            .author
            .clone()
            .ok_or_else(|| Error::invalid_argument("dispatch requires an author"))?;
        if !(1..=64).contains(&plan.agents().len()) {
            return Err(Error::invalid_argument("dispatch requires 1 to 64 agents"));
        }
        let mut steps = Vec::new();
        for agent in plan.agents() {
            agent.validate()?;
            if let Some(tools) = plan.tools_at(steps.len()) {
                for tool in tools {
                    stonetread_core::limits::check_tool_name(&tool.name)?;
                }
            }
            steps.push(DispatchStep {
                agent: agent.clone(),
                status: Step::Pending,
                first_run_id: None,
                run_id: None,
                reason: None,
            });
        }
        // Retain the exact digest of existing text-only dispatches.
        let metadata = serde_json::Value::Object(msg.metadata.clone()).to_string();
        let mut fields = vec![author.id(), msg.content.as_str(), metadata.as_str()];
        let parts;
        let has_files = msg.attachments().next().is_some();
        if has_files {
            parts = serde_json::json!(msg.parts).to_string();
            fields.push(&parts);
        }
        let proof = crate::receipt::digest_fields(&fields);
        let mut record = Self {
            author,
            proof,
            has_files,
            plan: plan.clone(),
            position: 0,
            snapshot: DispatchSnapshot {
                thread_id: thread.clone(),
                message_id: msg.id.clone(),
                message_seq: 0,
                status: Status::Queued,
                steps,
                final_message: None,
            },
        };
        record.ready();
        // Validate the full object MySQL will persist, including its envelope.
        crate::checks::dispatch(&record)?;
        Ok(record)
    }

    fn ready(&mut self) {
        let step = &mut self.snapshot.steps[self.position];
        let id = RunId::generate();
        step.first_run_id = Some(id.clone());
        step.run_id = Some(id);
        step.status = Step::Ready;
    }

    pub fn view(&self, archived: bool, deleted: bool) -> Result<DispatchSnapshot> {
        if deleted {
            return Err(Error::new(
                stonetread_core::ErrorCode::ThreadDeleted,
                "dispatch conversation was deleted",
            ));
        }
        if archived
            && !self.snapshot.status.is_finished()
            && self
                .snapshot
                .steps
                .get(self.position)
                .is_some_and(|step| step.status != Step::Running)
        {
            return Err(Error::new(
                stonetread_core::ErrorCode::ThreadArchived,
                "cannot start another step in an archived conversation",
            ));
        }
        Ok(self.snapshot.clone())
    }

    pub fn active(&self) -> Option<&RunId> {
        if self.snapshot.status.is_finished() {
            return None;
        }
        self.snapshot.steps.get(self.position)?.run_id.as_ref()
    }

    /// A dispatch reserves runs for only one step at a time. Among runs of this dispatch,
    /// those inserted since this first run belong to the current step, even if an agent
    /// occurs in several steps. The active run owns the remaining questions until ready.
    pub fn active_step_runs(&self) -> Option<(&RunId, &RunId)> {
        let current = self.active()?;
        let first = self
            .snapshot
            .steps
            .get(self.position)?
            .first_run_id
            .as_ref()?;
        Some((first, current))
    }

    /// A partial reply can reserve a carrier before it is allowed to start.
    /// Keep this predicate in sync with `mysql::sweeps::STARTABLE`.
    pub fn ready_for(&self, run: &RunId) -> bool {
        matches!(self.snapshot.status, Status::Queued | Status::Running)
            && self
                .snapshot
                .steps
                .get(self.position)
                .is_some_and(|step| step.status == Step::Ready && step.run_id.as_ref() == Some(run))
    }

    pub fn replay(&self, attempt: &Self) -> Result<DispatchAdmission> {
        if self.proof != attempt.proof || self.plan != attempt.plan {
            return Err(Error::invalid_argument(
                "dispatch message ID reused with different input or plan",
            ));
        }
        Ok(DispatchAdmission {
            snapshot: self.snapshot.clone(),
            queued: None,
            replayed: true,
        })
    }

    /// A later step cannot read a role's private context if another
    /// assignee reserved that role before the preceding step finished.
    pub fn refuse_assigned(&mut self, run: &RunId, now: UtcDateTime) -> Result<()> {
        self.apply(
            run,
            Change::Finish {
                status: RunStatus::Failed,
                waits: Waits::Nothing,
                carrier: None,
                reason: Some("agent_instance_required".into()),
            },
            now,
        )?;
        Ok(())
    }

    pub fn reservation(&self, now: UtcDateTime) -> RunRecord {
        let step = &self.snapshot.steps[self.position];
        let request = StoredRunRequest {
            client_tools: self.plan.tools_at(self.position).map(<[_]>::to_vec),
            file_inputs: if self.has_files {
                vec![self.snapshot.message_seq]
            } else {
                Vec::new()
            },
            dispatch_id: Some(self.snapshot.message_id.clone()),
            requested_by_name: self.author.display_name().map(str::to_owned),
            ..Default::default()
        };
        crate::rules::queued_run(
            ExecutionScope::from(&self.snapshot.thread_id),
            step.run_id.clone().expect("ready step has a run"),
            step.agent.clone(),
            Some(Author::new(self.author.id())),
            request,
            now,
        )
    }

    pub fn apply(
        &mut self,
        id: &RunId,
        change: Change,
        now: UtcDateTime,
    ) -> Result<Option<RunRecord>> {
        if self.active() != Some(id) {
            return match change {
                Change::Cancel | Change::Expire | Change::Waiting(_) | Change::Finish { .. } => {
                    Ok(None)
                }
                // Nothing carries on a step of a plan that has ended (core C4).
                Change::Continue { .. } if self.active().is_none() => Ok(None),
                _ => Err(Error::store("run is not the active dispatch step")),
            };
        }
        let step = &mut self.snapshot.steps[self.position];
        match change {
            Change::Start => {
                if step.status != Step::Ready {
                    return Err(Error::store("dispatch step is not ready"));
                }
                step.status = Step::Running;
                self.snapshot.status = Status::Running;
            }
            Change::Continue { next, waits } => {
                // A partially answered step must still point to the run that owns the
                // remaining questions. Its carrier cannot begin until all have closed.
                (step.status, self.snapshot.status) = match waits {
                    Waits::Input => (Step::WaitingInput, Status::WaitingInput),
                    Waits::Subagents => (Step::Running, Status::Running),
                    Waits::Nothing => {
                        step.run_id = Some(next);
                        (Step::Ready, Status::Running)
                    }
                };
            }
            Change::Waiting(Waits::Input)
            | Change::Finish {
                status: RunStatus::Succeeded | RunStatus::Interrupted,
                waits: Waits::Input,
                ..
            } => {
                step.status = Step::WaitingInput;
                self.snapshot.status = Status::WaitingInput;
            }
            // The run parked its `delegate_task` calls and ended: the step works on in its
            // sub-agents, and goes on with the run that reads their results.
            Change::Waiting(Waits::Subagents)
            | Change::Finish {
                status: RunStatus::Succeeded,
                waits: Waits::Subagents,
                ..
            } => {
                step.status = Step::Running;
                self.snapshot.status = Status::Running;
            }
            Change::Waiting(Waits::Nothing) => {}
            // Its sub-agents' results were all in before the run ended: the step goes on with
            // the run they reserved.
            Change::Finish {
                status: RunStatus::Succeeded,
                waits: Waits::Nothing,
                carrier: Some(next),
                ..
            } => {
                step.status = Step::Ready;
                step.run_id = Some(next);
                self.snapshot.status = Status::Running;
            }
            Change::Finish {
                status: RunStatus::Succeeded,
                ..
            } => {
                step.status = Step::Succeeded;
                if self.position + 1 < self.snapshot.steps.len() {
                    self.position += 1;
                    self.ready();
                    return Ok(Some(self.reservation(now)));
                }
                self.snapshot.status = Status::Succeeded;
            }
            other => {
                let (status, reason) = match other {
                    Change::Cancel
                    | Change::Finish {
                        status: RunStatus::Cancelled,
                        ..
                    } => (Status::Cancelled, "cancelled".to_owned()),
                    Change::Expire => (Status::Failed, "input_expired".to_owned()),
                    Change::Finish { reason, .. } => (
                        Status::Failed,
                        reason.unwrap_or_else(|| "run_failed".into()),
                    ),
                    _ => unreachable!(),
                };
                step.status = if status == Status::Failed {
                    Step::Failed
                } else {
                    Step::Cancelled
                };
                step.reason = Some(reason);
                self.snapshot.status = status;
                for rest in &mut self.snapshot.steps[self.position + 1..] {
                    rest.status = Step::Skipped;
                    rest.reason = Some("predecessor_not_succeeded".to_owned());
                }
            }
        }
        Ok(None)
    }
}

pub(crate) fn routed(
    scope: &ExecutionScope,
    input: &stonetread_core::InputOutcome,
    routes: &std::collections::BTreeMap<stonetread_core::MessageId, DispatchPlan>,
) -> Result<Vec<Record>> {
    let thread = scope.validate_conversation()?;
    input
        .messages
        .iter()
        .map(|stored| {
            let plan = routes
                .get(&stored.id)
                .ok_or_else(|| Error::invalid_argument("no plan for new message"))?;
            let mut ordinary = stored.message.clone();
            ordinary.question_id = None; // classified as ordinary by record_in
            let mut record = Record::new(thread, &ordinary, plan)?;
            record.snapshot.message_seq = stored.seq;
            Ok(record)
        })
        .collect()
}

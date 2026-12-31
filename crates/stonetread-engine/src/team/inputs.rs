//! Server-authorized input to a specific task. The receipt and the mailbox
//! change in one team revision. An event carries no authority of its own.

use super::state::{Job, Team, invalid, text};
use super::{Origin, TaskHandle, TaskStatus, kick, mutate, question_team, root_of};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use stonetread_core::{Author, MessageId, Result, RunId};

fn identifier(value: &str, limit: usize) -> Result<()> {
    if value.is_empty()
        || value.len() > limit
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    {
        return Err(invalid(&format!(
            "event identifiers require 1 to {limit} letters, digits, '.', '_' or '-' (ASCII)"
        )));
    }
    Ok(())
}

/// An observation verified by the application. All three fields are opaque
/// identifiers, never instructions, credentials, URLs or authorization grants.
#[derive(Clone, Debug)]
pub struct TaskEvent {
    key: TaskInputKey,
    reference: String,
}

impl TaskEvent {
    /// Use ASCII letters, digits, dots, underscores and hyphens. Limits are
    /// 64 bytes for the source, 128 for the event ID and 256 for its reference.
    pub fn new(
        source: impl Into<String>,
        event_id: impl Into<String>,
        reference: impl Into<String>,
    ) -> Result<Self> {
        let key = TaskInputKey::event(source, event_id);
        key.validate()?;
        let reference = reference.into();
        identifier(&reference, 256)?;
        Ok(Self { key, reference })
    }
}

/// Identifies a receipt on a task handle. Events and steering never share keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TaskInputKey {
    /// Unique per target task and event source.
    Event { source: String, event_id: String },
    /// A steering ID is unique across the entire task tree.
    Steer { message_id: String },
}

impl TaskInputKey {
    /// Look up an application event.
    #[must_use]
    pub fn event(source: impl Into<String>, event_id: impl Into<String>) -> Self {
        Self::Event {
            source: source.into(),
            event_id: event_id.into(),
        }
    }

    /// Look up an instruction submitted with [`TaskHandle::steer`].
    #[must_use]
    pub fn steer(message_id: impl Into<String>) -> Self {
        Self::Steer {
            message_id: message_id.into(),
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Event { source, event_id } => {
                identifier(source, 64)?;
                identifier(event_id, 128)
            }
            Self::Steer { message_id } => MessageId::from(message_id).validate(),
        }
    }
}

/// What the scheduler has committed, independently of model or tool execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TaskInputStatus {
    /// The input is waiting in the private mailbox.
    Queued,
    /// The input is in the immutable reservation for a turn.
    Scheduled,
    /// The task ended before the input was reserved.
    ClosedUnused,
    /// Steering was accepted by a worker that did not track reservations.
    LegacyAccepted,
}

/// Public receipt. The original instruction or reference is never returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TaskInputReceipt {
    pub status: TaskInputStatus,
    /// Sequence within the team, absent for legacy steering.
    pub seq: Option<u32>,
    /// Present only for [`TaskInputStatus::Scheduled`]. A reservation may
    /// still be cancelled before the model receives its input.
    pub run_id: Option<RunId>,
}

/// Each job owns its keys, including when a follow-up reuses the same agent
/// instance. Keep only a fingerprint for conflict detection after consumption.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct RecordedInput {
    key: TaskInputKey,
    fingerprint: String,
    seq: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_id: Option<RunId>,
    // A scheduler pass can both collect mail and stop the task before the
    // reservation commits. On a fresh read every saved assignment is final.
    #[serde(skip)]
    staged: bool,
}

impl RecordedInput {
    fn receipt(&self, closed: bool) -> TaskInputReceipt {
        let status = if self.run_id.is_some() {
            TaskInputStatus::Scheduled
        } else if closed {
            TaskInputStatus::ClosedUnused
        } else {
            TaskInputStatus::Queued
        };
        TaskInputReceipt {
            status,
            seq: Some(self.seq),
            run_id: self.run_id.clone(),
        }
    }
}

impl Job {
    /// All mail in this revision was consumed together. A later cancellation
    /// or turn cannot change an earlier reservation.
    pub(super) fn schedule_inputs(&mut self) {
        for input in self.input_receipts.iter_mut().rev() {
            if input.run_id.is_some() {
                break;
            }
            input.run_id = Some(self.run.clone());
            input.staged = true;
        }
    }

    pub(super) fn discard_staged_inputs(&mut self) {
        for input in self.input_receipts.iter_mut().filter(|entry| entry.staged) {
            input.run_id = None;
            input.staged = false;
        }
    }
}

impl Team {
    fn receipt(
        &self,
        target: &str,
        key: &TaskInputKey,
        replay: Option<&str>,
    ) -> Result<Option<TaskInputReceipt>> {
        let job = self.job(target)?;
        if let Some(input) = job.input_receipts.iter().find(|i| &i.key == key) {
            if replay.is_some_and(|s| hex::encode(Sha256::digest(s)) != input.fingerprint) {
                return Err(invalid("this input ID already has different content"));
            }
            return Ok(Some(input.receipt(job.view.status.is_terminal())));
        }
        // Keep reading the original tree-wide steering keys. Their receipts
        // predate run tracking, so do not guess which turn received them.
        if let TaskInputKey::Steer { message_id } = key
            && let Some(old) = self.receipts.get(&format!("user/{message_id}"))
        {
            if let Some(message) = replay
                && (old[0] != target || old[1] != message)
            {
                return Err(invalid(
                    "this message id already targets another task or instruction",
                ));
            }
            if old[0] == target {
                return Ok(Some(TaskInputReceipt {
                    status: TaskInputStatus::LegacyAccepted,
                    seq: None,
                    run_id: None,
                }));
            }
        }
        Ok(None)
    }

    fn accept_input(
        &mut self,
        target: &str,
        key: &TaskInputKey,
        content: &str,
        now: i64,
    ) -> Result<TaskInputReceipt> {
        if let Some(previous) = self.receipt(target, key, Some(content))? {
            return Ok(previous);
        }
        let seq = match key {
            TaskInputKey::Steer { message_id } => {
                let sender = self.by.id().to_owned();
                let seq = self.send(&sender, target, content, true)?;
                self.receipts
                    .insert(format!("user/{message_id}"), json!([target, content]));
                seq
            }
            TaskInputKey::Event { source, event_id } => self.post(
                target,
                json!({
                    "kind": "event", "source": source, "event_id": event_id, "reference": content
                }),
            )?,
        };
        self.job_mut(target)?.input_receipts.push(RecordedInput {
            key: key.clone(),
            fingerprint: hex::encode(Sha256::digest(content)),
            seq,
            run_id: None,
            staged: false,
        });
        // A message waiter can be scheduled in this very revision.
        self.resume_ready(now);
        self.receipt(target, key, None)?
            .ok_or_else(|| invalid("missing input receipt"))
    }
}

impl TaskHandle {
    /// Deliver a verified observation to this task's private mailbox. The
    /// application authenticates the source and authorizes the target. Only
    /// the original requester may submit it. An event can wake a message
    /// waiter, but cannot answer a question or bypass an outstanding all-wait.
    ///
    /// Retry the same event on an uncertain response. A different reference
    /// for the same (task, source, event ID) is rejected, even after completion.
    pub async fn deliver_event(&self, by: &Author, event: TaskEvent) -> Result<TaskInputReceipt> {
        self.deliver(by, event.key, &event.reference, None, None)
            .await
    }

    /// Idempotent instruction targeted at this task. No other request can
    /// absorb it, including another request by this author in this thread.
    pub async fn steer(&self, by: &Author, message_id: &str, message: &str) -> Result<()> {
        self.steer_from(by, message_id, message, None).await
    }

    /// Like [`Self::steer`] with a request ID scoped to the sender in the
    /// whole conversation. Other roots, follow-ups and keyed answers cannot
    /// reuse it. Only a matching instruction at this same task may replay.
    /// Stores without atomic input receipts refuse the call.
    pub async fn steer_once(&self, by: &Author, request_id: &str, message: &str) -> Result<()> {
        let text = text(message)?;
        let key = TaskInputKey::steer(request_id);
        key.validate()?;
        let command = stonetread_core::TeamSteer {
            by,
            request_id,
            target: &self.id,
            text,
        };
        self.deliver(by, key, text, None, Some(command)).await?;
        Ok(())
    }

    pub(super) async fn steer_from(
        &self,
        by: &Author,
        message_id: &str,
        message: &str,
        origin: Origin<'_>,
    ) -> Result<()> {
        let key = TaskInputKey::steer(message_id);
        key.validate()?;
        self.deliver(by, key, text(message)?, origin, None).await?;
        Ok(())
    }

    async fn deliver(
        &self,
        by: &Author,
        key: TaskInputKey,
        content: &str,
        origin: Origin<'_>,
        steer: Option<stonetread_core::TeamSteer<'_>>,
    ) -> Result<TaskInputReceipt> {
        self.inner.open()?;
        by.validate()?;
        self.inner.ensure_not_closed(&self.thread).await?;
        let root = root_of(&self.id);
        let receipt = mutate(&self.inner, root, origin, steer, |thread, team, now| {
            if thread != &self.thread || team.by != *by {
                return Err(invalid("unknown task"));
            }
            // Expiry was already committed. Drain stopped runs even when the
            // new input is too late, and keep acknowledging earlier receipts.
            if team.job(&self.id)?.view.status == TaskStatus::Expired {
                let previous = team.receipt(&self.id, &key, Some(content))?;
                if steer.is_some() && previous.is_none() {
                    return Err(invalid("task deadline elapsed"));
                }
                return Ok(previous);
            }
            team.accept_input(&self.id, &key, content, now).map(Some)
        })
        .await?;
        kick(&self.inner, root);
        receipt.ok_or_else(|| invalid("task deadline elapsed"))
    }

    /// Return the latest committed receipt, or `None` when this task has no
    /// such key. The caller authenticates the original requester and checks
    /// conversation access. Receipts do not open or otherwise restart a task.
    pub async fn input_receipt(
        &self,
        by: &Author,
        key: TaskInputKey,
    ) -> Result<Option<TaskInputReceipt>> {
        by.validate()?;
        key.validate()?;
        let (record, team) = question_team(&self.inner, root_of(&self.id)).await?;
        if record.thread != self.thread || team.by != *by {
            return Err(invalid("unknown task"));
        }
        self.inner.ensure_not_closed(&self.thread).await?;
        team.receipt(&self.id, &key, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stonetread_core::Collaboration;

    fn team() -> Team {
        Team::new(
            "root",
            "lead",
            &Author::user("sam"),
            "Read",
            Collaboration::new(),
            10_000,
        )
    }

    #[test]
    fn event_ids_are_bounded_and_cannot_contain_free_form_input() {
        for bad in [
            "",
            "note from server",
            "a\nb",
            "\t",
            "https://user:pw@host",
            "../other",
            "é",
        ] {
            assert!(TaskEvent::new(bad, "e", "r").is_err());
            assert!(TaskEvent::new("checks", bad, "r").is_err());
            assert!(TaskEvent::new("checks", "e", bad).is_err());
        }
        assert!(TaskEvent::new("v.2-job_7", "i".repeat(128), "s".repeat(256)).is_ok());
        assert!(TaskEvent::new("s".repeat(64), "e", "r").is_ok());
        assert!(TaskEvent::new("s".repeat(65), "e", "r").is_err());
        assert!(TaskEvent::new("s", "e".repeat(129), "r").is_err());
        assert!(TaskEvent::new("s", "e", "r".repeat(257)).is_err());
    }

    #[test]
    fn any_wakes_for_an_event_but_all_consumes_it_only_after_timeout() {
        use crate::team::state::Wait;
        for all in [false, true] {
            let mut state = team();
            let mut child = state.jobs["root"].clone();
            child.view.id = "root.1".into();
            child.view.parent_id = Some("root".into());
            state.jobs.insert("root.1".into(), child);
            let lead = state.job_mut("root").unwrap();
            lead.view.status = TaskStatus::Waiting;
            lead.waiting = Some(Wait {
                tasks: vec!["root.1".into()],
                all,
                until: 5,
            });
            let key = TaskInputKey::event("source", "e1");
            let first = state.accept_input("root", &key, "ref", 1).unwrap();
            if all {
                assert_eq!(first.status, TaskInputStatus::Queued);
                state.resume_ready(5);
            } else {
                assert_eq!(first.status, TaskInputStatus::Scheduled);
            }
            let receipt = state.receipt("root", &key, None).unwrap().unwrap();
            assert_eq!(receipt.status, TaskInputStatus::Scheduled);
            let lead = &state.jobs["root"];
            let (_, body) = lead.input.split_once('\n').unwrap();
            let update: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(update["timed_out"], all);
            assert_eq!(
                update["messages"],
                json!([{
                    "seq":1, "kind":"event", "source":"source", "event_id":"e1", "reference":"ref",
                }])
            );
            assert_eq!(lead.mailbox, Vec::<serde_json::Value>::new());
            assert_eq!(state.jobs["root.1"].view.status, TaskStatus::Queued);
        }
    }

    #[test]
    fn legacy_steering_has_no_invented_sequence_or_run() {
        let mut old = team();
        old.receipts
            .insert("user/note".into(), json!(["root", "Prior message"]));
        old.messages = 1;
        let before = serde_json::to_value(&old).unwrap();
        assert!(before["jobs"]["root"].get("input_receipts").is_none());
        let mut restored: Team = serde_json::from_value(before.clone()).unwrap();
        let key = TaskInputKey::steer("note");
        let original = restored.receipt("root", &key, None).unwrap().unwrap();
        assert_eq!(
            original,
            TaskInputReceipt {
                status: TaskInputStatus::LegacyAccepted,
                seq: None,
                run_id: None,
            }
        );
        assert_eq!(
            restored
                .accept_input("root", &key, "Prior message", 1)
                .unwrap(),
            original
        );
        assert!(restored.accept_input("root", &key, "Different", 1).is_err());
        assert_eq!(serde_json::to_value(&restored).unwrap(), before);
        let queued = restored
            .accept_input("root", &TaskInputKey::event("s", "note"), "ref", 2)
            .unwrap();
        assert_eq!(queued.seq, Some(2));
    }

    #[test]
    fn a_storage_failure_closes_only_mail_that_was_not_reserved() {
        let mut t = team();
        let key = TaskInputKey::event("s", "a");
        t.accept_input("root", &key, "ref", 1).unwrap();
        t.finish_turn(
            "root",
            Some(&stonetread_core::Message::assistant("Early")),
            2,
        )
        .unwrap();
        let scheduled = t.receipt("root", &key, None).unwrap().unwrap();
        assert_eq!(scheduled.status, TaskInputStatus::Scheduled);
        // A new scheduler pass reads the reservation committed in the last pass.
        let mut t: Team = serde_json::from_value(serde_json::to_value(&t).unwrap()).unwrap();
        let steer = TaskInputKey::steer("next");
        t.accept_input("root", &steer, "Updated", 3).unwrap();
        // This attempt would have scheduled the second input, but the batch
        // fails its size check before the reservation can be written.
        t.finish_turn(
            "root",
            Some(&stonetread_core::Message::assistant("Next")),
            4,
        )
        .unwrap();
        t.storage_failure("root");
        assert_eq!(t.job("root").unwrap().view.status, TaskStatus::Failed);
        let mut recovered: Team =
            serde_json::from_value(serde_json::to_value(&t).unwrap()).unwrap();
        assert_eq!(
            recovered.accept_input("root", &key, "ref", 4).unwrap(),
            scheduled
        );
        let pending = recovered
            .accept_input("root", &steer, "Updated", 4)
            .unwrap();
        assert_eq!(pending.status, TaskInputStatus::ClosedUnused);
        assert_eq!(pending.run_id, None);
        assert!(
            recovered
                .accept_input("root", &steer, "Mismatch", 4)
                .is_err()
        );
        assert_eq!(recovered.messages, 2);
    }
}

//! The engine's `ToolHost`: what a running tool's `cx.post_question` and `cx.emit`
//! reach. One per execution of a call, so the `q{n}` counter restarts when the call runs again.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::Value;
use stonetread_core::{
    AgentKey, AllowedBy, Author, Grant, GrantLookup, JsonObject, PostQuestion, PostedQuestion,
    Question, QuestionStatus, RunEvent, RunId, ToolContext, ToolError, ToolEvent, ToolHost,
    ToolResult,
};

use crate::questions;
use crate::run_loop::{ActivitySoFar, Shared};
use crate::writer::RunPort;

mod attempt;
pub(crate) use attempt::Binding;

/// A JSON Patch applied to an activity's content; `None` when it does not apply or the result
/// is not an object.
pub(crate) fn apply_patch(content: &JsonObject, patch: &[Value]) -> Option<JsonObject> {
    let operations: json_patch::Patch =
        serde_json::from_value(Value::Array(patch.to_vec())).ok()?;
    let mut document = Value::Object(content.clone());
    json_patch::patch(&mut document, &operations.0).ok()?;
    match document {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// The prefix of StoneTread's own custom event names, which no tool may use.
const RESERVED_PREFIX: &str = "stonetread.";

/// Immutable evidence from the engine's original grant lookup. No handle or
/// credentials are exposed to the tool, and only the store decides liveness.
pub(crate) struct GrantBinding {
    pub(crate) lookup: GrantLookup,
    pub(crate) original: Grant,
}

/// One execution of one call.
pub(crate) struct Host {
    pub(crate) binding: std::sync::Weak<Binding>,
    pub(crate) allowed_by: AllowedBy,
    pub(crate) grant: Option<Arc<GrantBinding>>,
    pub(crate) port: RunPort,
    pub(crate) shared: Arc<Mutex<Shared>>,
    pub(crate) author: Author,
    pub(crate) agent: AgentKey,
    pub(crate) agent_instance: Option<stonetread_core::AgentInstanceId>,
    pub(crate) run: RunId,
    pub(crate) requested_by: Option<Author>,
    pub(crate) question_timeout: Option<Duration>,
    pub(crate) posted: AtomicU32,
    /// The run's signals: after a stop no question is asked.
    pub(crate) signals: crate::body::RunSignals,
    /// To find a question a call run again posted before.
    pub(crate) store: crate::body::StoreReads,
    pub(crate) thread: stonetread_core::ExecutionScope,
    /// A custom event with StoneTread's own prefix was dropped and logged: logged once a call.
    pub(crate) told_reserved: AtomicBool,
    /// The run is a sub-agent's, which asks nobody (subagents.md "제한").
    pub(crate) child: bool,
}

impl Host {
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A tool's custom event. Names that start with `stonetread.` are StoneTread's own
    /// (output.md "metadata"): a tool's would read as the framework's to a screen, so it is not
    /// passed on, with one WARN a call (the review of 2026-11-17, item 4).
    fn custom(&self, cx: &ToolContext, name: String, value: serde_json::Value) {
        if name.starts_with(RESERVED_PREFIX) {
            if !self.told_reserved.swap(true, Ordering::SeqCst) {
                tracing::warn!(
                    thread = %self.thread,
                    run = %self.run,
                    call = %cx.tool_call_id(),
                    name,
                    "a tool's custom event uses StoneTread's own prefix `stonetread.`; it is not passed on"
                );
            }
            return;
        }
        self.port.emit(RunEvent::Custom { name, value });
    }
}

/// Whether the store can hold `value` as `what`; when it cannot, the event is neither applied
/// nor emitted, and the first such event of the run is logged.
fn fits(shared: &mut Shared, what: &str, value: &Value) -> bool {
    match stonetread_core::limits::check_json(what, value) {
        Ok(()) => true,
        Err(error) => {
            if !shared.warned_too_large {
                shared.warned_too_large = true;
                tracing::warn!(%error, "a tool's {what} is too large for the store; it is left out");
            }
            false
        }
    }
}

impl ToolHost for Host {
    fn guard_file_write(&self) -> BoxFuture<'_, ToolResult<()>> {
        Box::pin(async move {
            let inactive = || ToolError::new("the tool call is no longer active");
            let id = self.binding.upgrade().ok_or_else(inactive)?.id.clone();
            crate::files::mark_output(&self.port, Some(&id))
                .await
                .map_err(|_| inactive())?;
            self.recheck_grant().await
        })
    }

    fn inspect_admission<'a>(
        &'a self,
        cx: &'a ToolContext,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, ToolResult<stonetread_core::ToolAdmission>> {
        Box::pin(async move { Ok(self.inspect(cx, name, arguments, false).await?.0) })
    }

    fn inspect_attempt<'a>(
        &'a self,
        cx: &'a ToolContext,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, ToolResult<stonetread_core::ToolAttempt>> {
        Box::pin(async move {
            let (admission, prior) = self.inspect(cx, name, arguments, true).await?;
            let unknown = prior.ok_or_else(|| ToolError::new("tool history is unavailable"))?;
            Ok(stonetread_core::ToolAttempt::new(admission, unknown))
        })
    }

    fn recheck_grant(&self) -> BoxFuture<'_, ToolResult<()>> {
        Box::pin(async move {
            if self.binding.upgrade().is_none() {
                return Err(ToolError::new("the tool call is no longer active"));
            }
            if self.allowed_by != AllowedBy::Grant {
                return Ok(());
            }
            let unavailable = || ToolError::new("the original grant could not be verified");
            let binding = self.grant.as_ref().ok_or_else(unavailable)?;
            let current = self
                .store
                .find_grant(&binding.lookup)
                .await
                .map_err(|_| unavailable())?;
            // A broader fallback grant, another approver, and a renewal in
            // place can all match the same lookup. None is the original row.
            if current.as_ref() != Some(&binding.original) {
                return Err(unavailable());
            }
            Ok(())
        })
    }

    fn activities<'a>(
        &'a self,
        kind: &'a str,
    ) -> BoxFuture<'a, ToolResult<Vec<(stonetread_core::MessageId, JsonObject)>>> {
        Box::pin(async move {
            let query = stonetread_core::MessageQuery::new(&self.thread)
                .roles([stonetread_core::Role::Activity])
                .visible_only();
            let stored = self
                .store
                .messages(&query)
                .await
                .map_err(|_| ToolError::new("could not read activities"))?;
            let mut rows = indexmap::IndexMap::new();
            for row in stored {
                if let Some(a) = row.message.activity
                    && a.kind == kind
                {
                    rows.insert(row.message.id, a.content);
                }
            }
            for (id, current) in &self.shared().activities {
                if current.kind != kind {
                    rows.shift_remove(id);
                    continue;
                }
                let mut content = current
                    .content
                    .clone()
                    .or_else(|| rows.get(id).cloned())
                    .unwrap_or_default();
                for patch in &current.pending_patches {
                    if let Some(updated) = apply_patch(&content, patch) {
                        content = updated;
                    }
                }
                rows.insert(id.clone(), content);
            }
            Ok(rows.into_iter().collect())
        })
    }

    fn post_question<'a>(
        &'a self,
        cx: &'a ToolContext,
        question: Question,
    ) -> BoxFuture<'a, ToolResult<PostedQuestion>> {
        async move {
            if self.signals.is_cancelled() {
                return Err(ToolError::new(crate::sentences::STOPPED_NO_QUESTION));
            }
            if self.child {
                return Err(ToolError::new(crate::sentences::SUBAGENT_NO_QUESTION));
            }
            let n = self.posted.fetch_add(1, Ordering::SeqCst) + 1;
            // A call run again asks the same questions: one posted before is given back as it
            // is, and nothing is written or sent.
            let id = stonetread_core::QuestionId::posted(cx.tool_call_id(), n);
            let query = stonetread_core::QuestionQuery::new(&self.thread).ids(vec![id.clone()]);
            match self.store.questions(&query).await {
                Ok(found) if !found.is_empty() => return Ok(PostedQuestion { id }),
                Ok(_) => {}
                Err(error) => {
                    self.posted.fetch_sub(1, Ordering::SeqCst);
                    return Err(ToolError::new(format!(
                        "the question could not be posted: {error}"
                    )));
                }
            }
            let mut new = questions::posted(
                cx.tool_call_id(),
                n,
                &question,
                self.requested_by.as_ref(),
                self.question_timeout,
            );
            new.body.agent_instance.clone_from(&self.agent_instance);
            // A body the store cannot hold is the tool's error, and takes no number.
            let body = serde_json::to_value(&new.body).unwrap_or(Value::Null);
            if stonetread_core::limits::check_json("question", &body).is_err() {
                self.posted.fetch_sub(1, Ordering::SeqCst);
                return Err(ToolError::new(
                    "the question is larger than the store can hold",
                ));
            }
            let card = questions::card(&new.question_id, &self.author);
            let event = RunEvent::QuestionCard {
                question: Box::new(questions::as_pending(
                    &new,
                    &self.agent,
                    &self.thread,
                    &self.run,
                )),
                status: QuestionStatus::Pending,
            };
            self.port
                .post_question(
                    PostQuestion {
                        question: new,
                        card,
                        result: None,
                        events: Vec::new(),
                    },
                    vec![event],
                )
                .await
                .map_err(|_| ToolError::new("the run can no longer write on this process"))
        }
        .boxed()
    }

    fn emit(&self, cx: &ToolContext, event: ToolEvent) {
        match event {
            ToolEvent::State(state) => {
                let mut shared = self.shared();
                if !fits(&mut shared, "state", &state) {
                    return;
                }
                let previous = shared.state.replace(state.clone());
                shared.state_changed = true;
                // Emitted under the lock, so two tools' changes go out in the order they were made.
                self.port.emit(RunEvent::State { state, previous });
            }
            ToolEvent::Activity {
                message,
                kind,
                content,
            } => {
                let mut shared = self.shared();
                if !fits(&mut shared, "activity", &Value::Object(content.clone())) {
                    return;
                }
                let made_here = shared
                    .activities
                    .get(&message)
                    .is_none_or(|entry| entry.made_here);
                shared.activities.insert(
                    message.clone(),
                    ActivitySoFar {
                        kind: kind.clone(),
                        content: Some(content.clone()),
                        pending_patches: Vec::new(),
                        made_here,
                    },
                );
                self.port.emit(RunEvent::Activity {
                    message,
                    kind,
                    content,
                });
            }
            ToolEvent::ActivityPatch {
                message,
                kind,
                patch,
            } => {
                let mut shared = self.shared();
                let entry =
                    shared
                        .activities
                        .entry(message.clone())
                        .or_insert_with(|| ActivitySoFar {
                            kind: kind.clone(),
                            content: None,
                            pending_patches: Vec::new(),
                            made_here: false,
                        });
                match &entry.content {
                    Some(content) => match apply_patch(content, &patch) {
                        Some(patched) => {
                            let as_json = Value::Object(patched);
                            match stonetread_core::limits::check_json("activity", &as_json) {
                                Ok(()) => {
                                    if let Value::Object(patched) = as_json {
                                        entry.content = Some(patched);
                                    }
                                }
                                Err(error) => {
                                    let warn = !shared.warned_too_large;
                                    shared.warned_too_large = true;
                                    if warn {
                                        tracing::warn!(%error, "a tool's activity is too large for the store; it is left out");
                                    }
                                    return;
                                }
                            }
                        }
                        None => {
                            tracing::warn!(message = %message, "an activity patch does not apply; it is dropped");
                        }
                    },
                    // An activity an earlier run made: applied to its stored content at the finish.
                    None => entry.pending_patches.push(patch.clone()),
                }
                self.port.emit(RunEvent::ActivityPatch {
                    message,
                    kind,
                    patch,
                });
            }
            ToolEvent::Custom { name, value } => self.custom(cx, name, value),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_patch_changes_an_activity_and_a_bad_one_does_not_apply() {
        let content = json!({"done": 1}).as_object().unwrap().clone();
        let patched = apply_patch(
            &content,
            &[json!({"op": "replace", "path": "/done", "value": 2})],
        );
        assert_eq!(patched, json!({"done": 2}).as_object().cloned());
        assert_eq!(
            apply_patch(&content, &[json!({"op": "remove", "path": "/missing"})]),
            None
        );
        assert_eq!(apply_patch(&content, &[json!("not an operation")]), None);
    }
}

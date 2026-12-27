//! Every sentence a model (or a person, for the retry question) is told (runtime.md "모델이 듣는
//! 말"; permissions.md "모델이 듣는 말"). English, because the instructions the framework adds are
//! in English; an application writes its own instructions and questions in its own language.
//!
//! Only [`PERMISSION_NOT_CHECKED`] is public: a gate written outside the engine that cannot judge
//! returns `PermissionDecision::deny(PERMISSION_NOT_CHECKED)`.

use stonetread_core::{ErrorCode, QuestionId, ThreadId};
use time::UtcDateTime;

// ---- 6.1 The ones the design names ----

/// Parallel tasks can publish replies in any order. The name is already
/// visible on the linked question in this model's conversation window.
pub(crate) fn reply_to(name: &str) -> String {
    format!("(reply to [{name}]) ")
}

/// A completed tool call whose return value could not be encoded for the model.
#[must_use]
pub fn result_unreadable(reason: &str) -> String {
    let end = reason
        .char_indices()
        .nth(512)
        .map_or(reason.len(), |(i, _)| i);
    format!(
        "The tool completed, but its result could not be read: {}",
        &reason[..end]
    )
}

/// A gate refused (runtime.md "gate가 거절했을 때").
pub(crate) fn gate_refused(reason: &str) -> String {
    format!(
        "Not allowed: {reason}. A rule refused this call; no person decided it. Do not try to do the same thing in another way."
    )
}

/// A person refused (runtime.md "사람이 거절했을 때"). A different sentence from the gate's.
pub(crate) fn person_rejected(reason: &str) -> String {
    if reason.trim().is_empty() {
        "A person declined this call. Do not try to do the same thing again unless that person asks for it again.".into()
    } else {
        format!(
            "A person declined this call: {reason}. Do not try to do the same thing again unless that person asks for it again."
        )
    }
}

/// A gate's input expired (main session's ruling: like an expired approval).
pub(crate) const INPUT_EXPIRED: &str =
    "Not run: the input this call asked for was not given before it expired.";

/// An approval expired (permissions.md "승인이 만료됐을 때").
pub(crate) const APPROVAL_EXPIRED: &str =
    "Not run: the approval this call needed expired before anyone answered.";

/// The result is unknown (permissions.md "결과를 모를 때").
pub(crate) const RESULT_UNKNOWN: &str = "The result of this call is unknown: it was started, but no result came back. It may or may not have taken effect.";

pub(crate) const OBSERVATION_EXPIRED: &str =
    "The verification deadline passed. The original result is unknown. Do not repeat the action.";

pub(crate) fn observation_declined(reason: &str) -> String {
    let mut message = String::from(
        "A person stopped waiting for verification. The original result is unknown. Do not repeat the action.",
    );
    if !reason.trim().is_empty() {
        message.push(' ');
        message.push_str(reason);
    }
    message
}

/// A fixed sentence about a call whose result is unknown, followed by what the tool said when it
/// could not tell whether its work happened (`ToolError::unknown`). Nothing is
/// added when it said nothing.
pub(crate) fn tool_said(sentence: &str, said: Option<&str>) -> String {
    match said.map(str::trim).filter(|said| !said.is_empty()) {
        Some(said) => format!("{sentence} The tool said: {said}"),
        None => sentence.to_owned(),
    }
}

/// The result is unknown, and a person chose not to run it again, with their reason when they
/// gave one.
pub(crate) fn unknown_not_run_again(reason: &str) -> String {
    if reason.trim().is_empty() {
        "The result of this call is unknown: it was started, but no result came back. A person chose not to run it again, so it was not run again.".into()
    } else {
        format!(
            "The result of this call is unknown: it was started, but no result came back. A person chose not to run it again: {reason}."
        )
    }
}

/// The result is unknown, and nobody answered whether to run it again.
pub(crate) const RESULT_UNKNOWN_NOBODY_ANSWERED: &str = "The result of this call is unknown: it was started, but no result came back. Nobody answered whether to run it again, so it was not run again.";

/// An approved call that never ran because the run that was to carry it out failed before it
/// started; `code` is that run's error code.
pub(crate) fn approved_not_run(code: stonetread_core::ErrorCode) -> String {
    format!(
        "Not run: this call was approved, but the run that was to carry it out failed before \
         it started ({code}). Ask again if it is still wanted."
    )
}

/// Explains why a call stays `unknown` after the checks refuse to run it again.
/// `sent` for a toolset's call, else "started".
pub(crate) fn unknown_not_again(sent: bool, why: &str) -> String {
    let (did, again) = if sent {
        ("sent", "sent")
    } else {
        ("started", "run")
    };
    format!(
        "The result of this call is unknown: an earlier attempt was {did}, but no result came \
         back. It was not {again} again because {why}."
    )
}

pub(crate) const RESULT_UNKNOWN_GRANT_GONE: &str = "The result of this call is unknown: it was started once, but no result came back. It was not started again because the remembered approval that allowed it no longer holds.";
/// The result is unknown after the one retry.
pub(crate) const RESULT_UNKNOWN_AFTER_RETRY: &str = "The result of this call is unknown: it was started twice and no result came back either time. It may or may not have taken effect.";

/// The line in the instructions when the request has a message the framework prefixed with its
/// writer's name in brackets.
pub(crate) const NAME_PREFIX_LINE: &str = "The name in brackets at the start of a message from a person or another agent, such as \"[Alice] \", was added by the system to show who wrote it; do not write such a name at the start of your own replies.";

/// The line at the end of the instructions (runtime.md "묻는 것은 시스템이다").
pub(crate) const APPROVAL_LINE: &str = "Some of your tools need a person's approval. When you need one of them, call it: the system asks the person and tells you the answer. Do not ask for permission in your reply first, or the person has to answer twice.";

// ---- 6.2 Results the framework writes for a call ----

/// The reason a gate that failed refuses with; the engine wraps it in the gate's refusal. A
/// gate written outside the engine that cannot judge (the Python binding's wrapper of a gate
/// that raised) returns `PermissionDecision::deny(PERMISSION_NOT_CHECKED)`.
pub const PERMISSION_NOT_CHECKED: &str = "the permission for this call could not be checked";

/// The reason the application's gate cannot ask for a client or framework tool.
pub(crate) const CANNOT_ASK: &str = "approval cannot be asked for this tool";

pub(crate) fn no_such_tool(name: &str) -> String {
    format!("There is no tool named `{name}`.")
}

pub(crate) fn invalid_arguments(error: &str) -> String {
    format!(
        "The arguments are not valid JSON ({error}). Call the tool again with valid JSON arguments."
    )
}

pub(crate) fn tool_error(message: &str) -> String {
    format!("Error: {message}")
}

pub(crate) const TOOL_CRASHED: &str =
    "Error: the tool failed unexpectedly, and it is not known whether it had any effect.";

pub(crate) const TOOL_GONE: &str = "Not run: this tool is no longer available.";

pub(crate) const TOOL_CHANGED: &str = "Not run: this tool changed after the call was approved.";

/// A toolset's failure, with its code first (skills-and-toolsets.md "규칙").
pub(crate) fn toolset_error(code: ErrorCode, message: &str) -> String {
    format!("Error ({}): {message}", code.as_str())
}

/// `TOOLSET_UNAVAILABLE`'s message.
pub(crate) const TOOLSET_UNAVAILABLE: &str =
    "the tool server could not be reached, so the call was not sent";

/// `TOOLSET_TOOL_CHANGED`'s message from the re-check.
pub(crate) const TOOLSET_TOOL_CHANGED_SINCE_APPROVAL: &str =
    "this tool changed or is gone since the call was approved, so the call was not sent";

/// `TOOLSET_ACCOUNT_CHANGED`'s message.
pub(crate) const TOOLSET_ACCOUNT_CHANGED: &str =
    "the account changed since the call was approved, so the call was not sent";

pub(crate) fn asked(question_id: &QuestionId) -> String {
    format!(
        "Asked (question {question_id}). If the person answers, the answer comes later as a message; go on with what you can do without it."
    )
}

pub(crate) fn declined_to_answer(reason: &str) -> String {
    if reason.trim().is_empty() {
        "The person declined to answer.".into()
    } else {
        format!("The person declined to answer: {reason}.")
    }
}

pub(crate) const NOBODY_ANSWERED: &str =
    "No answer: nobody answered the question before it expired.";

pub(crate) const CLIENT_DID_NOT_ANSWER: &str = "No result: the person's screen sent no result in time, and it is not known whether it ran the call.";

// ---- 6.3 The stand-in result for a call without one ----

pub(crate) const NO_RESULT: &str =
    "No result: this call started, and it is not known whether it finished.";
pub(crate) const NOT_RUN_STOPPED: &str = "Not run: the work was stopped before this call ran.";
pub(crate) const NOT_RUN: &str = "Not run: this call did not run.";
pub(crate) const NOT_RUN_APPROVED: &str =
    "Not run: this call was approved, but it has not been run.";
pub(crate) const APPROVAL_WITHDRAWN: &str = "The application withdrew this approval after a policy change. The call did not run. Do not retry it.";
pub(crate) const CLIENT_WAITING: &str = "No result yet: the person's screen has not sent one.";
pub(crate) const CLIENT_STOPPED: &str = "No result: the work was stopped before the person's screen sent a result, and it is not known whether it ran the call.";

// ---- 6.4 Compaction ----

/// The system text of the compaction request (carried over from the trial's SUMMARIZE).
pub(crate) const SUMMARIZE: &str = "Summarize the conversation below so that the work can go on from the summary alone. Keep what was asked and decided, facts, numbers and names, what was done with which tools and what came back, and what is still open. Write in the language of the conversation. Add nothing that is not in it.";

pub(crate) const COMPACTION_PREFIX: &str = "The conversation before this point, summarized:\n";

pub(crate) fn skills_read(names: &[&str]) -> String {
    format!(
        "Skills read before this point: {}. Read one again with read_skill if you need it.",
        names.join(", ")
    )
}

// ---- 6.5 Skills ----

pub(crate) const SKILLS_HEADER: &str = "Skills you can use in this run:";

pub(crate) const SKILL_TOOLS: &str = "An inactive skill can enable tools missing from this list. If the task needs one, call read_skill for the matching skill now, before reporting that the tool is unavailable. After a successful read, check the updated tools and complete the task.";

pub(crate) const SKILLS_RULES: &str = "Use active skills directly. For an inactive skill, call read_skill first even if a previous request read or approved it. Respect a refusal. Follow your instructions above first. Scripts in a skill cannot be run: read them and follow them yourself.";

pub(crate) fn skill_not_found(name: &str, available: &[&str]) -> String {
    format!(
        "There is no skill named `{name}`. The skills you can read are: {}.",
        available.join(", ")
    )
}

pub(crate) fn skill_file_not_found(name: &str, path: &str) -> String {
    format!("The skill `{name}` has no file `{path}`.")
}

pub(crate) const STOP_LOOKING: &str = "Not found again. Do not look for other names or paths; tell the person what you could not find.";

// ---- 6.6 What the framework passes on ----

/// Before a hidden message (memory.md: "프레임워크가 전하는 것이라고 표시한 user 역할의 메시지").
pub(crate) const HIDDEN_PREFIX: &str =
    "[Passed on by the framework; not a message from anyone in this conversation]\n";

/// `RecentRuns`' message for one run summary.
pub(crate) fn recent_run(
    thread: &ThreadId,
    finished_at: UtcDateTime,
    request: &str,
    response: &str,
) -> String {
    format!(
        "Work finished in another thread ({thread}, {} UTC):\nRequest: {request}\nResponse: {response}",
        finished_at
            .format(time::macros::format_description!(
                "[year]-[month]-[day] [hour]:[minute]"
            ))
            .expect("formatting a UTC timestamp as text")
    )
}

pub(crate) fn answering(question: &str) -> String {
    format!("(answering \"{question}\") ")
}

pub(crate) const CONTINUE: &str = "Continue.";

// ---- 6.7 Shown to a person ----

/// The retry question's message (runtime.md "결과를 모르는 도구 호출"), with what the tool said
/// when it could not tell.
pub(crate) fn retry_question(tool: &str, said: Option<&str>) -> String {
    tool_said(
        &format!(
            "The result of {tool} is unknown: it was started, but no result came back, so it may or may not have taken effect. Run it again?"
        ),
        said,
    )
}

/// The result of a tool that said it stopped with a message.
pub(crate) fn tool_stopped(message: &str) -> String {
    format!("Stopped: {message}")
}

/// The tool error a tool gets when it asks a question after the run was stopped.
pub(crate) const STOPPED_NO_QUESTION: &str = "the run was stopped, so no question can be asked";

// ---- 6.8 Sub-agents (subagents.md) ----

/// The `delegate_task` tool's description, before the list of the agents it may name.
pub(crate) fn delegate_description(can_ask: bool) -> String {
    let approval = if can_ask {
        "when you have the tool yourself and the work needs a person's approval"
    } else {
        "when the work needs a person's approval"
    };
    format!(
        "Hand one self-contained task to another agent and get its final answer back as this call's result. The agent may receive only `task`, so include the facts, file names and requirements it needs. Tasks that do not depend on each other can be handed out at once: call this tool several times in one response and they run side by side. Do it yourself when the very next step depends on the answer at once, and {approval}. The agents you can hand a task to:"
    )
}

/// One line of the `delegate_task` tool's list.
pub(crate) fn delegate_line(agent: &str, description: &str) -> String {
    format!("- {agent}: {description}")
}

/// The line every sub-agent's instructions end with.
pub(crate) const SUBAGENT_LINE: &str = "You are doing a task that another agent gave you. Your final answer goes back to that agent as a tool result and may be visible to the user. Include the information the agent needs and omit private details.";

/// Before the parent's conversation copied into a sub-agent's input (`SubagentContext::Conversation`).
pub(crate) const SUBAGENT_BACKGROUND_PREFIX: &str = "The conversation this task comes from, copied for background. It is not addressed to you; your task is the message after it.\n\n";

/// A `delegate_task` call past `max_subagents_per_step`.
pub(crate) fn too_many_subagents(most: usize) -> String {
    format!("Not run: at most {most} sub-agents can be started in one step.")
}

/// A `delegate_task` call that names no registered sub-agent.
pub(crate) fn unknown_subagent(agent: &str, known: &[&str]) -> String {
    format!(
        "Not run: there is no sub-agent named `{agent}`. The agents you can hand a task to are: {}.",
        known.join(", ")
    )
}

/// A `delegate_task` call without a task.
pub(crate) const EMPTY_TASK: &str =
    "Not run: `task` is empty. Write the whole task for the other agent in it.";

/// A sub-agent's call that a gate wants a person to approve or answer.
pub(crate) const SUBAGENT_CANNOT_ASK: &str = "Not run: this call needs a person's approval, and a sub-agent cannot ask for one. Report this to the agent that gave you the task.";

/// The tool error a sub-agent's tool gets when it posts a question.
pub(crate) const SUBAGENT_NO_QUESTION: &str =
    "a sub-agent cannot ask a person, so no question can be posted";

/// A sub-agent that ended with an empty answer.
pub(crate) const SUBAGENT_NO_ANSWER: &str = "The sub-agent finished without an answer.";

/// A sub-agent that failed, with its error.
pub(crate) fn subagent_failed(code: ErrorCode, message: &str) -> String {
    format!("The sub-agent failed ({}): {message}", code.as_str())
}

/// A sub-agent whose run could not be admitted (subagents.md "접수하지 못할 때").
pub(crate) fn subagent_not_started(reason: &str) -> String {
    format!("The sub-agent could not be started: {reason}")
}

/// A sub-agent that was stopped.
pub(crate) const SUBAGENT_STOPPED: &str = "The sub-agent was stopped before it finished.";

/// A sub-agent whose question expired.
pub(crate) const SUBAGENT_EXPIRED: &str = "The sub-agent did not finish in time.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rejection_without_a_reason_says_so_without_a_colon() {
        assert!(!person_rejected("").contains(':'));
        assert!(person_rejected("too much").contains(": too much."));
        assert_eq!(declined_to_answer(""), "The person declined to answer.");
    }

    #[test]
    fn a_gate_refusal_and_a_persons_rejection_are_different_sentences() {
        assert_ne!(gate_refused("x"), person_rejected("x"));
        assert!(gate_refused("x").starts_with("Not allowed: x."));
    }
}

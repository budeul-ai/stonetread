//! `ContextBuilder`: a thread's record as one agent sees it, turned into a model request
//! (runtime.md "context"; mid-run-input.md "규칙 하나"; memory.md; examples/multi-agent.md).

use std::collections::HashMap;

use stonetread_core::{
    AgentKey, AgentSnapshot, Answer, AnswerKind, ChatMessage, CompactionRecord, Message,
    ModelParams, ModelRequest, QuestionId, QuestionRecord, Role, RunsOn, StoredMessage, ToolCallId,
    ToolCallRecord, ToolCallRequest, ToolCallStatus, ToolSpec,
};

use crate::sentences::{
    APPROVAL_LINE, CLIENT_DID_NOT_ANSWER, CLIENT_STOPPED, CLIENT_WAITING, COMPACTION_PREFIX,
    CONTINUE, HIDDEN_PREFIX, NO_RESULT, NOT_RUN, NOT_RUN_APPROVED, NOT_RUN_EXPIRED,
    NOT_RUN_STOPPED, RESULT_UNKNOWN, RESULT_UNKNOWN_AFTER_RETRY, RESULT_UNKNOWN_NOBODY_ANSWERED,
    RESULT_UNKNOWN_NOT_RUN_AGAIN, SKILLS_HEADER, SKILLS_RULES, answering, person_rejected,
};

/// What a request is built from, read after `begin_step` fixed the boundary.
pub(crate) struct ContextInput<'a> {
    pub(crate) snapshot: &'a AgentSnapshot,
    pub(crate) agent: &'a AgentKey,
    pub(crate) compaction: Option<&'a CompactionRecord>,
    /// The messages the agent may read now, in order: after the latest compaction, up to the
    /// boundary, and the run's own.
    pub(crate) messages: &'a [StoredMessage],
    /// The newest person message the run answers, when the compaction covers it: sent as
    /// written right after the summary (review L4, question 3; 7A.95).
    pub(crate) kept: Option<&'a StoredMessage>,
    /// Tool messages by seq, wherever they are in the thread (a call's result is read with its
    /// call).
    pub(crate) results: &'a HashMap<u64, StoredMessage>,
    /// The tool calls the messages made.
    pub(crate) calls: &'a HashMap<ToolCallId, ToolCallRecord>,
    /// The questions answer messages name, and the retry questions of `unknown` calls.
    pub(crate) questions: &'a HashMap<QuestionId, QuestionRecord>,
    /// The tools offered, in order.
    pub(crate) tools: Vec<ToolSpec>,
    pub(crate) approval_line: bool,
    pub(crate) model: &'a str,
    pub(crate) params: ModelParams,
}

/// The model request of one step.
pub(crate) fn build_request(input: &ContextInput<'_>) -> ModelRequest {
    let mut messages = vec![ChatMessage::system(system_text(input))];
    if let Some(compaction) = input.compaction {
        messages.push(ChatMessage::user(format!(
            "{COMPACTION_PREFIX}{}",
            compaction.summary
        )));
        if let Some(kept) = input.kept {
            messages.push(ChatMessage::user(format!(
                "[{}] {}{}",
                name_of(&kept.message),
                answering_prefix(input, kept),
                kept.message.content
            )));
        }
    }
    for stored in input.messages {
        let message = &stored.message;
        if !message.is_read_by(input.agent) {
            continue;
        }
        if !message.visible {
            // Hidden messages for this agent (memory.md).
            messages.push(ChatMessage::user(format!(
                "{HIDDEN_PREFIX}{}",
                message.content
            )));
            continue;
        }
        let own = message
            .author
            .as_ref()
            .is_some_and(|author| author.id() == input.agent.as_str());
        match message.role {
            // A tool message belongs to its call: placed by its block, or left out.
            Role::Tool | Role::Reasoning | Role::Activity => {}
            // An answer with no content and no calls says nothing (review question 5, 7A.112).
            Role::Assistant
                if own && message.content.is_empty() && message.tool_calls.is_empty() => {}
            Role::Assistant if own => {
                messages.push(ChatMessage::Assistant {
                    content: message.content.clone(),
                    tool_calls: message
                        .tool_calls
                        .iter()
                        .map(|call| ToolCallRequest {
                            id: call.id.to_string(),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                        })
                        .collect(),
                });
                // The block: one result per call, right after it, in call order (runtime.md:
                // "결과는 바로 뒤에 오고, 사이에 저장된 것은 덩어리 뒤로 옮기며").
                for call in &message.tool_calls {
                    messages.push(ChatMessage::tool(
                        call.id.to_string(),
                        result_of(input, &call.id),
                    ));
                }
            }
            Role::Assistant => {
                if !message.content.is_empty() {
                    messages.push(ChatMessage::user(format!(
                        "[{}] {}",
                        name_of(message),
                        message.content
                    )));
                }
            }
            Role::User => messages.push(ChatMessage::user(format!(
                "[{}] {}{}",
                name_of(message),
                answering_prefix(input, stored),
                message.content
            ))),
            Role::System | Role::Developer => {
                messages.push(ChatMessage::user(message.content.clone()));
            }
        }
    }
    // A request never ends on the agent's own answer (carried over from the trial, 7A.19).
    if matches!(messages.last(), Some(ChatMessage::Assistant { tool_calls, .. }) if tool_calls.is_empty())
    {
        messages.push(ChatMessage::user(CONTINUE));
    }
    ModelRequest {
        model: input.model.to_owned(),
        messages,
        tools: input.tools.clone(),
        params: input.params.clone(),
    }
}

/// The system message: the layers, preloaded and picked skills, the skill list, the approval
/// line (brief 2.4 rule 1).
fn system_text(input: &ContextInput<'_>) -> String {
    let snapshot = input.snapshot;
    let mut parts: Vec<String> = snapshot
        .instructions
        .iter()
        .map(|layer| format!("[{}]\n{}", layer.source, layer.text))
        .collect();
    let description = |name: &str| {
        snapshot
            .skills
            .iter()
            .find(|skill| skill.name == name)
            .map_or("", |skill| skill.description.as_str())
    };
    for body in snapshot
        .preloaded_skill_bodies
        .iter()
        .chain(&snapshot.picked_skill_bodies)
    {
        parts.push(format!(
            "[{}] {}\n{}",
            body.source,
            description(&body.source),
            body.text
        ));
    }
    let mut listed: Vec<_> = snapshot
        .skills
        .iter()
        .filter(|skill| !skill.preloaded)
        .collect();
    if !listed.is_empty() {
        listed.sort_by(|a, b| a.name.cmp(&b.name));
        let mut list = vec![SKILLS_HEADER.to_owned()];
        list.extend(
            listed
                .iter()
                .map(|skill| format!("- {}: {}", skill.name, skill.description)),
        );
        list.push(SKILLS_RULES.to_owned());
        parts.push(list.join("\n"));
    }
    if input.approval_line {
        parts.push(APPROVAL_LINE.to_owned());
    }
    parts.join("\n\n")
}

fn name_of(message: &Message) -> String {
    message.author.as_ref().map_or_else(
        || "someone".to_owned(),
        |author| author.display_name().unwrap_or(author.id()).to_owned(),
    )
}

/// `(answering "..") ` for the message that answered a question (runtime.md: "앞에 어느 질문의
/// 답인지가 붙는다").
fn answering_prefix(input: &ContextInput<'_>, stored: &StoredMessage) -> String {
    stored
        .message
        .question_id
        .as_ref()
        .and_then(|id| input.questions.get(id))
        .filter(|question| question.answer_message_seq == Some(stored.seq))
        .map_or_else(String::new, |question| answering(&question.body.message))
}

/// The call's stored result, or the stand-in of brief 6.3.
fn result_of(input: &ContextInput<'_>, call: &ToolCallId) -> String {
    let Some(record) = input.calls.get(call) else {
        return NOT_RUN.to_owned();
    };
    if let Some(result) = record.result_seq.and_then(|seq| input.results.get(&seq)) {
        return result.message.content.clone();
    }
    stand_in(record, input.questions)
}

/// What the model reads for a call without a result (brief 6.3; 7A.61, 7A.63): the first row
/// that fits, by the kind of call, whether it had started, then its status.
pub(crate) fn stand_in(
    call: &ToolCallRecord,
    questions: &HashMap<QuestionId, QuestionRecord>,
) -> String {
    if call.runs_on == RunsOn::Client {
        return match call.status {
            ToolCallStatus::AwaitingClient => CLIENT_WAITING,
            ToolCallStatus::Cancelled => CLIENT_STOPPED,
            _ => CLIENT_DID_NOT_ANSWER,
        }
        .to_owned();
    }
    if call.started_at.is_some() {
        return match call.status {
            ToolCallStatus::Unknown if call.retries >= 1 => RESULT_UNKNOWN_AFTER_RETRY,
            ToolCallStatus::Unknown if retry_declined(call, questions) => {
                RESULT_UNKNOWN_NOT_RUN_AGAIN
            }
            ToolCallStatus::Unknown => RESULT_UNKNOWN,
            ToolCallStatus::Expired => RESULT_UNKNOWN_NOBODY_ANSWERED,
            _ => NO_RESULT,
        }
        .to_owned();
    }
    match call.status {
        ToolCallStatus::Cancelled => NOT_RUN_STOPPED.to_owned(),
        ToolCallStatus::Rejected => person_rejected(call.error.as_deref().unwrap_or_default()),
        ToolCallStatus::Expired => NOT_RUN_EXPIRED.to_owned(),
        ToolCallStatus::Approved => NOT_RUN_APPROVED.to_owned(),
        _ => NOT_RUN.to_owned(),
    }
}

/// Whether the call's retry question was answered with a refusal.
fn retry_declined(call: &ToolCallRecord, questions: &HashMap<QuestionId, QuestionRecord>) -> bool {
    let id = QuestionId::retry_of(&call.tool_call_id);
    questions
        .get(&id)
        .and_then(|question| question.answer.clone())
        .and_then(|stored| Answer::from_stored(id, stored).ok())
        .is_some_and(|answer| matches!(answer.kind, AnswerKind::Reject { .. }))
}

/// The token count of a request (brief 2.5; 7A.21): a third of the UTF-8 bytes, rounded up, per
/// message, call and tool spec, with fixed overheads.
pub(crate) fn token_count(request: &ModelRequest) -> u64 {
    let third = |bytes: usize| u64::try_from(bytes.div_ceil(3)).unwrap_or(u64::MAX);
    let mut count = 3u64;
    for message in &request.messages {
        count += 4 + third(message.text().len());
        if let ChatMessage::Assistant { tool_calls, .. } = message {
            for call in tool_calls {
                count += 3 + third(call.name.len() + call.arguments.len());
            }
        }
    }
    for tool in &request.tools {
        let spec = serde_json::to_string(tool).unwrap_or_default();
        count += third(spec.len());
    }
    count
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use stonetread_core::{AllowedBy, QuestionBody, QuestionKind, QuestionStatus};

    use super::*;

    fn call(runs_on: RunsOn, status: ToolCallStatus, started: bool, retries: u8) -> ToolCallRecord {
        ToolCallRecord {
            thread_id: "t".into(),
            tool_call_id: "c".into(),
            run_id: "r".into(),
            message_seq: 1,
            ordinal: 0,
            name: "send".into(),
            arguments: "{}".into(),
            runs_on,
            account: None,
            status,
            retries,
            allowed_by: Some(AllowedBy::Gate),
            grant_id: None,
            result_seq: None,
            error: None,
            created_at: Utc::now(),
            started_at: started.then(Utc::now),
            finished_at: None,
        }
    }

    fn retry_answered(reject: bool) -> HashMap<QuestionId, QuestionRecord> {
        let id = QuestionId::retry_of(&"c".into());
        let answer = if reject {
            Answer::reject(id.clone())
        } else {
            Answer::approve(id.clone())
        };
        let record = QuestionRecord {
            thread_id: "t".into(),
            question_id: id.clone(),
            run_id: "r2".into(),
            agent: "a".into(),
            kind: QuestionKind::Retry,
            blocking: true,
            gates_call: true,
            tool_call_id: Some("c".into()),
            body: QuestionBody::default(),
            status: QuestionStatus::Answered,
            answer: Some(answer.to_stored()),
            answered_by: None,
            answered_at: None,
            answer_message_seq: None,
            read_by: None,
            expires_at: None,
            created_at: Utc::now(),
        };
        HashMap::from([(id, record)])
    }

    #[test]
    fn every_row_of_the_stand_in_table_in_order() {
        use RunsOn::{Client, Server};
        use ToolCallStatus::{
            Approved, AwaitingApproval, AwaitingClient, Cancelled, Expired, Pending, Rejected,
            Running, Unknown,
        };
        let none = HashMap::new();
        let declined = retry_answered(true);
        let mut rejected_with_reason = call(Server, Rejected, false, 0);
        rejected_with_reason.error = Some("too much".into());
        let cases: Vec<(ToolCallRecord, &HashMap<QuestionId, QuestionRecord>, String)> = vec![
            (
                call(Client, AwaitingClient, false, 0),
                &none,
                CLIENT_WAITING.into(),
            ),
            (
                call(Client, Cancelled, false, 0),
                &none,
                CLIENT_STOPPED.into(),
            ),
            (
                call(Client, Expired, false, 0),
                &none,
                CLIENT_DID_NOT_ANSWER.into(),
            ),
            (
                call(Server, Unknown, true, 1),
                &none,
                RESULT_UNKNOWN_AFTER_RETRY.into(),
            ),
            (
                call(Server, Unknown, true, 0),
                &declined,
                RESULT_UNKNOWN_NOT_RUN_AGAIN.into(),
            ),
            (call(Server, Unknown, true, 0), &none, RESULT_UNKNOWN.into()),
            (
                call(Server, Expired, true, 0),
                &none,
                RESULT_UNKNOWN_NOBODY_ANSWERED.into(),
            ),
            (call(Server, Running, true, 0), &none, NO_RESULT.into()),
            (call(Server, Cancelled, true, 0), &none, NO_RESULT.into()),
            (
                call(Server, Cancelled, false, 0),
                &none,
                NOT_RUN_STOPPED.into(),
            ),
            (rejected_with_reason, &none, person_rejected("too much")),
            (call(Server, Rejected, false, 0), &none, person_rejected("")),
            (
                call(Server, Expired, false, 0),
                &none,
                NOT_RUN_EXPIRED.into(),
            ),
            (
                call(Server, Approved, false, 0),
                &none,
                NOT_RUN_APPROVED.into(),
            ),
            (call(Server, Pending, false, 0), &none, NOT_RUN.into()),
            (
                call(Server, AwaitingApproval, false, 0),
                &none,
                NOT_RUN.into(),
            ),
        ];
        for (record, questions, expected) in cases {
            assert_eq!(
                stand_in(&record, questions),
                expected,
                "{:?} {:?}",
                record.runs_on,
                record.status
            );
        }
        // An approved retry is not a refusal.
        assert_eq!(
            stand_in(&call(Server, Unknown, true, 0), &retry_answered(false)),
            RESULT_UNKNOWN
        );
    }

    #[test]
    fn the_token_count_is_a_third_of_the_bytes_plus_overheads() {
        let request = ModelRequest {
            model: "m".into(),
            messages: vec![
                ChatMessage::system("abcdef"),
                ChatMessage::Assistant {
                    content: "가".into(),
                    tool_calls: vec![ToolCallRequest {
                        id: "c".into(),
                        name: "ab".into(),
                        arguments: "{}".into(),
                    }],
                },
            ],
            tools: vec![ToolSpec::new("t", "d", serde_json::json!({}))],
            params: ModelParams::default(),
        };
        let spec = serde_json::to_string(&request.tools[0]).unwrap().len();
        // 3 + (4 + 2) + (4 + 1 + 3 + 2) + ceil(spec / 3)
        assert_eq!(
            token_count(&request),
            19 + u64::try_from(spec.div_ceil(3)).unwrap()
        );
    }
}

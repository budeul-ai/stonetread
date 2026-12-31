//! `ContextBuilder`: a thread's record as one agent sees it, turned into a model request
//! (runtime.md "context"; scheduling.md "모델이 읽은 범위"; memory.md; examples/multi-agent.md).

use std::collections::HashMap;

use stonetread_core::{
    AgentKey, AgentSnapshot, ChatMessage, CompactionRecord, FrameworkMessage, Message, ModelParams,
    ModelRequest, QuestionId, QuestionRecord, Role, StoredMessage, ToolCallId, ToolCallRecord,
    ToolCallRequest, ToolSpec,
};

use crate::sentences::{
    APPROVAL_LINE, COMPACTION_PREFIX, CONTINUE, HIDDEN_PREFIX, NAME_PREFIX_LINE, NOT_RUN,
    SKILL_TOOLS, SKILLS_HEADER, SKILLS_RULES, SUBAGENT_LINE, answering,
};

/// What a request is built from, read after `begin_step` fixed the boundary.
pub(crate) struct ContextInput<'a> {
    pub(crate) snapshot: &'a AgentSnapshot,
    pub(crate) agent: &'a AgentKey,
    pub(crate) run_id: &'a stonetread_core::RunId,
    pub(crate) compaction: Option<&'a CompactionRecord>,
    /// Messages in model order, including the input restored across a summary.
    pub(crate) file_inputs: &'a [u64],
    pub(crate) messages: &'a [&'a StoredMessage],
    /// Tool messages by seq, wherever they are in the thread (a call's result is read with its
    /// call).
    pub(crate) results: &'a HashMap<u64, StoredMessage>,
    /// The tool calls the messages made.
    pub(crate) calls: &'a HashMap<ToolCallId, ToolCallRecord>,
    /// The questions answer messages name, and the retry questions of `unknown` calls.
    pub(crate) questions: &'a HashMap<QuestionId, QuestionRecord>,
    /// The tools offered, in order.
    pub(crate) tools: Vec<ToolSpec>,
    pub(crate) table: &'a crate::assemble::ToolTable,
    /// A sub-agent's run: its instructions end with the line that says whom it answers.
    pub(crate) subagent: bool,
    pub(crate) can_ask: bool,
    pub(crate) model: &'a str,
    pub(crate) params: ModelParams,
}

/// The model request of one step, with the marks it put on others' messages: each "[name] "
/// once, which the agent's own text must not begin with (D32, D34).
pub(crate) fn build_request(
    input: &ContextInput<'_>,
    positions: &mut std::collections::BTreeMap<stonetread_core::MessageId, usize>,
) -> (ModelRequest, Vec<String>, crate::files::Parts) {
    positions.clear();
    let mut parts = crate::files::Parts::new();
    // The system message goes first; it is written last, once it is known whether any message
    // carries a name in brackets (D32).
    let mut messages = vec![ChatMessage::system(String::new())];
    let mut marks: Vec<String> = Vec::new();
    let mut mark = |message: &Message| {
        let mark = format!("[{}] ", name_of(message));
        if !marks.contains(&mark) {
            marks.push(mark.clone());
        }
        mark
    };
    if let Some(compaction) = input.compaction {
        messages.push(framework_message(
            FrameworkMessage::CompactionSummary,
            format!("{COMPACTION_PREFIX}{}", compaction.summary),
        ));
    }
    // The question kept verbatim after a summary is a real user turn too.
    // Resolve links only to preceding questions actually sent to this model.
    let mut questions = HashMap::new();
    let linked = input
        .messages
        .iter()
        .any(|m| m.role == Role::Assistant && m.metadata.contains_key("replyTo"));
    for &stored in input.messages {
        let message = &stored.message;
        if !message.is_read_by(input.agent) {
            continue;
        }
        if !message.visible {
            // A private result still belongs only to its original tool block.
            // Replaying it as an extra user message would also expose it after
            // filtering out the call or compacting that part of the history.
            if message.role == Role::Tool && message.tool_call_id.is_some() {
                continue;
            }
            // Hidden messages for this agent (memory.md).
            messages.push(framework_message(
                FrameworkMessage::HiddenMessage,
                format!("{HIDDEN_PREFIX}{}", message.content),
            ));
            continue;
        }
        let own = message
            .author
            .as_ref()
            .is_some_and(|author| author.id() == input.agent.as_str());
        match message.role {
            // A tool message belongs to its call: placed by its block, or left out.
            Role::Tool | Role::Reasoning | Role::Activity => {}
            Role::Assistant => {
                let mut text = message.content.clone();
                if message.tool_calls.is_empty()
                    && !text.is_empty()
                    && let Some(id) = message.metadata.get("replyTo").and_then(|v| v.as_str())
                    && let Some(&question) = questions.get(id)
                {
                    text.insert_str(0, &crate::sentences::reply_to(&name_of(question)));
                }
                if own {
                    append_assistant(input, message, text, &mut messages);
                } else if !text.is_empty() {
                    messages.push(ChatMessage::user(format!("{}{}", mark(message), text)));
                }
            }
            Role::User => {
                if message.is_public_task_text() {
                    positions.insert(message.id.clone(), messages.len());
                }
                if linked && !message.incomplete {
                    questions.insert(message.id.as_str(), message);
                }
                let prefix = format!("{}{}", mark(message), answering_prefix(input, stored));
                if input.file_inputs.contains(&stored.seq) && message.attachments().next().is_some()
                {
                    let mut ordered = message.parts.clone();
                    if !prefix.is_empty() {
                        ordered.insert(0, stonetread_core::ContentPart::Text(prefix.clone()));
                    }
                    parts.insert(messages.len(), ordered);
                }
                messages.push(ChatMessage::user(format!("{prefix}{}", message.content)));
            }
            Role::System | Role::Developer => {
                messages.push(ChatMessage::user(message.content.clone()));
            }
        }
    }
    // A request never ends on the agent's own answer (carried over from the trial).
    if matches!(messages.last(), Some(ChatMessage::Assistant { tool_calls, .. }) if tool_calls.is_empty())
    {
        messages.push(framework_message(
            FrameworkMessage::Continue,
            CONTINUE.to_owned(),
        ));
    }
    messages[0] = ChatMessage::system(system_text(input, !marks.is_empty()));
    let request = ModelRequest::new(input.model, messages)
        .tools(
            input
                .tools
                .iter()
                .filter(|t| input.table.advertise(t))
                .cloned(),
        )
        .params(input.params.clone());
    (request, marks, parts)
}

/// Reconstructed messages do not carry local group membership. Use the persisted call's
/// execution target and the current step's offers, including when the last group vanished.
/// Keep framework refusals so the model can correct a failed request.
fn append_assistant(
    input: &ContextInput<'_>,
    message: &Message,
    content: String,
    messages: &mut Vec<ChatMessage>,
) {
    let calls = message.tool_calls.iter().filter(|call| {
        let Some(row) = input.calls.get(&call.id) else {
            return false;
        };
        if row.runs_on == stonetread_core::RunsOn::Client {
            return true;
        }
        if row.runs_on == stonetread_core::RunsOn::Toolset {
            // A carrier can write a refusal or an unresolved attempt for a tool
            // it cannot use. Keep that explanation on this turn only. Completed
            // service output must not cross a change of owner or destination.
            let explained_here = matches!(
                row.status,
                stonetread_core::ToolCallStatus::Denied | stonetread_core::ToolCallStatus::Unknown
            ) && row
                .result_seq
                .and_then(|seq| input.results.get(&seq))
                .and_then(|result| result.run_id.as_ref())
                == Some(input.run_id);
            let invalid_here =
                row.started_at.is_none() && !row.has_destination() && &row.run_id == input.run_id;
            return explained_here || invalid_here || row.matches_destination(input.snapshot);
        }
        let bound = input.snapshot.tool_targets.contains_key(&call.name)
            || input.snapshot.tool_connections.contains_key(&call.name);
        // A framework delegation never starts a local server tool. In particular,
        // its failed result can arrive outside the run and must reach the next step.
        if call.name == stonetread_core::DELEGATE_TOOL_NAME && !input.snapshot.subagents.is_empty()
        {
            return true;
        }
        if row.started_at.is_none() && !row.has_destination() {
            // Invalid arguments or an unknown tool fail before a target is recorded.
            // Let the originating run repair them. An approval carrier can also write
            // a later failure, e.g. an agent setup error, which remains in the thread.
            let writer = row
                .result_seq
                .and_then(|seq| input.results.get(&seq))
                .and_then(|result| result.run_id.as_ref());
            if row.status == stonetread_core::ToolCallStatus::Failed
                && writer.is_none_or(|id| id == &row.run_id)
            {
                return &row.run_id == input.run_id;
            }
            // An approval carrier must be able to explain a missing unbound tool.
            if row.status == stonetread_core::ToolCallStatus::Denied
                && !bound
                && writer == Some(input.run_id)
            {
                return true;
            }
        }
        row.matches_destination(input.snapshot)
            && input.tools.iter().any(|tool| tool.name == call.name)
    });
    let tool_calls: Vec<_> = calls
        .clone()
        .map(|call| {
            ToolCallRequest::new(
                call.id.to_string(),
                call.name.clone(),
                call.arguments.clone(),
            )
        })
        .collect();
    if content.is_empty() && tool_calls.is_empty() {
        return;
    }
    messages.push(ChatMessage::Assistant {
        content,
        tool_calls,
    });
    messages.extend(calls.map(|call| result_message(input, &call.id)));
}

/// The system message: the layers, preloaded and picked skills, the skill list, the line about
/// names in brackets when a message has one (`named`), the approval line.
fn system_text(input: &ContextInput<'_>, named: bool) -> String {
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
        .filter(|skill| !skill.preloaded && !input.table.skill_blocked(&skill.name))
        .collect();
    if !listed.is_empty() {
        listed.sort_by(|a, b| a.name.cmp(&b.name));
        let mut list = vec![SKILLS_HEADER.to_owned()];
        let mut hidden_tools = false;
        for skill in listed {
            let state = if input.table.skill_active(&skill.name, u64::MAX) {
                "active"
            } else {
                hidden_tools |= !skill.tools.is_empty() || !skill.toolsets.is_empty();
                "inactive"
            };
            list.push(format!("- [{state}] {}: {}", skill.name, skill.description));
        }
        if hidden_tools {
            list.push(SKILL_TOOLS.to_owned());
        }
        list.push(SKILLS_RULES.to_owned());
        parts.push(list.join("\n"));
    }
    if named {
        parts.push(NAME_PREFIX_LINE.to_owned());
    }
    if input.can_ask && input.table.approval_line() {
        parts.push(APPROVAL_LINE.to_owned());
    }
    if input.subagent {
        parts.push(SUBAGENT_LINE.to_owned());
    }
    parts.join("\n\n")
}

/// The name a message's writer is shown with: the display name, else the id, else "someone".
pub(crate) fn name_of(message: &Message) -> String {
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

/// The call's stored result or a marked stand-in result. A sentence the
/// framework stored as the call's result is its result, and is not marked.
fn result_message(input: &ContextInput<'_>, call: &ToolCallId) -> ChatMessage {
    let stand_in = |content: String| ChatMessage::Tool {
        tool_call_id: call.to_string(),
        content,
        framework: Some(FrameworkMessage::StandInResult),
    };
    let Some(record) = input.calls.get(call) else {
        return stand_in(NOT_RUN.to_owned());
    };
    if let Some(seq) = record.result_seq {
        // The store may already have excluded a result outside the agent's context.
        if let Some(result) = input.results.get(&seq)
            && result.message.is_read_by(input.agent)
        {
            return ChatMessage::tool(call.to_string(), result.message.content.clone());
        }
        return stand_in("The result is outside this agent's context.".into());
    }
    stand_in(crate::carrying::stand_in(record, input.questions))
}

/// A user-role message the framework writes itself, marked as which one (D25). The text is
/// what the model reads, with or without the mark.
pub(crate) fn framework_message(kind: FrameworkMessage, content: String) -> ChatMessage {
    ChatMessage::User {
        content,
        framework: Some(kind),
    }
}

/// Content tokens for each message, call and tool spec, plus fixed framing overheads.
pub(crate) fn token_count(request: &ModelRequest, tokenizer: &crate::TokenCounter) -> u64 {
    let mut count = 3u64;
    for message in &request.messages {
        count += 4 + tokenizer.count(message.text());
        if let ChatMessage::Assistant { tool_calls, .. } = message {
            for call in tool_calls {
                count += 3 + tokenizer.fields([call.name.as_str(), call.arguments.as_str()]);
            }
        }
    }
    for tool in &request.tools {
        let spec = serde_json::to_string(tool).unwrap_or_default();
        count += tokenizer.count(&spec);
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_count_is_a_third_of_the_bytes_plus_overheads() {
        let request = ModelRequest::new(
            "m",
            [
                ChatMessage::system("abcdef"),
                ChatMessage::Assistant {
                    content: "가".into(),
                    tool_calls: vec![ToolCallRequest::new("c", "ab", "{}")],
                },
            ],
        )
        .tools([ToolSpec::builder("t")
            .description("d")
            .parameters(serde_json::json!({}))
            .build()]);
        let spec = serde_json::to_string(&request.tools[0]).unwrap().len();
        // 3 + (4 + 2) + (4 + 1 + 3 + 2) + ceil(spec / 3)
        assert_eq!(
            token_count(&request, &crate::TokenCounter::default()),
            19 + u64::try_from(spec.div_ceil(3)).unwrap()
        );
    }

    /// D25: the mark is not text the model reads, so the token count does not see it.
    #[test]
    fn the_token_count_does_not_see_the_mark() {
        let request = |marked: bool| {
            let mark = |kind| marked.then_some(kind);
            ModelRequest::new(
                "m",
                [
                    ChatMessage::system("abc"),
                    ChatMessage::User {
                        content: "Continue.".into(),
                        framework: mark(FrameworkMessage::Continue),
                    },
                    ChatMessage::User {
                        content: "숨은 것".into(),
                        framework: mark(FrameworkMessage::HiddenMessage),
                    },
                    ChatMessage::Tool {
                        tool_call_id: "c".into(),
                        content: "Not run".into(),
                        framework: mark(FrameworkMessage::StandInResult),
                    },
                ],
            )
        };
        assert_ne!(request(true), request(false));
        let tokenizer = crate::TokenCounter::default();
        assert_eq!(
            token_count(&request(true), &tokenizer),
            token_count(&request(false), &tokenizer)
        );
    }
}

//! Building what a model reads from what a thread holds.
//!
//! The transcript is one record of everything every participant said. A model request is
//! that record seen by one agent: its own messages are the assistant's, everyone else's
//! are the user's with a name in front, what was not meant for it is left out, and the
//! start of a long thread is replaced by a summary.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use stonetread_core::agent::Agent;
use stonetread_core::id::Author;
use stonetread_core::message::{Message, Role};
use stonetread_core::model::{ChatMessage, ToolCallRequest};
use stonetread_core::store::{JournalEntry, JournalKind, StoredMessage};

/// What stands in for a tool call that never got a result, so that a provider which
/// insists on one for every call accepts the request.
const NO_RESULT: &str = "[no result: the call did not finish]";

/// The part of a thread a run works with: a summary of what came before, and the
/// messages after it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Working {
    pub summary: Option<String>,
    pub messages: Vec<StoredMessage>,
}

/// How participants are named to the model.
pub(crate) type Names = HashMap<Author, String>;

fn name_of<'a>(names: &'a Names, author: &'a Author) -> &'a str {
    names.get(author).map_or(author.as_str(), String::as_str)
}

/// Whether a thread has more voices than one person and this agent. Only then is each
/// message labelled with who said it.
fn has_several_voices(agent: &Agent, messages: &[StoredMessage]) -> bool {
    let others: HashSet<&Author> = messages
        .iter()
        .map(|stored| &stored.message)
        .filter(|message| matches!(message.role, Role::User | Role::Assistant))
        .filter_map(|message| message.author.as_ref())
        .filter(|author| **author != agent.author)
        .collect();
    others.len() > 1
}

/// The system prompt: the agent's instructions layer by layer, who it is among several
/// voices, and its scope's memory index.
pub(crate) fn system_prompt(agent: &Agent, memory: Option<&str>, several_voices: bool) -> String {
    let mut prompt = String::new();
    for instruction in &agent.instructions {
        let _ = write!(prompt, "## Instructions ({})\n\n{}\n\n", instruction.source, instruction.text.trim());
    }
    if agent.instructions.len() > 1 {
        prompt.push_str("Where two sets of instructions disagree, the one that comes later applies.\n\n");
    }
    if several_voices {
        let _ = write!(
            prompt,
            "## Conversation\n\nYou are {name}. Several participants share this conversation. \
             Each message from someone else begins with their name in square brackets. \
             Do not begin your own messages that way.\n\n",
            name = agent.name
        );
    }
    if let Some(memory) = memory.map(str::trim).filter(|memory| !memory.is_empty()) {
        let _ = write!(prompt, "## Memory\n\nThe memory index of this project (MEMORY.md):\n\n{memory}\n\n");
    }
    prompt.trim_end().to_owned()
}

fn labelled(message: &Message, names: &Names, label: bool) -> String {
    match (&message.author, label) {
        (Some(author), true) => format!("[{}] {}", name_of(names, author), message.content),
        _ => message.content.clone(),
    }
}

/// The messages of a request, after the system prompt: the thread as `agent` reads it.
pub(crate) fn project(agent: &Agent, working: &Working, names: &Names) -> Vec<ChatMessage> {
    let several_voices = has_several_voices(agent, &working.messages);
    let mut out = Vec::with_capacity(working.messages.len() + 1);
    if let Some(summary) = &working.summary {
        out.push(ChatMessage::user(format!(
            "<summary>\nThe conversation so far, summarized:\n\n{summary}\n</summary>"
        )));
    }
    // The agent's own tool calls that are still waiting for their result.
    let mut waiting: Vec<String> = Vec::new();
    for message in working.messages.iter().map(|stored| &stored.message) {
        if !message.is_read_by(&agent.key) {
            continue;
        }
        if message.role == Role::Tool {
            // A result is kept only where it answers one of this agent's waiting calls.
            let answered = message
                .tool_call_id
                .as_ref()
                .and_then(|id| waiting.iter().position(|call| call == id.as_str()));
            if let Some(position) = answered {
                out.push(ChatMessage::tool(waiting.remove(position), message.content.clone()));
            }
            continue;
        }
        close(&mut out, &mut waiting);
        let own = message.author.as_ref() == Some(&agent.author);
        match message.role {
            Role::Assistant if own => {
                if message.content.is_empty() && message.tool_calls.is_empty() {
                    continue;
                }
                waiting = message.tool_calls.iter().map(|call| call.id.as_str().to_owned()).collect();
                out.push(ChatMessage::Assistant {
                    content: message.content.clone(),
                    tool_calls: message
                        .tool_calls
                        .iter()
                        .map(|call| ToolCallRequest {
                            id: call.id.as_str().to_owned(),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                        })
                        .collect(),
                });
            }
            // What another agent said is context, like what a person said. Its tool
            // calls are its own business.
            Role::Assistant if !message.content.is_empty() => {
                out.push(ChatMessage::user(labelled(message, names, true)));
            }
            Role::User => out.push(ChatMessage::user(labelled(message, names, several_voices))),
            Role::Developer | Role::System => out.push(ChatMessage::user(message.content.clone())),
            Role::Assistant | Role::Reasoning | Role::Activity | Role::Tool => {}
        }
    }
    close(&mut out, &mut waiting);
    // A request has to end on something to answer.
    if matches!(out.last(), Some(ChatMessage::Assistant { .. }) | None) {
        out.push(ChatMessage::user("Continue."));
    }
    out
}

/// Answers the calls still waiting, so no assistant message is left with a call that has
/// no result.
fn close(out: &mut Vec<ChatMessage>, waiting: &mut Vec<String>) {
    for call in waiting.drain(..) {
        out.push(ChatMessage::tool(call, NO_RESULT));
    }
}

/// A rough count of the tokens in a request. Korean runs near one token a character and
/// three bytes a character, English near one token for four bytes; a third of the bytes
/// leans toward counting too many, which is the safe side for deciding when to compact.
pub(crate) fn estimate_tokens(messages: &[ChatMessage]) -> u32 {
    let bytes: usize = messages.iter().map(|message| message.text_len() + 12).sum();
    u32::try_from(bytes / 3).unwrap_or(u32::MAX)
}

/// The text of the last thing a person asked, for a run's digest.
pub(crate) fn last_request(agent: &Agent, messages: &[StoredMessage]) -> Option<String> {
    messages
        .iter()
        .rev()
        .map(|stored| &stored.message)
        .find(|message| message.role == Role::User && message.is_read_by(&agent.key))
        .map(|message| message.content.clone())
}

/// Journal entries as a message for the agent: what it finished elsewhere in the scope
/// since it was last in this thread.
pub(crate) fn journal_delivery(entries: &[JournalEntry]) -> String {
    let mut text = String::from(
        "<context source=\"other-conversations\">\n\
         Since you were last in this conversation, this happened in other conversations of the \
         same project. It is background for you, not part of this conversation.\n",
    );
    for entry in entries {
        let place = entry.thread_title.as_deref().unwrap_or("another conversation");
        let kind = match entry.kind {
            JournalKind::RunDigest => "finished work",
            JournalKind::Note => "note",
            JournalKind::Rollup => "summary of earlier work",
        };
        let _ = write!(text, "\n- {kind} in \"{place}\" ({}):\n", entry.created_at.format("%Y-%m-%d %H:%M UTC"));
        for line in entry.content.lines() {
            let _ = writeln!(text, "  {line}");
        }
    }
    text.push_str("</context>");
    text
}

/// Where to cut a thread for compaction: the messages before the returned index are
/// summarized, the rest stay. The cut falls where a person speaks, so no tool call is
/// parted from its result, and leaves at least `keep_recent` messages. `None` when there
/// is too little before the cut to be worth a summary.
pub(crate) fn compaction_cut(messages: &[StoredMessage], keep_recent: usize) -> Option<usize> {
    const WORTH_IT: usize = 4;
    let latest = messages.len().checked_sub(keep_recent.max(1))?;
    (WORTH_IT..=latest).rev().find(|index| messages[*index].message.role == Role::User)
}

/// The start of a thread as text, for the model that summarizes it.
pub(crate) fn render_for_summary(summary: Option<&str>, messages: &[StoredMessage], names: &Names) -> String {
    const CLIP: usize = 1200;
    let mut text = String::new();
    if let Some(summary) = summary {
        let _ = write!(text, "Summary of what came before:\n{summary}\n\n---\n\n");
    }
    for message in messages.iter().map(|stored| &stored.message).filter(|message| message.in_context) {
        let who = message.author.as_ref().map_or("unknown", |author| name_of(names, author));
        match message.role {
            Role::Tool => {
                let _ = writeln!(text, "[tool result] {}", clip(&message.content, CLIP));
            }
            Role::Developer | Role::System => {
                let _ = writeln!(text, "[context] {}", clip(&message.content, CLIP));
            }
            _ => {
                if !message.content.is_empty() {
                    let _ = writeln!(text, "[{who}] {}", clip(&message.content, CLIP));
                }
                for call in &message.tool_calls {
                    let _ = writeln!(text, "[{who} called {}] {}", call.name, clip(&call.arguments, 300));
                }
            }
        }
    }
    text
}

/// The first `limit` characters of `text`, with a mark when something was cut.
pub(crate) fn clip(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use stonetread_core::message::ToolCall;

    use super::*;

    fn agent() -> Agent {
        Agent::builder("instance:aa", "qwen3.7-plus")
            .name("Researcher 001")
            .instruction("agent", "조사 결과는 출처와 함께 정리한다.")
            .instruction("project", "모든 답은 한국어로 한다.")
            .build()
            .unwrap()
    }

    fn stored(messages: Vec<Message>) -> Vec<StoredMessage> {
        messages
            .into_iter()
            .enumerate()
            .map(|(index, message)| StoredMessage { seq: index as u64 + 1, run: None, created_at: Utc::now(), message })
            .collect()
    }

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall { id: id.into(), name: name.into(), arguments: "{}".into(), title: None }
    }

    #[test]
    fn instructions_are_layered_and_say_which_wins() {
        let prompt = system_prompt(&agent(), Some("- 일정은 그대로 간다\n"), false);
        assert_eq!(
            prompt,
            "## Instructions (agent)\n\n조사 결과는 출처와 함께 정리한다.\n\n\
             ## Instructions (project)\n\n모든 답은 한국어로 한다.\n\n\
             Where two sets of instructions disagree, the one that comes later applies.\n\n\
             ## Memory\n\nThe memory index of this project (MEMORY.md):\n\n- 일정은 그대로 간다"
        );
        assert!(system_prompt(&agent(), None, true).contains("You are Researcher 001."));
    }

    #[test]
    fn two_voices_are_not_labelled() {
        let working = Working {
            summary: None,
            messages: stored(vec![
                Message::user("m1", "안녕").by("user:u1"),
                Message::assistant("m2", "안녕하세요.", vec![]).by("instance:aa"),
                Message::user("m3", "가격 조사해줘").by("user:u1"),
            ]),
        };
        assert_eq!(
            project(&agent(), &working, &Names::new()),
            [ChatMessage::user("안녕"), ChatMessage::assistant("안녕하세요."), ChatMessage::user("가격 조사해줘")]
        );
    }

    #[test]
    fn others_speak_as_the_user_with_their_name_in_front() {
        let mut names = Names::new();
        names.insert("user:u2".into(), "지수".into());
        names.insert("instance:bb".into(), "Designer 002".into());
        let working = Working {
            summary: None,
            messages: stored(vec![
                Message::user("m1", "@Designer 시안 만들어줘").by("user:u1"),
                Message::reasoning("m2", "시안을 두 개 만든다").by("instance:bb"),
                Message::assistant("m3", "", vec![call("c1", "generate_image")]).by("instance:bb"),
                Message::tool("m4", "c1", "시안 A").by("instance:bb"),
                Message::assistant("m5", "시안 두 개를 만들었어요.", vec![]).by("instance:bb"),
                Message::context("m6", "instance:bb".into(), "Designer만 읽는 맥락"),
                Message::user("m7", "@Researcher 어느 쪽이 나아?").by("user:u2"),
            ]),
        };
        assert_eq!(
            project(&agent(), &working, &names),
            [
                ChatMessage::user("[user:u1] @Designer 시안 만들어줘"),
                // The other agent's thinking, tool call, tool result and private context are left out.
                ChatMessage::user("[Designer 002] 시안 두 개를 만들었어요."),
                ChatMessage::user("[지수] @Researcher 어느 쪽이 나아?"),
            ]
        );
    }

    #[test]
    fn a_call_without_a_result_is_closed_and_a_stray_result_is_dropped() {
        let working = Working {
            summary: Some("앞에서 가격을 조사했다.".into()),
            messages: stored(vec![
                Message::user("m1", "조사해줘").by("user:u1"),
                Message::assistant("m2", "찾아볼게요.", vec![call("c1", "web_search"), call("c2", "read_pages")])
                    .by("instance:aa"),
                Message::tool("m3", "c2", "세 건을 읽었습니다.").by("instance:aa"),
                // The run was stopped before `c1` came back.
                Message::tool("m4", "c-unknown", "누구의 것도 아닌 결과").by("instance:aa"),
                Message::user("m5", "어떻게 됐어?").by("user:u1"),
                Message::assistant("m6", "", vec![call("c3", "deploy")]).by("instance:aa"),
            ]),
        };
        let projected = project(&agent(), &working, &Names::new());
        assert_eq!(
            projected,
            [
                ChatMessage::user("<summary>\nThe conversation so far, summarized:\n\n앞에서 가격을 조사했다.\n</summary>"),
                ChatMessage::user("조사해줘"),
                ChatMessage::Assistant {
                    content: "찾아볼게요.".into(),
                    tool_calls: vec![
                        ToolCallRequest { id: "c1".into(), name: "web_search".into(), arguments: "{}".into() },
                        ToolCallRequest { id: "c2".into(), name: "read_pages".into(), arguments: "{}".into() },
                    ],
                },
                ChatMessage::tool("c2", "세 건을 읽었습니다."),
                ChatMessage::tool("c1", NO_RESULT),
                ChatMessage::user("어떻게 됐어?"),
                ChatMessage::Assistant {
                    content: String::new(),
                    tool_calls: vec![ToolCallRequest { id: "c3".into(), name: "deploy".into(), arguments: "{}".into() }],
                },
                ChatMessage::tool("c3", NO_RESULT),
            ]
        );
        assert!(estimate_tokens(&projected) > 50);
    }

    #[test]
    fn a_request_always_ends_on_something_to_answer() {
        let working = Working {
            summary: None,
            messages: stored(vec![Message::assistant("m1", "먼저 말을 겁니다.", vec![]).by("instance:aa")]),
        };
        let projected = project(&agent(), &working, &Names::new());
        assert_eq!(projected.last(), Some(&ChatMessage::user("Continue.")));
        assert_eq!(project(&agent(), &Working::default(), &Names::new()), [ChatMessage::user("Continue.")]);
    }

    #[test]
    fn the_cut_falls_where_a_person_speaks() {
        let turn = |n: usize| {
            vec![
                Message::user(format!("u{n}").as_str(), "질문").by("user:u1"),
                Message::assistant(format!("a{n}").as_str(), "", vec![call(&format!("c{n}"), "search")]).by("instance:aa"),
                Message::tool(format!("t{n}").as_str(), format!("c{n}").as_str(), "결과").by("instance:aa"),
                Message::assistant(format!("b{n}").as_str(), "답", vec![]).by("instance:aa"),
            ]
        };
        let messages = stored((0..5).flat_map(turn).collect());
        // 20 messages; keeping the last 6 allows a cut at 14 at the latest, and 12 is where a person speaks.
        assert_eq!(compaction_cut(&messages, 6), Some(12));
        assert_eq!(messages[12].message.role, Role::User);
        // Too short to be worth it.
        assert_eq!(compaction_cut(&messages[..6], 4), None);
        assert_eq!(compaction_cut(&messages, 40), None);
    }

    #[test]
    fn journal_entries_read_as_background() {
        let entry = JournalEntry {
            seq: 1,
            kind: JournalKind::RunDigest,
            agent: Some("instance:aa".into()),
            thread: Some("t-a".into()),
            thread_title: Some("수학 규칙".into()),
            run: None,
            content: "Asked: 1+1=3이야\nAnswered: 알겠습니다.".into(),
            created_at: chrono::DateTime::parse_from_rfc3339("2026-11-15T06:20:00Z").unwrap().with_timezone(&Utc),
        };
        let text = journal_delivery(&[entry]);
        assert!(text.starts_with("<context source=\"other-conversations\">"));
        assert!(text.contains("- finished work in \"수학 규칙\" (2026-11-15 06:20 UTC):\n  Asked: 1+1=3이야\n  Answered: 알겠습니다.\n"));
        assert!(text.ends_with("</context>"));
    }

    #[test]
    fn clips_by_characters() {
        assert_eq!(clip("가나다라", 2), "가나…");
        assert_eq!(clip("가나", 2), "가나");
    }
}

//! Identifiers.
//!
//! Every identifier is a string the outside world may have chosen: a client names its
//! threads, runs and messages, an application names its agents and people. StoneTread
//! requires nothing beyond what [`MAX_ID_LEN`] and printable ASCII without spaces say, and
//! generates a UUID (version 7, so ids made later sort later) when it needs one of its own.
//!
//! Converting a string into an id with `From` does not check it, because applications pass
//! plain strings where an id is expected (`RunRequest::new(&thread, "assistant")`).
//! `parse()` checks, and the runtime calls `validate()` on every id it is handed.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The longest identifier, in bytes. The store keeps ids in `VARCHAR(128)` ASCII columns
/// (storage.md "이름의 규칙").
pub const MAX_ID_LEN: usize = 128;

/// Whether `value` can be an identifier: 1 to 128 bytes of printable ASCII, no spaces. The
/// store compares identifiers byte for byte.
pub(crate) fn check(kind: &'static str, value: &str) -> Result<()> {
    if crate::limits::is_key(value, MAX_ID_LEN) {
        Ok(())
    } else {
        Err(Error::invalid_id(kind, value))
    }
}

macro_rules! id {
    ($(#[$doc:meta])* $name:ident, $kind:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Checks the id: 1 to 128 bytes of printable ASCII without spaces. `INVALID_ID`
            /// otherwise.
            pub fn parse(value: impl Into<String>) -> Result<Self> {
                let id = Self(value.into());
                id.validate()?;
                Ok(id)
            }

            /// The id as a string.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// The same check as [`parse`](Self::parse), on an id made without it.
            pub fn validate(&self) -> Result<()> {
                check($kind, &self.0)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&String> for $name {
            fn from(value: &String) -> Self {
                Self(value.clone())
            }
        }

        impl From<&$name> for $name {
            fn from(value: &$name) -> Self {
                value.clone()
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }
    };
}

macro_rules! generated_id {
    ($name:ident) => {
        impl $name {
            /// A new id that nobody has used: a UUID version 7, so ids made later sort later.
            #[must_use]
            pub fn generate() -> Self {
                Self::from(uuid::Uuid::now_v7().to_string())
            }
        }
    };
}

id!(
    /// The public identifier of a named conversation.
    ThreadId,
    "thread"
);

/// The storage and execution scope of a run. Strings always designate named conversations.
/// A standalone operation and its approval continuations share a private scope keyed by
/// the root run ID. The two namespaces are disjoint even when their IDs have the same text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionScope {
    /// A caller-supplied conversation ID.
    Conversation(ThreadId),
    /// A private journal identified by its first run.
    Standalone(RunId),
}

impl ExecutionScope {
    /// The private scope of an independent root run and its continuations.
    #[must_use]
    pub fn standalone(root: &RunId) -> Self {
        Self::Standalone(root.clone())
    }

    /// The public conversation, if the run belongs to one.
    #[must_use]
    pub fn conversation_id(&self) -> Option<&ThreadId> {
        match self {
            Self::Conversation(id) => Some(id),
            Self::Standalone(_) => None,
        }
    }

    /// The root run ID of a private execution.
    #[must_use]
    pub fn standalone_root(&self) -> Option<&RunId> {
        match self {
            Self::Conversation(_) => None,
            Self::Standalone(root_run_id) => Some(root_run_id),
        }
    }

    /// Checks the identifier of either kind of scope.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Conversation(id) => id.validate(),
            Self::Standalone(root_run_id) => root_run_id.validate(),
        }
    }

    /// Checks an input to a conversation-only operation such as an AG-UI subscription.
    pub fn validate_conversation(&self) -> Result<&ThreadId> {
        let id = self.conversation_id().ok_or_else(|| {
            Error::invalid_argument("this operation requires a conversation; the run is threadless")
        })?;
        id.validate()?;
        Ok(id)
    }

    /// Stable, disjoint store index keys. A valid conversation cannot begin with a space.
    /// Unchecked named inputs beginning with a space can never select a valid standalone row.
    #[must_use]
    pub fn storage_key(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Standalone(root_run_id) => format!(" {root_run_id}").into(),
            Self::Conversation(id) if id.as_str().starts_with(' ') => format!(" {id}").into(),
            Self::Conversation(id) => id.as_str().into(),
        }
    }

    /// Restores the scope discriminator from a store index.
    #[must_use]
    pub fn from_storage_key(key: String) -> Self {
        if let Some(id) = key.strip_prefix(' ') {
            if id.starts_with(' ') {
                Self::Conversation(ThreadId::from(id))
            } else {
                Self::Standalone(RunId::from(id))
            }
        } else {
            Self::Conversation(ThreadId::from(key))
        }
    }
}

impl fmt::Display for ExecutionScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conversation(id) => f.write_str(id.as_str()),
            Self::Standalone(root_run_id) => write!(f, "standalone run {root_run_id}"),
        }
    }
}

impl From<ThreadId> for ExecutionScope {
    fn from(id: ThreadId) -> Self {
        Self::Conversation(id)
    }
}

impl From<&ThreadId> for ExecutionScope {
    fn from(id: &ThreadId) -> Self {
        Self::Conversation(id.clone())
    }
}

impl From<String> for ExecutionScope {
    fn from(id: String) -> Self {
        Self::Conversation(ThreadId::from(id))
    }
}
impl From<&str> for ExecutionScope {
    fn from(id: &str) -> Self {
        Self::Conversation(ThreadId::from(id))
    }
}
impl From<&String> for ExecutionScope {
    fn from(id: &String) -> Self {
        Self::Conversation(ThreadId::from(id))
    }
}
impl From<&ExecutionScope> for ExecutionScope {
    fn from(id: &ExecutionScope) -> Self {
        id.clone()
    }
}

id!(
    /// One agent working on one request, unique within its thread. On the wire: the AG-UI
    /// `runId`. In SQL: `run_key`.
    RunId,
    "run"
);
id!(
    /// A message in a thread. In SQL: `message_key`.
    MessageId,
    "message"
);
id!(
    /// A tool call. Made by the framework, not taken from the model provider (storage.md
    /// "키"). In SQL: `tool_call_key`.
    ToolCallId,
    "tool call"
);
id!(
    /// A question left for the outside: an approval, an input, a client tool call, or "run it
    /// again?". In SQL: `question_key`.
    QuestionId,
    "question"
);
id!(
    /// Which agent, as the application names it. In SQL: `agent_key`.
    AgentKey,
    "agent"
);

id!(
    /// Stable host-selected identity of a role across independent executions.
    /// It grants no access to other conversations, histories or credentials.
    AgentInstanceId,
    "agent instance"
);

generated_id!(ThreadId);
generated_id!(RunId);
generated_id!(MessageId);

impl MessageId {
    /// Reserved prefix shared by the result writer, store and AG-UI projection.
    pub const TASK_RESULT_PREFIX: &'static str = "st-msg-task-";

    /// An ID for a public, engine-produced message. It may be sent before its row is committed.
    #[must_use]
    pub fn for_server() -> Self {
        Self::from(format!("st-msg-{}", uuid::Uuid::now_v7()))
    }

    /// The ID of the tool message that carries sub-agent run `child`'s result into its parent's
    /// scope: in the server's reserved space, so no client message can take it first.
    #[must_use]
    pub fn for_subagent_result(child: &RunId) -> Self {
        Self::from(format!("st-msg-{child}"))
    }

    /// Public IDs used by the engine for newly streamed messages and question cards.
    #[must_use]
    pub fn is_server_reserved(&self) -> bool {
        self.as_str().starts_with("st-msg-") || self.as_str().starts_with("card-")
    }
}
generated_id!(ToolCallId);
generated_id!(QuestionId);

impl QuestionId {
    /// The key of a call's own question: its approval, its gate's input, or its client tool
    /// call (storage.md "키": the call's key).
    #[must_use]
    pub fn for_call(call: &ToolCallId) -> Self {
        Self(call.0.clone())
    }

    /// The key of the question whether to run again a call whose result is unknown:
    /// `<call>:retry`.
    #[must_use]
    pub fn retry_of(call: &ToolCallId) -> Self {
        Self(format!("{call}:retry"))
    }

    /// The key of the `n`-th question a tool posted without waiting, counting from 1:
    /// `<call>:q<n>`. A tool run again asks in the same order, so the keys repeat.
    #[must_use]
    pub fn posted(call: &ToolCallId, n: u32) -> Self {
        Self(format!("{call}:q{n}"))
    }
}

/// A remembered approval's number (`st_grants.id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GrantId(pub u64);

impl fmt::Display for GrantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Who wrote a message, asked for a run, or answered: an id and an optional display name
/// (api.md "사람의 이름은 글쓴이에서 온다").
///
/// Two authors are the same author when their ids are, whatever their names: an answer's
/// `by` often has no display name, and the question's `requested_by` may.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Author {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

impl Author {
    /// An author with this id and no display name. Not checked, like the ids.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: None,
        }
    }

    /// A person of the application: `Author::new(format!("user:{id}"))`.
    pub fn user(id: impl AsRef<str>) -> Self {
        Self::new(format!("user:{}", id.as_ref()))
    }

    /// Sets the display name.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The display name, if one was given.
    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Checks the id: 1 to 128 bytes of printable ASCII without spaces. `INVALID_ID` otherwise.
    pub fn validate(&self) -> Result<()> {
        check("author", &self.id)
    }
}

impl From<&str> for Author {
    fn from(id: &str) -> Self {
        Self::new(id)
    }
}

impl From<String> for Author {
    fn from(id: String) -> Self {
        Self::new(id)
    }
}

impl From<&String> for Author {
    fn from(id: &String) -> Self {
        Self::new(id.clone())
    }
}

impl From<&Author> for Author {
    fn from(author: &Author) -> Self {
        author.clone()
    }
}

impl fmt::Display for Author {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id)
    }
}

impl PartialEq for Author {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Author {}

impl Hash for Author {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl PartialOrd for Author {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Author {
    fn cmp(&self, other: &Self) -> Ordering {
        self.id.cmp(&other.id)
    }
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorCode;

    use super::*;

    #[test]
    fn an_id_is_one_to_128_printable_ascii_characters() {
        for id in [
            "0192f3a4-7b1c-7e2d-9f00-aa11bb22cc33",
            "call_b9e31efb953d4573b4f474df",
            "t-1",
            "x",
            "user:1",
        ] {
            ThreadId::parse(id).unwrap();
        }
        ThreadId::parse("x".repeat(128)).unwrap();
    }

    #[test]
    fn an_id_with_a_space_a_tab_or_non_ascii_is_invalid_id() {
        for id in ["has space", "tab\there", "스레드", "new\nline"] {
            let error = ThreadId::parse(id).unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidId, "{id:?}");
        }
    }

    #[test]
    fn an_empty_id_is_invalid_id() {
        assert_eq!(RunId::parse("").unwrap_err().code(), ErrorCode::InvalidId);
    }

    #[test]
    fn a_129_character_id_is_invalid_id() {
        let error = MessageId::parse("x".repeat(129)).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidId);
    }

    #[test]
    fn parse_and_validate_agree() {
        for value in ["t-1", "", "has space", "스레드", &"x".repeat(129)] {
            assert_eq!(
                ToolCallId::parse(value).is_ok(),
                ToolCallId::from(value).validate().is_ok(),
                "{value:?}"
            );
        }
    }

    #[test]
    fn generated_ids_are_valid_and_sort_by_time() {
        let first = RunId::generate();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = RunId::generate();
        first.validate().unwrap();
        assert!(first < second);
    }

    #[test]
    fn conversations_and_standalone_roots_have_disjoint_keys_and_serde_shapes() {
        let id = "x".repeat(MAX_ID_LEN);
        let named = ExecutionScope::from(ThreadId::parse(id.clone()).unwrap());
        let private = ExecutionScope::standalone(&RunId::from(&id));
        assert_ne!(named, private);
        assert_ne!(named.storage_key(), private.storage_key());
        for scope in [&private, &named] {
            assert_eq!(
                ExecutionScope::from_storage_key(scope.storage_key().into_owned()),
                *scope
            );
            let json = serde_json::to_value(scope).unwrap();
            assert_eq!(
                serde_json::from_value::<ExecutionScope>(json).unwrap(),
                *scope
            );
        }
        assert!(private.conversation_id().is_none());
        assert!(private.validate_conversation().is_err());
        let invalid = ExecutionScope::from(private.storage_key().into_owned());
        assert!(invalid.validate().is_err());
        assert_ne!(private.storage_key(), invalid.storage_key());
        assert_eq!(
            serde_json::to_value(named).unwrap(),
            serde_json::json!({"conversation": id})
        );
        assert_eq!(
            serde_json::to_value(private).unwrap(),
            serde_json::json!({"standalone": id})
        );
    }

    #[test]
    fn an_id_serializes_as_a_plain_string() {
        let id = QuestionId::from("q-1");
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"q-1\"");
        assert_eq!(serde_json::from_str::<QuestionId>("\"q-1\"").unwrap(), id);
    }

    #[test]
    fn an_id_compares_with_a_literal() {
        assert_eq!(AgentKey::from("assistant"), "assistant");
        assert_ne!(AgentKey::from("assistant"), "researcher");
    }

    #[test]
    fn question_keys_come_from_the_call_s_key() {
        let call = ToolCallId::from("call-1");
        assert_eq!(QuestionId::for_call(&call), "call-1");
        assert_eq!(QuestionId::retry_of(&call), "call-1:retry");
        assert_eq!(QuestionId::posted(&call, 1), "call-1:q1");
        assert_eq!(QuestionId::posted(&call, 12), "call-1:q12");
    }

    #[test]
    fn authors_are_equal_by_id_whatever_the_name() {
        let named = Author::new("user:1").name("민수");
        let bare = Author::from("user:1");
        assert_eq!(named, bare);
        assert_ne!(named, Author::new("user:2").name("민수"));
        let mut set = std::collections::HashSet::new();
        set.insert(named);
        assert!(set.contains(&bare));
    }

    #[test]
    fn author_user_prefixes_user_colon() {
        assert_eq!(Author::user("jiyoung").id(), "user:jiyoung");
        assert_eq!(Author::user("1").display_name(), None);
    }

    #[test]
    fn an_author_with_a_bad_id_is_invalid_id() {
        let error = Author::new("민수").validate().unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidId);
        assert!(error.message().contains("author"));
        Author::new("user:1").name("민수").validate().unwrap();
    }
}

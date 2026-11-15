//! Identifiers.
//!
//! Every identifier is a string the outside world may have chosen: a client names its
//! threads, runs and messages, and a model provider names tool calls. StoneTread does not
//! require any shape beyond what [`check`] says, and generates a UUID (version 7, so ids
//! made later sort later) when it needs one of its own.

use std::borrow::Borrow;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::Error;

/// The longest identifier, in bytes. A scope key may be longer: see [`ScopeKey`].
pub const MAX_ID_LEN: usize = 128;
const MAX_SCOPE_KEY_LEN: usize = 191;

/// Whether `value` can be an identifier: 1 to `max` bytes of printable ASCII, no spaces.
/// The storage layer compares identifiers byte for byte and keeps them in ASCII columns.
fn check(kind: &'static str, value: &str, max: usize) -> Result<(), Error> {
    let fits = !value.is_empty() && value.len() <= max;
    if fits && value.bytes().all(|byte| byte.is_ascii_graphic()) {
        Ok(())
    } else {
        Err(Error::InvalidId {
            kind,
            value: value.chars().take(64).collect(),
        })
    }
}

macro_rules! id {
    ($(#[$doc:meta])* $name:ident, $kind:literal, $max:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// A new identifier that no one has used.
            #[must_use]
            pub fn generate() -> Self {
                Self(uuid::Uuid::now_v7().to_string())
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Checks that the identifier can be stored.
            pub fn validate(&self) -> Result<(), Error> {
                check($kind, &self.0, $max)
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
    };
}

id!(
    /// A conversation. On the wire: the AG-UI `threadId`.
    ThreadId,
    "thread",
    MAX_ID_LEN
);
id!(
    /// One agent working on one request. On the wire: the AG-UI `runId`.
    RunId,
    "run",
    MAX_ID_LEN
);
id!(
    /// A message in a thread.
    MessageId,
    "message",
    MAX_ID_LEN
);
id!(
    /// A tool call, as the model provider named it.
    ToolCallId,
    "tool call",
    MAX_ID_LEN
);
id!(
    /// A question a run left for a person.
    InterruptId,
    "interrupt",
    MAX_ID_LEN
);
id!(
    /// A piece of work an agent handed to a helper inside its own run.
    SubagentId,
    "subagent",
    MAX_ID_LEN
);
id!(
    /// The boundary inside which runs share context: a journal and memory documents. The
    /// application decides what a scope is. For Agent Navigator it is a project.
    ScopeKey,
    "scope",
    MAX_SCOPE_KEY_LEN
);
id!(
    /// Which agent, as the application names it. One agent has at most one run in flight
    /// in a thread, and any number across threads.
    AgentKey,
    "agent",
    MAX_ID_LEN
);
id!(
    /// Who wrote a message or asked for a run, as the application names participants. On
    /// the wire: `metadata.author`.
    Author,
    "author",
    MAX_ID_LEN
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_what_clients_and_providers_send() {
        for id in [
            "0192f3a4-7b1c-7e2d-9f00-aa11bb22cc33",
            "call_b9e31efb953d4573b4f474df",
            "t-1",
        ] {
            ThreadId::from(id).validate().unwrap();
        }
        ScopeKey::from("project:p-spring").validate().unwrap();
        Author::from("instance:researcher-001").validate().unwrap();
    }

    #[test]
    fn refuses_what_cannot_be_stored() {
        for id in ["", "has space", "스레드", "tab\there"] {
            assert!(ThreadId::from(id).validate().is_err(), "{id:?}");
        }
        assert!(ThreadId::new("x".repeat(129)).validate().is_err());
        ScopeKey::new("x".repeat(191)).validate().unwrap();
        assert!(ScopeKey::new("x".repeat(192)).validate().is_err());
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
    fn serializes_as_a_plain_string() {
        let id = MessageId::from("m-1");
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"m-1\"");
        assert_eq!(serde_json::from_str::<MessageId>("\"m-1\"").unwrap(), id);
    }
}

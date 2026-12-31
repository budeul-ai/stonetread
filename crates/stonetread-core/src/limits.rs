//! The bounds of what a store can hold: one set, checked where values are built (by core's
//! builders where the builder is core's) and by both stores, so that a value beyond them is
//! `INVALID_ARGUMENT` (an id: `INVALID_ID`) and never `STORE_FAILED`, which a caller would retry
//! forever (review of `MysqlStore`, M-3 to M-6).
//!
//! Each bound comes from the schema (`crates/stonetread-store/migrations/0001_init.sql`). Each
//! doc says whether it counts bytes or characters, as its column does: an ASCII column counts
//! bytes, a `utf8mb4` column counts characters (code points).

use std::io;
use std::time::Duration;

use serde_json::Value;

use crate::error::{Error, Result};

pub use crate::grant::check_grant_key;
pub use crate::id::MAX_ID_LEN;
pub use crate::toolset::check_toolset_name;

/// The longest observer name, in bytes (`st_observer_outbox.observer`, `VARCHAR(64) ascii`).
pub const MAX_OBSERVER_NAME_LEN: usize = 64;

/// The longest model provider name, in characters (`st_model_calls.provider`, `VARCHAR(64)`).
pub const MAX_PROVIDER_NAME_LEN: usize = 64;

/// The longest model name, in characters (`st_runs.model`, `st_model_calls.model`,
/// `VARCHAR(128)`).
pub const MAX_MODEL_NAME_LEN: usize = 128;

/// The longest tool name a store keeps, in characters (`st_tool_calls.name`, `VARCHAR(128)`).
/// A tool call is stored with the name the model wrote, which need not be a name a model can
/// be offered; [`check_stored_tool_name`] checks it.
pub const MAX_TOOL_NAME_LEN: usize = 128;

/// The longest tool name a model can take, `toolset__tool` included, in characters: model APIs
/// refuse longer function names (`^[a-zA-Z0-9_-]{1,64}$`). See [`is_model_tool_name`].
pub const MAX_MODEL_TOOL_NAME_LEN: usize = 64;

/// The longest toolset name, in characters: a toolset tool's name `{toolset}__{tool}` must
/// still fit [`MAX_MODEL_TOOL_NAME_LEN`] with a tool name of one character.
pub const MAX_TOOLSET_NAME_LEN: usize = MAX_MODEL_TOOL_NAME_LEN - 3;

/// The largest input schema a toolset's listing may put into a run, in bytes as serialized
/// JSON. The engine enforces it when it reads a listing: a tool whose schema is larger is left
/// out, with one warning that names the toolset, the tool and the reason.
pub const MAX_TOOLSET_SCHEMA_BYTES: usize = 64 * 1024;

/// The deepest nesting of arrays and objects in a toolset tool's input schema (see
/// [`json_depth`]). The engine enforces it when it reads a listing: a deeper schema leaves the
/// tool out, with one warning.
pub const MAX_TOOLSET_SCHEMA_DEPTH: usize = 32;

/// The longest description a toolset tool keeps, in bytes. The engine enforces it when it
/// reads a listing: a longer description is cut on a character boundary and ends with a
/// marker.
pub const MAX_TOOLSET_DESCRIPTION_BYTES: usize = 16 * 1024;

/// The longest wire event type, in bytes (`st_events.event_type`, `VARCHAR(48) ascii`).
pub const MAX_EVENT_TYPE_LEN: usize = 48;

/// The longest account label, in characters (`st_tool_calls.account`, `st_grants.account`,
/// `VARCHAR(255) utf8mb4`).
pub const MAX_ACCOUNT_LEN: usize = 255;

/// The longest lease owner (a process's worker name), in bytes (`st_runs.lease_owner`,
/// `VARCHAR(128)`).
pub const MAX_LEASE_OWNER_LEN: usize = 128;

/// The longest error text, in bytes (`st_runs.error_message`, `st_tool_calls.error`,
/// `st_observer_outbox.last_error`, `TEXT`). The engine cuts an error text to this rather than
/// have a run's finish refused.
pub const MAX_ERROR_TEXT_LEN: usize = 65_535;

/// The largest single payload, in bytes: a message's content, an event's payload, a tool call's
/// arguments or result, a thread's state, as serialized JSON or as text. 16 MiB less one byte,
/// the size of a `MEDIUMTEXT` (`st_tool_calls.arguments`, `st_compactions.summary`), which every
/// JSON column also holds.
pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024 - 1;

/// The highest tool result limit an agent may set (`ContextPolicy::tool_result_limit`), in
/// bytes: 1 MiB, the most of a tool's result the engine ever stores.
pub const MAX_TOOL_RESULT_BYTES: usize = 1024 * 1024;

/// The lowest tool result limit an agent may set (`ContextPolicy::tool_result_limit`), in
/// bytes: 1 KiB.
pub const MIN_TOOL_RESULT_BYTES: usize = 1024;

/// The deepest nesting of arrays and objects in a JSON value: MySQL refuses deeper documents.
pub const MAX_JSON_DEPTH: usize = 100;

/// The longest duration a store adds to its clock (a lease, an expiry, a hold): 1,000 years of
/// 365 days. Its end stays far inside what a `DATETIME` holds (year 9999); a longer one could
/// not be represented, and "no expiry" is `None`, not a long duration.
pub const MAX_DURATION: Duration = Duration::from_hours(1000 * 365 * 24);

/// Whether `value` is 1 to `max` bytes of printable ASCII without spaces: the rule of every
/// name kept in an ASCII key column, where a padded comparison would make "feed" and "feed "
/// the same (ids, grant keys, observer names, lease owners).
pub(crate) fn is_key(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|byte| byte.is_ascii_graphic())
}

/// An observer name: 1 to [`MAX_OBSERVER_NAME_LEN`] bytes of printable ASCII without spaces.
/// `INVALID_ARGUMENT` otherwise.
pub fn check_observer_name(name: &str) -> Result<()> {
    if is_key(name, MAX_OBSERVER_NAME_LEN) {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "observer name `{}` must be 1 to {MAX_OBSERVER_NAME_LEN} printable ASCII characters without spaces",
            shown(name)
        )))
    }
}

/// A model provider's name: at most [`MAX_PROVIDER_NAME_LEN`] characters.
/// `INVALID_ARGUMENT` otherwise.
pub fn check_provider_name(name: &str) -> Result<()> {
    if name.contains(':') {
        return Err(Error::invalid_argument(
            "a model provider's name cannot contain the model separator ':'",
        ));
    }
    at_most_chars("a model provider's name", name, MAX_PROVIDER_NAME_LEN)
}

/// Checks a tool argument or human reply against its declared JSON Schema.
/// References may resolve inside the schema. Resolving external resources would
/// turn schema validation into unbounded I/O during an input transaction.
pub fn check_schema_value(schema: &serde_json::Value, value: &serde_json::Value) -> Result<()> {
    check_compiled_schema(&compile_schema(schema)?, value)
}

pub(crate) fn compile_schema(schema: &Value) -> Result<jsonschema::Validator> {
    jsonschema::options().offline().build(schema).map_err(|_| {
        Error::invalid_argument("the declared JSON schema could not be compiled offline")
    })
}

pub(crate) fn check_compiled_schema(
    validator: &jsonschema::Validator,
    value: &Value,
) -> Result<()> {
    validator.validate(value).map_err(|error| {
        use jsonschema::error::{TypeKind, ValidationErrorKind};
        // The validator points at the parent object for extra or missing properties.
        // Include the field without returning the input value in the model's error.
        let field = match error.kind() {
            ValidationErrorKind::AdditionalProperties { unexpected } => {
                unexpected.first().map(String::as_str)
            }
            ValidationErrorKind::Required { property } => property.as_str(),
            _ => None,
        };
        let parent = error.instance_path();
        let path = field.map(|key| parent.join(key));
        let path = path.as_ref().unwrap_or(parent);
        let mut reason = format!(
            "the value does not match the declared schema at {}",
            error.schema_path()
        );
        if !path.is_empty() {
            reason.push_str(" (input ");
            reason.push_str(path.as_str());
            reason.push(')');
        }
        // Include the violated constraint, never values supplied by the caller.
        let hint = match error.kind() {
            ValidationErrorKind::Required { .. } => {
                field.map(|name| format!("missing field `{name}`"))
            }
            ValidationErrorKind::AdditionalProperties { .. } => {
                field.map(|name| format!("unknown argument `{name}`"))
            }
            ValidationErrorKind::Minimum { limit } => Some(format!("minimum {limit}")),
            ValidationErrorKind::Maximum { limit } => Some(format!("maximum {limit}")),
            ValidationErrorKind::Type {
                kind: TypeKind::Single(ty),
            } => Some(match ty.to_string().as_str() {
                "object" => "expected an object".to_owned(),
                name => format!("expected type {name}"),
            }),
            _ => None,
        };
        if let Some(hint) = hint {
            reason.push_str(" — ");
            reason.push_str(&hint);
        }
        Error::invalid_argument(reason)
    })
}

/// A model's name: at most [`MAX_MODEL_NAME_LEN`] characters. `INVALID_ARGUMENT` otherwise.
pub fn check_model_name(name: &str) -> Result<()> {
    at_most_chars("a model's name", name, MAX_MODEL_NAME_LEN)
}

/// Whether a model can take `name` as a tool's name (`toolset__tool` included): 1 to
/// [`MAX_MODEL_TOOL_NAME_LEN`] characters of `A-Z a-z 0-9 _ -`, the first one a letter or `_`.
/// Model APIs refuse other names (OpenAI's `^[a-zA-Z0-9_-]{1,64}$`), and one such tool would
/// fail every request of the agent.
#[must_use]
pub fn is_model_tool_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let first_fits = bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_');
    first_fits
        && name.len() <= MAX_MODEL_TOOL_NAME_LEN
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// A tool's name as it is offered to the model: [`is_model_tool_name`]. An application's own
/// tool and a client tool are checked with it. `INVALID_ARGUMENT` otherwise.
pub fn check_tool_name(name: &str) -> Result<()> {
    if is_model_tool_name(name) {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "tool name `{}` is not one a model can take: 1 to {MAX_MODEL_TOOL_NAME_LEN} characters of A-Z, a-z, 0-9, `_` and `-`, the first one a letter or `_`",
            shown(name)
        )))
    }
}

/// A tool name as a store keeps it (a tool call's name, as the model wrote it): at most
/// [`MAX_TOOL_NAME_LEN`] characters. `INVALID_ARGUMENT` otherwise.
pub fn check_stored_tool_name(name: &str) -> Result<()> {
    at_most_chars("a stored tool name", name, MAX_TOOL_NAME_LEN)
}

/// A wire event's type: 1 to [`MAX_EVENT_TYPE_LEN`] bytes of printable ASCII without spaces.
/// `INVALID_ARGUMENT` otherwise.
pub fn check_event_type(event_type: &str) -> Result<()> {
    let fits = !event_type.is_empty() && event_type.len() <= MAX_EVENT_TYPE_LEN;
    if fits && event_type.bytes().all(|byte| byte.is_ascii_graphic()) {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "event type `{}` must be 1 to {MAX_EVENT_TYPE_LEN} printable ASCII characters without spaces",
            shown(event_type)
        )))
    }
}

/// An account label: at most [`MAX_ACCOUNT_LEN`] characters. `INVALID_ARGUMENT` otherwise.
pub fn check_account(label: &str) -> Result<()> {
    at_most_chars("an account label", label, MAX_ACCOUNT_LEN)
}

/// An authenticated connection needs a nonblank ID distinct from the empty
/// database key for an unbound tool and the old fixed-target namespace.
pub fn check_toolset_account(label: &str) -> Result<()> {
    if label.trim().is_empty() {
        return Err(Error::invalid_argument("a connection needs an ID"));
    }
    if label.starts_with(crate::tool::ToolTarget::PREFIX) {
        return Err(Error::invalid_argument(
            "the account prefix `local:v1:` is reserved for local tools",
        ));
    }
    check_account(label)
}

/// A lease owner (a process's worker name): 1 to [`MAX_LEASE_OWNER_LEN`] bytes of printable
/// ASCII without spaces. `INVALID_ARGUMENT` otherwise.
pub fn check_lease_owner(owner: &str) -> Result<()> {
    if is_key(owner, MAX_LEASE_OWNER_LEN) {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "a lease owner must be 1 to {MAX_LEASE_OWNER_LEN} printable ASCII \
             characters without spaces, not `{}`",
            shown(owner)
        )))
    }
}

/// An error text: at most [`MAX_ERROR_TEXT_LEN`] bytes. `INVALID_ARGUMENT` otherwise.
pub fn check_error_text(text: &str) -> Result<()> {
    if text.len() <= MAX_ERROR_TEXT_LEN {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "an error text is at most {MAX_ERROR_TEXT_LEN} bytes, not {}",
            text.len()
        )))
    }
}

/// A payload given as text (a message's content, a tool call's arguments or result, a
/// compaction summary): at most [`MAX_PAYLOAD_BYTES`] bytes. `what` names it in the message.
/// `INVALID_ARGUMENT` otherwise.
pub fn check_payload_text(what: &str, text: &str) -> Result<()> {
    if text.len() <= MAX_PAYLOAD_BYTES {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "{what} is at most {MAX_PAYLOAD_BYTES} bytes, not {}",
            text.len()
        )))
    }
}

/// A payload given as JSON (an event's payload, a thread's state, a stored document): nested at
/// most [`MAX_JSON_DEPTH`] deep, and at most [`MAX_PAYLOAD_BYTES`] bytes serialized. `what`
/// names it in the message. `INVALID_ARGUMENT` otherwise.
pub fn check_json(what: &str, value: &Value) -> Result<()> {
    let depth = json_depth(value);
    if depth > MAX_JSON_DEPTH {
        return Err(Error::invalid_argument(format!(
            "{what} is nested at most {MAX_JSON_DEPTH} deep, not {depth}"
        )));
    }
    check_json_size(what, value)
}

/// Check a typed payload of known nesting depth without allocating another copy.
pub(crate) fn check_json_size(what: &str, value: &impl serde::Serialize) -> Result<()> {
    let mut size = SizeLimit { bytes: 0 };
    if serde_json::to_writer(&mut size, value).is_err() {
        return Err(Error::invalid_argument(format!(
            "{what} is at most {MAX_PAYLOAD_BYTES} bytes as serialized JSON"
        )));
    }
    Ok(())
}

/// A duration a store adds to its clock: at most [`MAX_DURATION`]. `what` names it in the
/// message. `INVALID_ARGUMENT` otherwise.
pub fn check_duration(what: &str, duration: Duration) -> Result<()> {
    if duration <= MAX_DURATION {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "{what} is at most {} days, not {} seconds: its end could not be stored",
            MAX_DURATION.as_secs() / 86_400,
            duration.as_secs()
        )))
    }
}

fn at_most_chars(what: &str, value: &str, max: usize) -> Result<()> {
    let chars = value.chars().count();
    if chars <= max {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "{what} is at most {max} characters, not {chars}: `{}`",
            shown(value)
        )))
    }
}

/// A value as a message shows it: its first 64 characters.
fn shown(value: &str) -> String {
    value.chars().take(64).collect()
}

/// How deeply arrays and objects nest in `value`; a scalar is 0, `[1]` is 1. Walked without
/// recursion, so a value built very deep in code cannot overflow the stack.
#[must_use]
pub fn json_depth(value: &Value) -> usize {
    let mut deepest = 0;
    let mut stack = vec![(value, 0_usize)];
    while let Some((value, depth)) = stack.pop() {
        match value {
            Value::Array(items) => {
                deepest = deepest.max(depth + 1);
                stack.extend(items.iter().map(|item| (item, depth + 1)));
            }
            Value::Object(map) => {
                deepest = deepest.max(depth + 1);
                stack.extend(map.values().map(|item| (item, depth + 1)));
            }
            _ => {}
        }
    }
    deepest
}

/// Counts what serializing writes, and stops the serializer once the payload limit is passed.
struct SizeLimit {
    bytes: usize,
}

impl io::Write for SizeLimit {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes += buf.len();
        if self.bytes > MAX_PAYLOAD_BYTES {
            return Err(io::Error::other("over the payload limit"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::ErrorCode;

    fn refused(result: Result<()>) -> ErrorCode {
        result.unwrap_err().code()
    }

    fn nested(depth: usize) -> Value {
        (0..depth).fold(json!(1), |inner, _| json!([inner]))
    }

    #[test]
    fn an_observer_name_is_1_to_64_printable_ascii_bytes() {
        check_observer_name(&"o".repeat(64)).unwrap();
        for bad in ["", &"o".repeat(65), "my feed", "피드"] {
            assert_eq!(
                refused(check_observer_name(bad)),
                ErrorCode::InvalidArgument,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_provider_name_is_at_most_64_characters() {
        check_provider_name(&"가".repeat(64)).unwrap();
        assert_eq!(
            refused(check_provider_name(&"p".repeat(65))),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_model_name_is_at_most_128_characters() {
        check_model_name(&"m".repeat(128)).unwrap();
        assert_eq!(
            refused(check_model_name(&"m".repeat(129))),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_tool_name_a_model_takes_is_1_to_64_letters_digits_underscores_and_hyphens() {
        for good in [
            "search",
            "_private",
            "send-mail",
            "notion__create_page",
            "A1",
            &"t".repeat(64),
        ] {
            assert!(is_model_tool_name(good), "{good:?}");
            check_tool_name(good).unwrap();
        }
        for bad in [
            "",
            "files.read",
            "search pages",
            "1search",
            "-search",
            "검색",
            &"t".repeat(65),
        ] {
            assert!(!is_model_tool_name(bad), "{bad:?}");
            let error = check_tool_name(bad).unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad:?}");
            assert!(error.message().contains("64"));
        }
    }

    #[test]
    fn a_stored_tool_name_is_at_most_128_characters() {
        check_stored_tool_name(&"도".repeat(128)).unwrap();
        check_stored_tool_name("files.read").unwrap();
        assert_eq!(
            refused(check_stored_tool_name(&"t".repeat(129))),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn the_listing_limits_are_as_ruled() {
        assert_eq!(MAX_TOOLSET_SCHEMA_BYTES, 65_536);
        assert_eq!(MAX_TOOLSET_SCHEMA_DEPTH, 32);
        assert_eq!(MAX_TOOLSET_DESCRIPTION_BYTES, 16_384);
        assert_eq!(MAX_TOOLSET_NAME_LEN, 61);
        assert_eq!(json_depth(&json!(1)), 0);
        assert_eq!(json_depth(&json!({ "a": [1] })), 2);
        assert_eq!(json_depth(&nested(32)), 32);
    }

    #[test]
    fn an_event_type_is_1_to_48_printable_ascii_bytes() {
        check_event_type("TEXT_MESSAGE_CONTENT").unwrap();
        check_event_type(&"E".repeat(48)).unwrap();
        for bad in ["", &"E".repeat(49), "TEXT MESSAGE"] {
            assert_eq!(
                refused(check_event_type(bad)),
                ErrorCode::InvalidArgument,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn an_account_label_is_at_most_255_characters() {
        check_account(&"계".repeat(255)).unwrap();
        assert_eq!(
            refused(check_account(&"a".repeat(256))),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_lease_owner_is_1_to_128_printable_ascii_bytes() {
        check_lease_owner(&"w".repeat(128)).unwrap();
        check_lease_owner("worker-1@host").unwrap();
        for bad in [
            String::new(),
            "w".repeat(129),
            "worker 1".into(),
            "작업자".into(),
        ] {
            assert_eq!(
                refused(check_lease_owner(&bad)),
                ErrorCode::InvalidArgument,
                "{bad}"
            );
        }
    }

    #[test]
    fn an_error_text_is_at_most_65535_bytes() {
        check_error_text(&"e".repeat(MAX_ERROR_TEXT_LEN)).unwrap();
        assert_eq!(
            refused(check_error_text(&"e".repeat(MAX_ERROR_TEXT_LEN + 1))),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_text_payload_is_at_most_16_mib_less_one_byte() {
        check_payload_text("a message's content", &"x".repeat(MAX_PAYLOAD_BYTES)).unwrap();
        let error = check_payload_text("a message's content", &"x".repeat(MAX_PAYLOAD_BYTES + 1))
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(error.message().contains("a message's content"));
    }

    #[test]
    fn a_json_payload_is_nested_at_most_100_deep() {
        check_json("a state", &nested(MAX_JSON_DEPTH)).unwrap();
        assert_eq!(
            refused(check_json("a state", &nested(MAX_JSON_DEPTH + 1))),
            ErrorCode::InvalidArgument
        );
        check_json("a state", &json!(1)).unwrap();
    }

    #[test]
    fn a_json_payload_is_at_most_16_mib_less_one_byte_serialized() {
        // A string value serializes with its two quotes.
        let fits = Value::String("x".repeat(MAX_PAYLOAD_BYTES - 2));
        check_json("an event's payload", &fits).unwrap();
        let over = Value::String("x".repeat(MAX_PAYLOAD_BYTES - 1));
        assert_eq!(
            refused(check_json("an event's payload", &over)),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_duration_is_at_most_1000_years() {
        check_duration("a lease", MAX_DURATION).unwrap();
        check_duration("a lease", Duration::from_secs(15)).unwrap();
        assert_eq!(
            refused(check_duration(
                "a lease",
                MAX_DURATION + Duration::from_secs(1)
            )),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(check_duration("a lease", Duration::MAX)),
            ErrorCode::InvalidArgument
        );
    }
}

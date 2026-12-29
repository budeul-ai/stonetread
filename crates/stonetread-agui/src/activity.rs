//! A tool's public lifecycle, shared by live subscribers and history reads.
//! The application authorizes the scope and selects visible calls and labels.
//! Arguments, provider accounts, grants, errors and result bodies stay in the store.
use ag_ui::Event;
use serde::Serialize;
use stonetread_core::{ToolCallRecord, ToolCallStatus};

/// A small, replayable description of a single authorized tool call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ToolActivity {
    pub tool_call_id: String,
    pub name: String,
    pub status: ToolCallStatus,
    /// Sequence of the requesting message, including when approval is in a later run.
    pub message_seq: u64,
    pub ordinal: u16,
    /// Time spent executing. Waiting for a person is not execution time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
}

impl ToolActivity {
    /// Use an application-approved display name, never a model-provided argument.
    #[must_use]
    pub fn from_record(call: &ToolCallRecord, name: impl Into<String>) -> Self {
        Self {
            tool_call_id: call.tool_call_id.to_string(),
            name: name.into(),
            status: call.status,
            message_seq: call.message_seq,
            ordinal: call.ordinal,
            elapsed_ms: call
                .started_at
                .zip(call.finished_at)
                .and_then(|(start, end)| u64::try_from((end - start).whole_milliseconds()).ok()),
        }
    }

    /// A replacement snapshot with a stable, caller-scoped activity message ID.
    /// A later run can update the same activity without re-opening a call.
    #[must_use]
    pub fn snapshot(&self, message_id: &str) -> Event {
        let serde_json::Value::Object(content) = serde_json::json!(self) else {
            unreachable!()
        };
        Event::activity_snapshot(message_id, "stonetread.tool", content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stonetread_core::{ExecutionScope, RunsOn, ThreadId};
    use time::{Duration, UtcDateTime};

    #[test]
    fn execution_time_excludes_wait_and_snapshot_omits_private_fields() {
        let start = UtcDateTime::now();
        let mut record = ToolCallRecord {
            scope: ExecutionScope::Conversation(ThreadId::from("test")),
            tool_call_id: "call".into(),
            run_id: "private-run".into(),
            message_seq: 3,
            ordinal: 0,
            name: "private-tool".into(),
            arguments: "private-argument".into(),
            runs_on: RunsOn::Server,
            account: Some("private-account".into()),
            account_owner: None,
            target: None,
            status: ToolCallStatus::Failed,
            retries: 0,
            allowed_by: None,
            grant_id: None,
            result_seq: Some(8),
            error: Some("private-error".into()),
            created_at: start - Duration::minutes(1),
            started_at: Some(start),
            finished_at: Some(start + Duration::milliseconds(230)),
        };
        let activity = ToolActivity::from_record(&record, "lookup");
        let value = serde_json::json!(activity.snapshot("display-call"));
        assert_eq!(value["content"]["elapsedMs"], 230);
        assert_eq!(value["content"]["status"], "failed");
        assert_eq!(value["messageId"], "display-call");
        assert!(!value.to_string().contains("private"));
        record.started_at = None;
        assert_eq!(
            ToolActivity::from_record(&record, "lookup").elapsed_ms,
            None
        );
    }
}

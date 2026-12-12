//! The events the engine asks the translator for: news, `RUN_STARTED`, and the terminal event
//! (output.md "run이 아닌 소식", "표준 클라이언트가 스트림에 요구하는 것"). The engine never builds
//! wire events itself.

use std::sync::Arc;

use stonetread_core::{
    AgentKey, Author, Error, ErrorCode, EventDraft, EventTranslator, ExecutionScope, RunEvent,
    RunId, RunRecord, RunScope, RunStatus, ThreadMoment, WireOutcome,
};

/// A plan the store calls inside its transaction.
pub(crate) type Plan = Arc<dyn Fn(&ThreadMoment) -> Vec<EventDraft> + Send + Sync>;

/// The run's agent as its messages are signed, for the translator's `RunScope`: the snapshot's
/// key and display name when the run row has one; otherwise the agent key, named with the key,
/// until the body resolves the agent (`RunPort::set_author`).
pub(crate) fn run_author(record: &RunRecord) -> Author {
    match &record.agent_snapshot {
        Some(snapshot) => Author::new(snapshot.key.as_str()).name(snapshot.name.clone()),
        None => key_author(&record.agent),
    }
}

/// The run's requester with the display name the run was requested with: the run row keeps the
/// id, and the name travels in its stored request.
pub(crate) fn requester(record: &RunRecord) -> Option<Author> {
    record.requested_by.as_ref().map(|by| {
        let author = Author::new(by.id());
        match record
            .request
            .requested_by_name
            .as_deref()
            .or_else(|| by.display_name())
        {
            Some(name) => author.name(name),
            None => author,
        }
    })
}

/// The agent key as an author named with the key itself.
pub(crate) fn key_author(agent: &AgentKey) -> Author {
    Author::new(agent.as_str()).name(agent.as_str())
}

/// `RUN_STARTED` of a run, for `start_run`.
pub(crate) fn run_started(translator: &dyn EventTranslator, record: &RunRecord) -> Vec<EventDraft> {
    let author = run_author(record);
    let scope = RunScope {
        scope: &record.scope,
        run_id: &record.run_id,
        author: &author,
    };
    translator.run_event(
        &scope,
        &RunEvent::RunStarted {
            continues: record.continues.clone(),
        },
    )
}

/// The plan of `finish_run`: `RUN_FINISHED` carrying the thread's open interrupts whatever
/// ended, `Success` or `Cancelled` only when none is open, and `RUN_ERROR` for a failure
/// (output.md "표준 클라이언트가 스트림에 요구하는 것"). By the status the store
/// writes (`moment.finished_status`), which differs from `status` only when the store wrote a
/// stopped `Interrupted` finish as `Cancelled` (core F1, 7B.G10).
pub(crate) fn terminal(
    translator: Arc<dyn EventTranslator>,
    scope: ExecutionScope,
    run_id: RunId,
    author: Author,
    status: RunStatus,
    error: Option<Error>,
) -> Plan {
    Arc::new(move |moment: &ThreadMoment| {
        let event = match moment.finished_status.unwrap_or(status) {
            RunStatus::Failed => {
                let (code, message) = error.as_ref().map_or_else(
                    || (ErrorCode::Internal, failed_without_error()),
                    |error| (error.code(), error.message().to_owned()),
                );
                RunEvent::RunFailed { code, message }
            }
            _ if !moment.open_interrupts.is_empty() => RunEvent::RunFinished {
                outcome: WireOutcome::Interrupt {
                    interrupts: moment.open_interrupts.clone(),
                },
            },
            RunStatus::Cancelled => RunEvent::RunFinished {
                outcome: WireOutcome::Cancelled,
            },
            _ => RunEvent::RunFinished {
                outcome: WireOutcome::Success,
            },
        };
        let scope = RunScope {
            scope: &scope,
            run_id: &run_id,
            author: &author,
        };
        let mut drafts = translator.run_event(&scope, &event);
        // Core F6: the run's parked calls a stop closed while it ran are told after its end,
        // as news outside a run (subagents.md "부모의 중지").
        if !moment.news.is_empty() {
            let after = ThreadMoment {
                scope: moment.scope.clone(),
                running_run: None,
                open_interrupts: moment.open_interrupts.clone(),
                news: moment.news.clone(),
                finished_status: None,
            };
            drafts.extend(translator.news(&after));
        }
        drafts
    })
}

/// The message of a failure that came without an error (a body's mistake; see the report's
/// open questions).
pub(crate) fn failed_without_error() -> String {
    "the run failed without saying why".to_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use stonetread_core::{ReadBackBase, StoredEvent};

    use super::*;

    /// Writes each event's debug form; counts its calls.
    #[derive(Default)]
    struct Echo {
        calls: AtomicUsize,
    }

    impl EventTranslator for Echo {
        fn run_event(&self, run: &RunScope<'_>, event: &RunEvent) -> Vec<EventDraft> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            vec![EventDraft::new(
                "ECHO",
                json!({ "run": run.run_id.as_str(), "event": format!("{event:?}") }),
            )]
        }

        fn news(&self, at: &ThreadMoment) -> Vec<EventDraft> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            vec![EventDraft::new(
                "NEWS",
                json!({ "news": format!("{:?}", at.news) }),
            )]
        }

        fn read_back(&self, _events: &[StoredEvent], _base: &ReadBackBase) -> Vec<RunEvent> {
            Vec::new()
        }
    }

    #[test]
    fn a_plan_called_twice_gives_the_same_drafts() {
        let echo = Arc::new(Echo::default());
        let moment = ThreadMoment {
            scope: "t".into(),
            running_run: None,
            open_interrupts: Vec::new(),
            news: Vec::new(),
            finished_status: None,
        };
        for status in [
            RunStatus::Succeeded,
            RunStatus::Interrupted,
            RunStatus::Cancelled,
            RunStatus::Failed,
        ] {
            let plan = terminal(
                echo.clone(),
                "t".into(),
                "r".into(),
                key_author(&"a".into()),
                status,
                None,
            );
            let before = echo.calls.load(Ordering::SeqCst);
            assert_eq!(plan(&moment), plan(&moment), "{status:?}");
            // Nothing but the translator's two calls: no other state moves.
            assert_eq!(echo.calls.load(Ordering::SeqCst), before + 2);
        }
    }

    #[test]
    fn the_terminal_event_is_the_status_the_store_wrote() {
        let echo = Arc::new(Echo::default());
        let plan = terminal(
            echo,
            "t".into(),
            "r".into(),
            key_author(&"a".into()),
            RunStatus::Interrupted,
            None,
        );
        let mut moment = ThreadMoment {
            scope: "t".into(),
            running_run: None,
            open_interrupts: Vec::new(),
            news: Vec::new(),
            finished_status: Some(RunStatus::Cancelled),
        };
        let written = plan(&moment);
        assert!(
            written[0].payload["event"]
                .as_str()
                .unwrap()
                .contains("Cancelled"),
            "{written:?}"
        );
        moment.finished_status = None;
        let as_sent = plan(&moment);
        assert!(
            as_sent[0].payload["event"]
                .as_str()
                .unwrap()
                .contains("Success"),
            "{as_sent:?}"
        );
    }
}

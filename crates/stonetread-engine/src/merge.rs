//! Consecutive content deltas of one message are joined before they are stored (performance
//! review F6; runtime.md "이벤트 쓰기와 속도"). Pure: the writer gives it what a run's throttle
//! lets out, in order, and translates what comes back.

use stonetread_core::RunEvent;

use crate::settings::MAX_MERGED_DELTA_BYTES;

/// The content delta the throttle let out last, waiting for more of the same.
#[derive(Debug, Default)]
pub(crate) struct DeltaMerge {
    open: Option<RunEvent>,
}

impl DeltaMerge {
    /// The next event let out, in order. Returns what is complete now, in order: the delta
    /// that was open when `event` did not join it, then `event` itself when it is not a delta.
    pub(crate) fn push(&mut self, event: RunEvent) -> [Option<RunEvent>; 2] {
        if let Some(open) = &mut self.open
            && join(open, &event)
        {
            return [None, None];
        }
        let closed = self.open.take();
        if is_delta(&event) {
            self.open = Some(event);
            [closed, None]
        } else {
            [closed, Some(event)]
        }
    }

    /// Closes the open delta: a barrier came out, or the run's batch is being taken.
    pub(crate) fn take(&mut self) -> Option<RunEvent> {
        self.open.take()
    }

    /// Whether a delta is open (it counts as one unwritten event).
    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

fn is_delta(event: &RunEvent) -> bool {
    matches!(
        event,
        RunEvent::TextDelta { .. }
            | RunEvent::ReasoningDelta { .. }
            | RunEvent::ToolCallArgs { .. }
    )
}

/// Appends `next` to `open` when it is a piece of the same thing (the same variant and id) and
/// the joined text stays within the limit. Returns whether it did.
fn join(open: &mut RunEvent, next: &RunEvent) -> bool {
    let (delta, piece) = match (open, next) {
        (
            RunEvent::TextDelta { message, delta },
            RunEvent::TextDelta {
                message: other,
                delta: piece,
            },
        )
        | (
            RunEvent::ReasoningDelta { message, delta },
            RunEvent::ReasoningDelta {
                message: other,
                delta: piece,
            },
        ) if message == other => (delta, piece),
        (
            RunEvent::ToolCallArgs { call, delta },
            RunEvent::ToolCallArgs {
                call: other,
                delta: piece,
            },
        ) if call == other => (delta, piece),
        _ => return false,
    };
    if delta.len() + piece.len() > MAX_MERGED_DELTA_BYTES {
        return false;
    }
    delta.push_str(piece);
    true
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use stonetread_core::{MessageId, ToolCallId};

    use super::*;

    fn text(message: &str, delta: &str) -> RunEvent {
        RunEvent::TextDelta {
            message: MessageId::from(message),
            delta: delta.to_owned(),
        }
    }

    fn reasoning(message: &str, delta: &str) -> RunEvent {
        RunEvent::ReasoningDelta {
            message: MessageId::from(message),
            delta: delta.to_owned(),
        }
    }

    fn args(call: &str, delta: &str) -> RunEvent {
        RunEvent::ToolCallArgs {
            call: ToolCallId::from(call),
            delta: delta.to_owned(),
        }
    }

    /// Every event of `events` through `push`, then a final `take`.
    fn merged(events: Vec<RunEvent>) -> Vec<RunEvent> {
        let mut merge = DeltaMerge::default();
        let mut out: Vec<RunEvent> = events
            .into_iter()
            .flat_map(|event| merge.push(event).into_iter().flatten())
            .collect();
        out.extend(merge.take());
        out
    }

    /// The id and text of a delta; `None` for any other event.
    fn piece(event: &RunEvent) -> Option<(&'static str, String, String)> {
        match event {
            RunEvent::TextDelta { message, delta } => {
                Some(("text", message.to_string(), delta.clone()))
            }
            RunEvent::ReasoningDelta { message, delta } => {
                Some(("reasoning", message.to_string(), delta.clone()))
            }
            RunEvent::ToolCallArgs { call, delta } => {
                Some(("args", call.to_string(), delta.clone()))
            }
            _ => None,
        }
    }

    #[test]
    fn what_joins_and_what_ends_a_merge() {
        let ends = [
            RunEvent::TextFinished {
                message: "m".into(),
                incomplete: false,
            },
            RunEvent::ToolCallStarted {
                call: "c".into(),
                name: "t".into(),
                parent: None,
            },
            RunEvent::ToolResult {
                message: "r".into(),
                call: "c".into(),
                content: "ok".into(),
                allowed_by: None,
                approved_by: None,
            },
            RunEvent::Custom {
                name: "x".into(),
                value: json!(1),
            },
            RunEvent::State {
                state: json!({}),
                previous: None,
            },
            RunEvent::StepStarted { name: "s".into() },
        ];
        let mut cases: Vec<(&str, RunEvent, RunEvent, bool)> = vec![
            ("text, same message", text("m", "a"), text("m", "b"), true),
            (
                "reasoning, same message",
                reasoning("m", "a"),
                reasoning("m", "b"),
                true,
            ),
            ("args, same call", args("c", "{"), args("c", "}"), true),
            ("text, other message", text("m", "a"), text("n", "b"), false),
            (
                "reasoning, other message",
                reasoning("m", "a"),
                reasoning("n", "b"),
                false,
            ),
            ("args, other call", args("c", "{"), args("d", "}"), false),
            (
                "text and reasoning with an equal id",
                text("m", "a"),
                reasoning("m", "b"),
                false,
            ),
            ("text and args", text("m", "a"), args("m", "b"), false),
        ];
        for end in ends {
            cases.push(("text, then not a delta", text("m", "a"), end, false));
        }
        for (case, open, next, joins) in cases {
            let mut merge = DeltaMerge::default();
            assert_eq!(merge.push(open.clone()), [None, None], "{case}");
            let out = merge.push(next.clone());
            if joins {
                assert_eq!(out, [None, None], "{case}");
                assert!(merge.is_open(), "{case}");
            } else {
                assert_eq!(out[0], Some(open), "{case}: the open delta is closed");
                if piece(&next).is_some() {
                    assert_eq!(out[1], None, "{case}: the next delta is open now");
                    assert_eq!(merge.take(), Some(next), "{case}");
                } else {
                    assert_eq!(out[1], Some(next), "{case}: the event goes out");
                    assert!(!merge.is_open(), "{case}");
                }
            }
        }
    }

    #[test]
    fn order_is_kept_and_nothing_is_lost() {
        let custom = || RunEvent::Custom {
            name: "x".into(),
            value: json!(null),
        };
        let cases: Vec<(&str, Vec<RunEvent>, usize)> = vec![
            (
                "one message",
                vec![text("m", "a"), text("m", "b"), text("m", "c")],
                1,
            ),
            (
                "two messages interleaved",
                vec![text("m1", "a"), text("m2", "b"), text("m1", "c")],
                3,
            ),
            (
                "an event between",
                vec![text("m", "a"), custom(), text("m", "b"), text("m", "c")],
                3,
            ),
            (
                "every kind",
                vec![
                    reasoning("r", "x"),
                    reasoning("r", "y"),
                    text("m", "a"),
                    text("m", "b"),
                    args("c", "{"),
                    args("c", "}"),
                    custom(),
                    custom(),
                    text("m", "c"),
                ],
                6,
            ),
            ("no delta", vec![custom(), custom()], 2),
        ];
        for (case, events, count) in cases {
            let out = merged(events.clone());
            assert_eq!(out.len(), count, "{case}: {out:?}");
            let others = |events: &[RunEvent]| -> Vec<RunEvent> {
                events
                    .iter()
                    .filter(|event| piece(event).is_none())
                    .cloned()
                    .collect()
            };
            assert_eq!(others(&out), others(&events), "{case}: the other events");
            // Each (kind, id) holds the same text, in the same order.
            let texts = |events: &[RunEvent]| {
                let mut texts: Vec<((&str, String), String)> = Vec::new();
                for (kind, id, delta) in events.iter().filter_map(piece) {
                    match texts.iter_mut().find(|(key, _)| *key == (kind, id.clone())) {
                        Some((_, text)) => text.push_str(&delta),
                        None => texts.push(((kind, id), delta)),
                    }
                }
                texts
            };
            assert_eq!(texts(&out), texts(&events), "{case}: the texts");
            // No two neighbours of the output could have joined.
            for pair in out.windows(2) {
                let mut merge = DeltaMerge::default();
                merge.push(pair[0].clone());
                let joined =
                    piece(&pair[0]).is_some() && merge.push(pair[1].clone()) == [None, None];
                assert!(
                    !joined,
                    "{case}: two neighbours that could have joined: {pair:?}"
                );
            }
        }
    }

    #[test]
    fn the_joined_text_is_the_pieces_in_order() {
        let whole = "안녕하세요 👨‍👩‍👧 cafe\u{301}";
        let out = merged(whole.chars().map(|c| text("m", &c.to_string())).collect());
        assert_eq!(out, [text("m", whole)]);
    }

    #[test]
    fn a_delta_joins_up_to_the_limit_and_not_past_it() {
        let open = "a".repeat(MAX_MERGED_DELTA_BYTES - 2);
        let out = merged(vec![text("m", &open), text("m", "bb")]);
        assert_eq!(out, [text("m", &format!("{open}bb"))], "exactly the limit");

        let open = "a".repeat(MAX_MERGED_DELTA_BYTES - 1);
        let out = merged(vec![text("m", &open), text("m", "é")]);
        assert_eq!(out, [text("m", &open), text("m", "é")], "one byte past it");
    }

    #[test]
    fn a_single_delta_over_the_limit_stays_whole() {
        let long = "a".repeat(MAX_MERGED_DELTA_BYTES + 1);
        let out = merged(vec![text("m", &long), text("m", "b")]);
        assert_eq!(out, [text("m", &long), text("m", "b")]);
    }

    #[test]
    fn an_empty_delta_changes_nothing() {
        let out = merged(vec![text("m", "a"), text("m", ""), text("m", "b")]);
        assert_eq!(out, [text("m", "ab")]);
    }
}

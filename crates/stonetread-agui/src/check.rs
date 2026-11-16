//! `StreamCheck`: a subscriber's whole stream checked as both sides of the protocol check it
//! (phase 5 review §2 "Tests: yes, everywhere a stream is produced").

use ag_ui::Event;
use ag_ui::server::EventVerifier;
use serde_json::Value;

/// A subscriber's whole stream (catch-up and live) checked as both sides of the protocol check
/// it: the producer's `EventVerifier` seeded with what the client held, and the consumer's
/// `client::Verifier`. Also: no `metadata: null` anywhere (REPORT.md 9c), no empty text or
/// argument delta.
#[derive(Debug)]
pub struct StreamCheck {
    producer: EventVerifier,
    consumer: ag_ui::client::Verifier,
    seen: usize,
}

impl StreamCheck {
    /// `history`: the stored conversation at the start (needed when what follows answers an
    /// earlier call, review C2, J6; a `join` catch-up seeds itself with its snapshot).
    #[must_use]
    pub fn new(history: &[ag_ui::Message]) -> Self {
        let mut producer = EventVerifier::new();
        producer.seed(history);
        Self {
            producer,
            consumer: ag_ui::client::Verifier::new(),
            seen: 0,
        }
    }

    /// Checks the next event of the stream.
    pub fn observe(&mut self, event: &Event) -> Result<(), String> {
        let index = self.seen;
        self.seen += 1;
        let name = event.event_type();
        self.producer
            .observe(event)
            .map_err(|error| format!("event {index} ({name}), producer rules: {error}"))?;
        self.consumer
            .verify(event)
            .map_err(|error| format!("event {index} ({name}), consumer rules: {error}"))?;
        let json = serde_json::to_value(event).map_err(|error| error.to_string())?;
        if has_null_metadata(&json) {
            return Err(format!("event {index} ({name}) carries `metadata: null`"));
        }
        let empty_delta = match event {
            Event::TextMessageContent(content) => content.delta.is_empty(),
            Event::ToolCallArgs(args) => args.delta.is_empty(),
            _ => false,
        };
        if empty_delta {
            return Err(format!("event {index} ({name}) carries an empty delta"));
        }
        Ok(())
    }

    /// `client::Verifier::finish`, and: the stream is not inside a run at its end unless
    /// `open_ok`.
    pub fn finish(self, open_ok: bool) -> Result<(), String> {
        if open_ok || self.seen == 0 {
            return Ok(());
        }
        self.consumer.finish().map_err(|error| error.to_string())
    }
}

fn has_null_metadata(value: &Value) -> bool {
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(key, value)| (key == "metadata" && value.is_null()) || has_null_metadata(value)),
        Value::Array(items) => items.iter().any(has_null_metadata),
        _ => false,
    }
}

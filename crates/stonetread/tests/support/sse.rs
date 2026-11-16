//! Reading an SSE body into `(id, event)` pairs (phase 7 brief 3.3 item 4).

use stonetread::agui::Event;

/// One SSE frame: its `id:` line, if any, and its event.
pub type SseFrame = (Option<u64>, Event);

/// Reads an SSE response frame by frame, as it arrives.
pub struct SseReader {
    response: reqwest::Response,
    buffer: String,
}

impl SseReader {
    pub fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            buffer: String::new(),
        }
    }

    /// The next frame; `None` when the response ended. Comments (keep-alive) are skipped.
    pub async fn next(&mut self) -> Option<SseFrame> {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                if let Some(frame) = parse(&block) {
                    return Some(frame);
                }
                continue;
            }
            let chunk = self
                .response
                .chunk()
                .await
                .expect("the SSE body could not be read")?;
            self.buffer
                .push_str(std::str::from_utf8(&chunk).expect("an SSE body is UTF-8"));
        }
    }

    /// Every frame until the response ends.
    pub async fn all(mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        while let Some(frame) = self.next().await {
            frames.push(frame);
        }
        frames
    }
}

fn parse(block: &str) -> Option<SseFrame> {
    let mut id = None;
    let mut data = Vec::new();
    for line in block.lines() {
        if let Some(value) = line.strip_prefix("id:") {
            id = Some(value.trim().parse().expect("an SSE id is a number"));
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    if data.is_empty() {
        return None;
    }
    let event = serde_json::from_str(&data.join("\n")).expect("an SSE frame holds an AG-UI event");
    Some((id, event))
}

/// The AG-UI type of an event, as the wire spells it (`RUN_STARTED`).
pub fn type_of(event: &Event) -> String {
    serde_json::to_value(event).expect("an event serializes")["type"]
        .as_str()
        .expect("an event has a type")
        .to_owned()
}

/// What a screen shows of the assistants' text after these events: each assistant message's
/// text, in order, whether it came live (`TEXT_MESSAGE_START`, `TEXT_MESSAGE_CONTENT`) or inside
/// a catch-up's `MESSAGES_SNAPSHOT`. A screen whose subscription starts after the text was
/// stored (the page's handlers start the run first and subscribe after; on a slow machine the
/// run can be done by then) gets it the second way, so a test reads the text as the screen has
/// it, not only from the live deltas.
pub fn shown_text<'a>(events: impl IntoIterator<Item = &'a Event>) -> String {
    // (message id, role, text)
    let mut messages: Vec<(String, String, String)> = Vec::new();
    for event in events {
        let value = serde_json::to_value(event).expect("an event serializes");
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        match value["type"].as_str() {
            Some("MESSAGES_SNAPSHOT") => {
                messages = value["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|message| {
                        (
                            text(&message["id"]),
                            text(&message["role"]),
                            text(&message["content"]),
                        )
                    })
                    .collect();
            }
            Some("TEXT_MESSAGE_START") => {
                let id = text(&value["messageId"]);
                if !messages.iter().any(|(known, _, _)| *known == id) {
                    messages.push((id, text(&value["role"]), String::new()));
                }
            }
            Some("TEXT_MESSAGE_CONTENT") => {
                let id = text(&value["messageId"]);
                let delta = text(&value["delta"]);
                match messages.iter_mut().find(|(known, _, _)| *known == id) {
                    Some((_, _, shown)) => shown.push_str(&delta),
                    None => messages.push((id, "assistant".to_owned(), delta)),
                }
            }
            _ => {}
        }
    }
    messages
        .into_iter()
        .filter(|(_, role, _)| role == "assistant")
        .map(|(_, _, shown)| shown)
        .collect()
}

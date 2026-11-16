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

//! Reading `text/event-stream` as chat completion services send it: one `data:` line per
//! event. Bytes arrive in whatever pieces the network delivers, so a line can be split
//! across two of them, and so can a UTF-8 character.

/// Collects bytes and gives back the payload of each complete `data:` line.
#[derive(Debug, Default)]
pub(crate) struct DataLines {
    buffer: Vec<u8>,
    error_event: bool,
}

/// A provider's SSE data payload and its optional error event type.
#[derive(Debug, PartialEq)]
pub(crate) struct Payload {
    pub(crate) data: String,
    pub(crate) error_event: bool,
}

impl DataLines {
    /// Adds bytes and returns the payloads of the lines they completed, in order.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<Payload> {
        let mut payloads = Vec::new();
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            self.buffer.extend_from_slice(part);
            if part.ends_with(b"\n") {
                if let Some(payload) = payload_of(&self.buffer, &mut self.error_event) {
                    payloads.push(payload);
                }
                self.buffer.clear();
            }
        }
        payloads
    }

    /// What is left when the stream ends without a final newline.
    pub(crate) fn finish(&mut self) -> Option<Payload> {
        let line = std::mem::take(&mut self.buffer);
        payload_of(&line, &mut self.error_event)
    }
}

/// The text after `data:` on a line, or nothing for any other line (a comment, an `event:`
/// line, a blank separator).
fn payload_of(line: &[u8], error_event: &mut bool) -> Option<Payload> {
    let decoded = String::from_utf8_lossy(line);
    let line = decoded.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        *error_event = false;
    } else if let Some(event) = line.strip_prefix("event:") {
        *error_event = event.trim() == "error";
    } else if let Some(data) = line.strip_prefix("data:") {
        let data = data.strip_prefix(' ').unwrap_or(data);
        if !data.is_empty() {
            return Some(Payload {
                data: data.to_owned(),
                error_event: *error_event,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{DataLines, Payload};

    fn data(payloads: Vec<Payload>) -> Vec<String> {
        payloads.into_iter().map(|payload| payload.data).collect()
    }

    #[test]
    fn joins_a_line_split_across_reads() {
        let mut lines = DataLines::default();
        assert_eq!(lines.push(b"data: {\"a\":"), Vec::<Payload>::new());
        assert_eq!(
            data(lines.push(b"1}\n\ndata: [DONE]\n")),
            ["{\"a\":1}", "[DONE]"]
        );
    }

    #[test]
    fn joins_a_character_split_across_reads() {
        let text = "data: 서울\n".as_bytes();
        let mut lines = DataLines::default();
        assert_eq!(lines.push(&text[..8]), Vec::<Payload>::new());
        assert_eq!(data(lines.push(&text[8..])), ["서울"]);
    }

    #[test]
    fn skips_lines_that_carry_no_data() {
        let mut lines = DataLines::default();
        assert_eq!(
            data(lines.push(b": keep-alive\r\nevent: x\r\ndata:{}\r\n\r\n")),
            ["{}"]
        );
    }

    #[test]
    fn gives_back_a_last_line_without_a_newline() {
        let mut lines = DataLines::default();
        assert_eq!(lines.push(b"data: tail"), Vec::<Payload>::new());
        assert_eq!(
            lines.finish().map(|payload| payload.data).as_deref(),
            Some("tail")
        );
        assert_eq!(lines.finish(), None);
    }
}

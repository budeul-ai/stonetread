//! Reading `text/event-stream` as chat completion services send it: one `data:` line per
//! event. Bytes arrive in whatever pieces the network delivers, so a line can be split
//! across two of them, and so can a UTF-8 character.

/// Collects bytes and gives back the payload of each complete `data:` line.
#[derive(Debug, Default)]
pub(crate) struct DataLines {
    buffer: Vec<u8>,
}

impl DataLines {
    /// Adds bytes and returns the payloads of the lines they completed, in order.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(bytes);
        let mut payloads = Vec::new();
        while let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            if let Some(payload) = payload_of(&line) {
                payloads.push(payload);
            }
        }
        payloads
    }

    /// What is left when the stream ends without a final newline.
    pub(crate) fn finish(&mut self) -> Option<String> {
        let line = std::mem::take(&mut self.buffer);
        payload_of(&line)
    }
}

/// The text after `data:` on a line, or nothing for any other line (a comment, an `event:`
/// line, a blank separator).
fn payload_of(line: &[u8]) -> Option<String> {
    let line = String::from_utf8_lossy(line);
    let payload = line.trim_end_matches(['\r', '\n']).strip_prefix("data:")?;
    let payload = payload.strip_prefix(' ').unwrap_or(payload);
    (!payload.is_empty()).then(|| payload.to_owned())
}

#[cfg(test)]
mod tests {
    use super::DataLines;

    #[test]
    fn joins_a_line_split_across_reads() {
        let mut lines = DataLines::default();
        assert_eq!(lines.push(b"data: {\"a\":"), Vec::<String>::new());
        assert_eq!(lines.push(b"1}\n\ndata: [DONE]\n"), ["{\"a\":1}", "[DONE]"]);
    }

    #[test]
    fn joins_a_character_split_across_reads() {
        let text = "data: 서울\n".as_bytes();
        let mut lines = DataLines::default();
        assert_eq!(lines.push(&text[..8]), Vec::<String>::new());
        assert_eq!(lines.push(&text[8..]), ["서울"]);
    }

    #[test]
    fn skips_lines_that_carry_no_data() {
        let mut lines = DataLines::default();
        assert_eq!(
            lines.push(b": keep-alive\r\nevent: x\r\ndata:{}\r\n\r\n"),
            ["{}"]
        );
    }

    #[test]
    fn gives_back_a_last_line_without_a_newline() {
        let mut lines = DataLines::default();
        assert_eq!(lines.push(b"data: tail"), Vec::<String>::new());
        assert_eq!(lines.finish().as_deref(), Some("tail"));
        assert_eq!(lines.finish(), None);
    }
}

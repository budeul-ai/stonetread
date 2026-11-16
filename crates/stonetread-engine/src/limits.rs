//! What the engine does with a value beyond core's limits (`stonetread_core::limits`, part C-4;
//! the phase 3 brief's 2.13, the phase 4 brief's 2.12): it cuts what it can cut and never sends
//! the store a value the store would refuse.

use std::time::Duration;

use stonetread_core::Error;
use stonetread_core::limits::{
    MAX_DURATION, MAX_ERROR_TEXT_LEN, MAX_TOOL_RESULT_BYTES, MIN_TOOL_RESULT_BYTES,
};

/// What ends an error text that was cut.
const ELLIPSIS: &str = "…";

/// The longest prefix of `text` of at most `max` bytes that ends at a character boundary.
fn prefix(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// An error text cut to `MAX_ERROR_TEXT_LEN` bytes at a character boundary, ending with "…" when
/// cut (7A.81): a finish, a call's update or an observer's row is never refused for its text.
pub(crate) fn error_text(text: &str) -> String {
    if text.len() <= MAX_ERROR_TEXT_LEN {
        return text.to_owned();
    }
    let mut cut = prefix(text, MAX_ERROR_TEXT_LEN - ELLIPSIS.len()).to_owned();
    cut.push_str(ELLIPSIS);
    cut
}

/// A text cut to `MAX_PAYLOAD_BYTES` the way an error text is cut (a custom summary, 7A.85).
pub(crate) fn payload_text(text: String) -> String {
    use stonetread_core::limits::MAX_PAYLOAD_BYTES;
    if text.len() <= MAX_PAYLOAD_BYTES {
        return text;
    }
    let mut cut = prefix(&text, MAX_PAYLOAD_BYTES - ELLIPSIS.len()).to_owned();
    cut.push_str(ELLIPSIS);
    cut
}

/// The same error with its message cut by [`error_text`].
pub(crate) fn error(error: Error) -> Error {
    if error.message().len() <= MAX_ERROR_TEXT_LEN {
        return error;
    }
    Error::new(error.code(), error_text(error.message()))
}

/// A tool result cut so that it and the marker fit in `limit` bytes: the agent's
/// `ContextPolicy::tool_result_limit` from the run's snapshot (dogfooding S12, 7A.123), held
/// between core's 1 KiB and 1 MiB whatever a stored snapshot says (7A.82). The marker tells the
/// model that more existed; the full result is kept nowhere.
pub(crate) fn tool_result(text: String, limit: usize) -> String {
    let limit = limit.clamp(MIN_TOOL_RESULT_BYTES, MAX_TOOL_RESULT_BYTES);
    if text.len() <= limit {
        return text;
    }
    let total = text.len();
    // The marker's own length depends on the kept count; a few digits of slack cover it.
    let marker = |kept: usize| {
        format!("\n[Cut: the result was {total} bytes; only the first {kept} bytes are kept.]")
    };
    let room = limit - marker(limit).len();
    let kept = prefix(&text, room);
    let mut cut = kept.to_owned();
    cut.push_str(&marker(kept.len()));
    cut
}

/// What of `piece` still fits after `so_far` bytes of one message: `None` when all of it does,
/// else the longest prefix that does, cut at a character (2.12, 7A.84).
pub(crate) fn overflow(so_far: usize, piece: &str) -> Option<&str> {
    let room = stonetread_core::limits::MAX_PAYLOAD_BYTES.saturating_sub(so_far);
    (piece.len() > room).then(|| prefix(piece, room))
}

/// The failure of a step whose text or reasoning reached the payload limit (7A.84).
pub(crate) const ANSWER_TOO_LARGE: &str = "the model's answer is larger than 16 MiB";

/// A duration a store adds to its clock, at most `MAX_DURATION` (7A.81 of phase 4): beyond it
/// means "never" in practice, so it is taken as the maximum, with a warning.
pub(crate) fn duration(what: &str, duration: Duration) -> Duration {
    if duration > MAX_DURATION {
        tracing::warn!(
            what,
            ?duration,
            "a duration beyond the store's maximum is taken as the maximum"
        );
        return MAX_DURATION;
    }
    duration
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_text_is_cut_at_a_character_and_ends_with_an_ellipsis() {
        let text = "가".repeat(40_000);
        let cut = error_text(&text);
        assert!(cut.len() <= MAX_ERROR_TEXT_LEN);
        assert!(cut.ends_with(ELLIPSIS));
        assert!(text.starts_with(cut.trim_end_matches(ELLIPSIS)));
        assert_eq!(error_text("short"), "short");
    }

    #[test]
    fn a_tool_result_is_cut_with_its_marker_inside_the_limit() {
        let text = "나".repeat(1_000_000);
        let cut = tool_result(text.clone(), MAX_TOOL_RESULT_BYTES);
        assert!(cut.len() <= MAX_TOOL_RESULT_BYTES);
        let (kept, marker) = cut.rsplit_once('\n').unwrap();
        assert!(text.starts_with(kept));
        assert_eq!(
            marker,
            format!(
                "[Cut: the result was 3000000 bytes; only the first {} bytes are kept.]",
                kept.len()
            )
        );
        assert_eq!(tool_result("ok".to_owned(), MAX_TOOL_RESULT_BYTES), "ok");
        // An agent's own limit, held between 1 KiB and 1 MiB.
        let cut = tool_result(text.clone(), 4096);
        assert!(cut.len() <= 4096 && cut.len() > 4000, "{}", cut.len());
        assert!(tool_result(text.clone(), 10).len() <= MIN_TOOL_RESULT_BYTES);
        assert!(tool_result(text, usize::MAX).len() <= MAX_TOOL_RESULT_BYTES);
    }
}

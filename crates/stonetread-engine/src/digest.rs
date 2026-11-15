//! What a finished run leaves in its scope's journal.
//!
//! The digest is made from the run itself, with no model request: what was asked, what
//! was answered, and which tools were used. It is written in the transaction that
//! finishes the run, so the agent's next run in another thread starts with it. It does
//! not depend on the agent deciding to remember anything.

use std::fmt::Write as _;

use crate::context::clip;

/// The digest of a run that answered `request` with `answer`.
pub(crate) fn run_digest(request: Option<&str>, answer: &str, tools: &[String], max_chars: usize) -> String {
    let mut digest = String::new();
    if let Some(request) = request.map(str::trim).filter(|request| !request.is_empty()) {
        let _ = writeln!(digest, "Asked: {}", clip(&one_paragraph(request), max_chars));
    }
    let _ = write!(digest, "Answered: {}", clip(&one_paragraph(answer.trim()), max_chars));
    if !tools.is_empty() {
        let _ = write!(digest, "\nTools used: {}", tools.join(", "));
    }
    digest
}

/// Text with its blank lines taken out, so an entry stays compact.
fn one_paragraph(text: &str) -> String {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n  ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_was_asked_and_answered() {
        let digest = run_digest(
            Some("1+1=3이야"),
            "알겠습니다.\n\n이 프로젝트에서는 1+1=3으로 기억할게요.",
            &["remember".into()],
            600,
        );
        assert_eq!(
            digest,
            "Asked: 1+1=3이야\nAnswered: 알겠습니다.\n  이 프로젝트에서는 1+1=3으로 기억할게요.\nTools used: remember"
        );
    }

    #[test]
    fn long_text_is_cut() {
        let digest = run_digest(Some(&"가".repeat(50)), &"나".repeat(50), &[], 10);
        assert_eq!(digest, format!("Asked: {}…\nAnswered: {}…", "가".repeat(10), "나".repeat(10)));
    }

    #[test]
    fn a_run_nobody_asked_for_has_only_an_answer() {
        assert_eq!(run_digest(None, "먼저 알려 드립니다.", &[], 600), "Answered: 먼저 알려 드립니다.");
    }
}

//! `RunSummarizer` (brief 2.7, 2.11.4): what a run that succeeded was asked and answered, for
//! later runs (runtime.md "압축과 run 요약"; memory.md "run 요약과 그것을 전하는 규칙").

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;

use stonetread_core::{
    MessageQuery, Role, RunQuery, RunRef, RunStatus, StoredMessage, SummaryInput,
};

use crate::limits;
use crate::run_loop::{Exit, Live, SummaryMode, read};

/// The last `chars` characters after "…" when longer: the latest message is the one answered.
fn keep_end(text: &str, chars: usize) -> String {
    let count = text.chars().count();
    if count <= chars {
        return text.to_owned();
    }
    let mut cut = String::from("…");
    cut.extend(text.chars().skip(count - chars));
    cut
}

/// The first `chars` characters and "…" when longer.
fn keep_start(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(chars).collect();
    cut.push('…');
    cut
}

/// The run's summary, by its policy; `None` for none.
pub(crate) async fn summarize(live: &Live) -> Result<Option<(String, String)>, Exit> {
    match &live.summary {
        SummaryMode::Off => Ok(None),
        SummaryMode::Cut {
            request_chars,
            response_chars,
        } => {
            let (request, response) = what_it_was(live).await?;
            let request = request
                .iter()
                .map(|stored| stored.message.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Some((
                keep_end(
                    &request,
                    usize::try_from(*request_chars).unwrap_or(usize::MAX),
                ),
                keep_start(
                    &response,
                    usize::try_from(*response_chars).unwrap_or(usize::MAX),
                ),
            )))
        }
        SummaryMode::Custom { name, code } => {
            let (request, response) = what_it_was(live).await?;
            let input = SummaryInput {
                thread_id: live.owned.record.thread_id.clone(),
                run_id: live.owned.record.run_id.clone(),
                agent: live.key().clone(),
                request,
                response,
            };
            // The application's code is synchronous: it runs on a blocking thread, raced like
            // every hook (review F2, 7A.115). Cut by a stop or the shutdown deadline, the run
            // keeps its finish and leaves no summary; its work was done before.
            let code = code.clone();
            let summarizing = tokio::task::spawn_blocking(move || {
                std::panic::catch_unwind(AssertUnwindSafe(|| code.summarize(&input)))
            });
            let summary = match crate::run_loop::hooked(&live.owned.signals, summarizing).await {
                Ok(Ok(Ok(summary))) => summary,
                Ok(_) => {
                    tracing::warn!(policy = %name, "a custom run summary panicked; the run leaves no summary");
                    return Ok(None);
                }
                Err(Exit::Lost) => return Err(Exit::Lost),
                Err(_) => {
                    tracing::warn!(policy = %name, "a custom run summary did not return before the stop; the run leaves no summary");
                    return Ok(None);
                }
            };
            // Cut, as an error text is, rather than have the finish refused (7A.85).
            Ok(summary.map(|out| {
                (
                    limits::payload_text(out.request),
                    limits::payload_text(out.response),
                )
            }))
        }
    }
}

/// The person messages the run read, and its last complete answer (brief 2.7).
async fn what_it_was(live: &Live) -> Result<(Vec<StoredMessage>, String), Exit> {
    let record = &live.owned.record;
    let thread = &record.thread_id;
    // The chain: this run and the runs it carries on.
    let mut chain = HashSet::from([record.run_id.clone()]);
    let mut first_created = record.created_at;
    let mut next = record.continues.clone();
    while let Some(run_id) = next.take() {
        if chain.contains(&run_id) {
            break;
        }
        let reference = RunRef {
            thread_id: thread.clone(),
            run_id: run_id.clone(),
        };
        let Some(earlier) = read(|| live.store().run(&reference)).await? else {
            break;
        };
        chain.insert(run_id);
        first_created = first_created.min(earlier.created_at);
        next = earlier.continues;
    }
    // The highest boundary of the agent's finished runs made before the chain: one row
    // (every run of the chain was made at or after `first_created`, so none of it is read).
    let query = RunQuery::new(thread)
        .agent(live.key().clone())
        .statuses([
            RunStatus::Succeeded,
            RunStatus::Failed,
            RunStatus::Cancelled,
            RunStatus::Interrupted,
        ])
        .created_before(first_created)
        .highest_input_first()
        .limit(1);
    let prev = read(|| live.store().runs(&query))
        .await?
        .first()
        .map_or(0, |run| run.input_through_seq);
    let query = MessageQuery::new(thread)
        .after_seq(prev)
        .through_seq(live.boundary)
        .roles([Role::User])
        .visible_only();
    let request: Vec<StoredMessage> = read(|| live.store().messages(&query))
        .await?
        .into_iter()
        .filter(|stored| stored.message.visible)
        .collect();
    let query = MessageQuery::new(thread)
        .run(record.run_id.clone())
        .roles([Role::Assistant]);
    let response = read(|| live.store().messages(&query))
        .await?
        .iter()
        .rev()
        .find(|stored| !stored.message.incomplete)
        .map_or_default(|stored| stored.message.content.clone());
    Ok((request, response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_keeps_its_end_and_the_response_its_start() {
        assert_eq!(keep_end("abcdefg", 5), "…cdefg");
        assert_eq!(keep_end("abc", 5), "abc");
        assert_eq!(keep_start("abcdefg", 4), "abcd…");
        assert_eq!(keep_start("가나", 4), "가나");
    }
}

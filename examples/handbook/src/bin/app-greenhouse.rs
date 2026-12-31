//! A greenhouse's shift notes. Requires no account, model, or external store.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use stonetread::TokenCounter;
use stonetread::jobs::{JobContext, JobQueue, JobResult, JobState, Jobs, MemoryJobs, job};
use stonetread::memory::{MemoryIndex, MemoryRecord};
use tokio::{sync::Mutex, time::timeout};

// The event identifies a source. Worker payloads never contain field notes.
#[derive(Serialize, Deserialize)]
struct PlotChanged {
    plot: String,
    revision: u64,
}

type Row = (u64, Option<String>);

#[derive(Default)]
struct Notes {
    source: BTreeMap<String, Row>,
    current: BTreeMap<String, Row>,
}

type Ledger = Arc<Mutex<Notes>>;

#[job]
async fn update_index(cx: JobContext, event: PlotChanged) -> JobResult {
    let mut db = cx.data::<Ledger>()?.lock().await;
    // Validate against the current source, including when retrying an older event.
    if let Some(row) = db
        .source
        .get(&event.plot)
        .filter(|row| row.0 == event.revision)
        .cloned()
    {
        db.current.insert(event.plot, row);
    }
    Ok(())
}

impl Notes {
    fn handoff(&self, assigned_plots: &[&str]) -> Result<String> {
        let rows = self.current.iter().map(|(plot, (rev, text))| match text {
            Some(body) => MemoryRecord::new(plot, "watering", *rev, plot, body),
            None => MemoryRecord::withdrawn(plot, "watering", *rev, plot),
        });
        let index = MemoryIndex::new(rows)?;
        let plan = index.recall(
            assigned_plots.iter().copied(),
            3,
            96,
            &TokenCounter::default(),
            |row| {
                // A changed or withdrawn source stops matching even before its job runs.
                let (revision, text) = self.source.get(row.source())?;
                (*revision == row.revision() && text.is_some()).then_some(*revision)
            },
        );
        Ok(plan.json().to_owned())
    }
}

async fn submit(queue: &JobQueue, plot: &str, revision: u64) -> Result<()> {
    let ids = queue
        .emit(
            &format!("{plot}-{revision}"),
            PlotChanged {
                plot: plot.to_owned(),
                revision,
            },
        )
        .await?;
    let done = timeout(Duration::from_secs(5), queue.wait(&ids[0])).await??;
    ensure!(done.state == JobState::Completed);
    Ok(())
}

async fn demo() -> Result<()> {
    let db = Ledger::default();
    let jobs = Jobs::new()
        .data(db.clone())
        .on(update_index)
        .start(MemoryJobs::new())
        .await?;
    for (plot, text) in [("east", "Water at dawn"), ("west", "Water at noon")] {
        db.lock()
            .await
            .source
            .insert(plot.to_owned(), (1, Some(text.to_owned())));
        submit(&jobs, plot, 1).await?;
    }
    let shift = ["east"];
    ensure!(db.lock().await.handoff(&shift)? == r#"["Water at dawn"]"#);
    db.lock()
        .await
        .source
        .insert("east".into(), (3, Some("Skip watering".into())));
    ensure!(db.lock().await.handoff(&shift)?.is_empty());
    submit(&jobs, "east", 3).await?;
    submit(&jobs, "east", 2).await?;
    ensure!(db.lock().await.handoff(&shift)? == r#"["Skip watering"]"#);
    db.lock().await.source.insert("east".into(), (4, None));
    ensure!(db.lock().await.handoff(&shift)?.is_empty());
    submit(&jobs, "east", 4).await?;
    ensure!(db.lock().await.handoff(&shift)?.is_empty());
    ensure!(db.lock().await.handoff(&[])?.is_empty());
    ensure!(db.lock().await.handoff(&["west"])? == r#"["Water at noon"]"#);
    jobs.shutdown().await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    demo().await?;
    println!("Shift notes: isolated plots, late delivery and withdrawal verified.");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn retains_only_visible_shift_notes() -> anyhow::Result<()> {
        super::demo().await
    }
}

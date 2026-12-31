//! A community print shop checks a catalog draft before publishing it to its workers.
use anyhow::{Result, ensure};
use stonetread::definition::AgentStore;
use stonetread::definition::{CandidateRef, MemoryAgents};
use stonetread::{prelude::*, testing::ScriptedProvider};

#[tokio::main]
async fn main() -> Result<()> {
    let model = ScriptedProvider::new();
    let validator = Runtime::builder()
        .model_provider(model.clone())
        .catalog(
            AgentCatalog::builder()
                .model("studio", "scripted", "demo")
                .build()?,
        )
        .build_validator()
        .await?;
    let store = MemoryAgents::new();
    let editor = Author::user("editor");
    let press = AgentSpec::from_yaml(
        "key: press\nmodel: studio\ndescription: Estimate paper usage\ninstructions: Count sheets",
    )?;
    let press = validator.check(press).await?;
    // In a larger catalog these summaries come from one authorized batch read.
    let direct = vec![CandidateRef {
        key: press.spec().key.clone(),
        revision: "deployment-1".into(),
        description: press.spec().description.clone(),
    }];
    let spec = AgentSpec::from_yaml(
        "key: desk\nmodel: studio\ninstructions: Plan a print run\nsubagents: [{key: press}]",
    )?;
    let checked = validator.check_with_candidates(spec, direct).await?;
    ensure!(checked.resources().subagents.len() == 1);
    let batch = vec![press, checked];
    let saved = store.install(batch.clone(), &editor).await?;
    // A second worker reuses the same immutable release, in the same order.
    ensure!(store.install(batch, &editor).await? == saved);
    let row = &saved[1];
    ensure!(model.requests().is_empty());
    println!(
        "Published {} revision {} without a worker",
        row.spec.key, row.revision
    );
    Ok(())
}

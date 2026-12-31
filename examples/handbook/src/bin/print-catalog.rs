//! A community print shop checks a catalog draft before publishing it to its workers.
use anyhow::{Result, ensure};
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
    let saved = store.create(validator.check(press).await?, &editor).await?;
    // In a larger catalog these summaries come from one authorized batch read.
    let direct = vec![CandidateRef {
        key: saved.spec.key,
        revision: saved.revision,
        description: saved.spec.description,
    }];
    let spec = AgentSpec::from_yaml(
        "key: desk\nmodel: studio\ninstructions: Plan a print run\nsubagents: [{key: press}]",
    )?;
    let checked = validator.check_with_candidates(spec, direct).await?;
    ensure!(checked.uses().subagents.len() == 1);
    let row = store.create(checked, &editor).await?;
    ensure!(model.requests().is_empty());
    println!(
        "Published {} revision {} without a worker",
        row.spec.key, row.revision
    );
    Ok(())
}

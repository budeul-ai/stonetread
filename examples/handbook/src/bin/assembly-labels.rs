//! A parcel desk reads one dispatch slip for the definition, policy and language layer.
use anyhow::{Result, ensure};
use std::sync::Arc;
use stonetread::{
    Instruction, ResolveError, RunStart,
    definition::{AgentLayer, AgentRead, AgentSource, RunDefinitionRead, StoredAgent},
};
use stonetread::{prelude::*, testing::ScriptedProvider};

struct ParcelDesk;
struct Slip {
    language: &'static str,
    lane: &'static str,
}

fn slip(start: &RunStart) -> Result<Arc<Slip>, ResolveError> {
    start
        .assembly_data()
        .ok_or_else(|| ResolveError::new("missing dispatch slip"))
}

impl AgentSource for ParcelDesk {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        Box::pin(async move {
            if key != "labels" {
                return Ok(None);
            }
            let spec = AgentSpec::from_yaml(
                "key: labels\nmodel: {provider: scripted, name: writer}\ninstructions: Write a label.",
            )?;
            Ok(Some(StoredAgent {
                spec,
                revision: "1".into(),
            }))
        })
    }

    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move {
            let Some(agent) = self.get(start.agent()).await? else {
                return Ok(None);
            };
            // Look up this run's original order once. Never share credentials or a previous decision.
            start.set_assembly_data(Slip {
                language: "English",
                lane: "local",
            })?;
            Ok(Some(agent.into()))
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = ScriptedProvider::new().then_text("Local delivery");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent_source(ParcelDesk)
        .agent_policy(|start, uses| async move {
            if slip(&start)?.lane == "local" && uses.members.is_empty() {
                return Ok(());
            }
            Err(ResolveError::new("check the dispatch lane"))
        })
        .source_layer(|start, _| async move {
            let language = slip(&start)?.language;
            Ok(AgentLayer::new()
                .instruction(Instruction::new("label", format!("Print in {language}."))))
        })
        .model_provider(model.clone())
        .build()
        .await?;
    let request = RunRequest::threadless("labels").message(Message::user("Label this parcel."));
    let reply = rt.run(request).await?.wait().await?;
    ensure!(
        model.requests()[0]
            .instructions()
            .contains("Print in English.")
    );
    ensure!(reply.text() == "Local delivery");
    println!("{}", reply.text());
    rt.shutdown().await;
    Ok(())
}

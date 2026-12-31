//! A reading desk keeps public answers by reader and updates published roles.
//! With no arguments this is an offline test using two Runtime lifetimes.
use anyhow::{Context, Result, ensure};
use std::sync::Arc;
use stonetread::{Store, model::ChatMessage, prelude::*, testing::ScriptedProvider};
use stonetread::{TaskStatus, definition::AgentStore, store::MysqlStore};

struct Desk {
    store: Arc<dyn Store>,
    roles: Arc<dyn AgentStore>,
}

fn reference(skill: &str) -> Result<AgentSpec> {
    Ok(AgentSpec::from_yaml(format!(
        "key: guide\nmodel: local\ninstructions: Answer the reader.\nskills: [{skill}]"
    ))?)
}

impl Desk {
    async fn worker(&self, model: &ScriptedProvider, tickets: bool) -> Result<Runtime> {
        let skill = |key: &str| {
            Skill::builder(key)
                .description(key)
                .body(format!("Instructions: {key}"))
                .build()
        };
        let mut catalog = AgentCatalog::builder()
            .model("local", "scripted", "guide")
            .skills([skill("catalog"), skill("summary")]);
        if tickets {
            catalog = catalog.skill(skill("ticket"));
        }
        Ok(Runtime::builder()
            .store(self.store.clone())
            .agent_source(self.roles.clone())
            .catalog(catalog.build()?)
            .model_provider(model.clone())
            .task_lead_policy(|thread, key, by| async move {
                // The host assigns an allowed conversation to each signed-in reader.
                let allowed = (thread.as_str() == "east" && by == Author::user("sam"))
                    || (thread.as_str() == "west" && by == Author::user("lee"));
                Ok((allowed && key.as_str() == "guide").then(Collaboration::new))
            })
            .build()
            .await?)
    }

    async fn publish(&self) -> Result<()> {
        let model = ScriptedProvider::new()
            .then_text("East: 101")
            .then_text("Do not publish")
            .then_text("West: 202")
            .then_text("Summarized");
        let rt = self.worker(&model, false).await?;
        let editor = Author::user("editor");
        let original = self
            .roles
            .create(rt.check_agent(reference("catalog")?).await?, &editor)
            .await?;
        let sam = Author::user("sam");
        let east = ThreadId::from("east");
        let west = ThreadId::from("west");
        let question = Message::user("Find the index").id("first");
        let options = || TaskOptions::new().skill("catalog").publish_result(true);
        let first = rt
            .start_task(
                TaskRequest::for_message(&east, "guide", &sam, question.clone()).options(options()),
            )
            .await?;
        ensure!(first.wait().await?.status == TaskStatus::Completed);
        let replay = rt
            .start_task(
                TaskRequest::for_message(&east, "guide", &sam, question.clone()).options(options()),
            )
            .await?;
        ensure!(first.id() == replay.id());
        ensure!(
            rt.start_task(
                TaskRequest::for_message(
                    &east,
                    "guide",
                    &sam,
                    Message::user("Different").id("first")
                )
                .options(options())
            )
            .await
            .is_err()
        );
        let draft = rt
            .start_task(TaskRequest::new(
                &east,
                "guide",
                &sam,
                "internal",
                "Private note",
            ))
            .await?;
        ensure!(draft.wait().await?.status == TaskStatus::Completed);

        let lee = Author::user("lee");
        ensure!(
            rt.start_task(
                TaskRequest::for_message(&east, "guide", &lee, question.clone()).options(options())
            )
            .await
            .is_err()
        );
        let other = rt
            .start_task(TaskRequest::for_message(&west, "guide", &lee, question).options(options()))
            .await?;
        ensure!(other.wait().await?.status == TaskStatus::Completed);
        ensure!(first.id() != other.id());
        ensure!(rt.task_for_request(&east, "first", &lee).await?.is_none());

        // Switching to a registered skill requires only an AgentStore update.
        let update = rt.check_agent(reference("summary")?).await?;
        let next = self
            .roles
            .update(update, &original.revision, &editor)
            .await?;
        // The editor can inspect the original role without changing the next reader's role.
        let edition = self
            .roles
            .get_revision(&original.spec.key, &original.revision)
            .await?
            .context("initial revision")?;
        ensure!(edition.spec == Some(original.spec) && edition.changed_by == editor.id());
        let second = rt
            .start_task(
                TaskRequest::new(&east, "guide", &sam, "second", "Summarize")
                    .options(TaskOptions::new().inherit_context(true).skill("summary")),
            )
            .await?;
        ensure!(second.id() != first.id());
        ensure!(second.wait().await?.status == TaskStatus::Completed);
        let requests = model.requests();
        ensure!(requests[3].instructions().contains("Instructions: summary"));
        let history = requests[3]
            .messages()
            .iter()
            .map(ChatMessage::text)
            .collect::<Vec<_>>()
            .join("\n");
        ensure!(history.contains("East: 101") && !history.contains("West: 202"));
        ensure!(!history.contains("Do not publish") && !history.contains("Private note"));

        // A new implementation needs a catalog that recognizes it.
        ensure!(rt.check_agent(reference("ticket")?).await.is_err());
        let active = rt
            .lookup_agent(&"guide".into())
            .await?
            .context("existing role")?;
        ensure!(active.revision == next.revision);
        model.assert_done();
        rt.shutdown().await;
        println!("Two readers isolated. One new role revision on the original worker.");
        Ok(())
    }

    async fn reopen(&self) -> Result<()> {
        let model = ScriptedProvider::new().then_text("Ticket ready");
        // No work was running at replacement. Retain the original implementation
        // for any active task that still needs an older revision.
        let rt = self.worker(&model, true).await?;
        let active = rt
            .lookup_agent(&"guide".into())
            .await?
            .context("publish the example first")?;
        let next = rt.check_agent(reference("ticket")?).await?;
        self.roles
            .update(next, &active.revision, &Author::user("editor"))
            .await?;
        let east = ThreadId::from("east");
        let sam = Author::user("sam");
        let old = rt
            .task_for_request(&east, "first", &sam)
            .await?
            .context("original task")?;
        ensure!(old.wait().await?.result.as_deref() == Some("East: 101"));
        let ticket = rt
            .start_task(
                TaskRequest::new(&east, "guide", &sam, "ticket", "Make a ticket")
                    .options(TaskOptions::new().inherit_context(true).skill("ticket")),
            )
            .await?;
        ensure!(ticket.wait().await?.status == TaskStatus::Completed);
        let requests = model.requests();
        ensure!(requests[0].instructions().contains("Instructions: ticket"));
        ensure!(
            requests[0]
                .messages()
                .iter()
                .any(|m| m.text().contains("East: 101"))
        );
        model.assert_done();
        rt.shutdown().await;
        println!("Reopened the first answer and used a newly registered skill.");
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    if let Some(command) = std::env::args().nth(1) {
        ensure!(
            matches!(command.as_str(), "publish" | "reopen"),
            "use publish or reopen"
        );
        let url = std::env::var("DESK_MYSQL_URL")
            .context("provide an empty, dedicated sample database")?;
        let db = MysqlStore::connect(&url).await?;
        if command == "publish" {
            db.migrate().await?;
        }
        let desk = Desk {
            roles: Arc::new(db.agents()),
            store: Arc::new(db),
        };
        return if command == "publish" {
            desk.publish().await
        } else {
            desk.reopen().await
        };
    }
    let db = MemoryStore::new();
    let desk = Desk {
        roles: Arc::new(db.agents()),
        store: Arc::new(db),
    };
    desk.publish().await?;
    desk.reopen().await
}

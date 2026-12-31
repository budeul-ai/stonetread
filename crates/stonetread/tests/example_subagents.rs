//! Sub-agents (docs/design/subagents.md) as an application uses them, with the public API only:
//! a lead agent hands a task to a researcher with `delegate_task`, the application reads the task
//! while the researcher works and what it wrote, and its observer tells the researcher's run
//! apart by `FinishedRun::parent()`.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider, observers_delivered};
use stonetread::{
    ErrorCode, FinishedRun, ObserverError, RunObserver, RunStatus, SubagentContext,
    callbacks::BoxFuture,
};
use stonetread::{Role, SubagentParent};
use support::builder;

/// The application's observer: each finished run's agent and, for a sub-agent's run, the run
/// that handed it the task.
#[derive(Clone, Default)]
struct Finished {
    seen: Arc<Mutex<Vec<Seen>>>,
}

/// A finished run's agent, and the run that handed it its task.
type Seen = (AgentKey, Option<RunId>);

impl RunObserver for Finished {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            let parent = run.parent().map(|parent| parent.run_id().clone());
            self.seen.lock().unwrap().push((run.agent.clone(), parent));
            Ok(())
        })
    }
}

/// The lead: it may hand a task to the researcher, who reads the conversation as background.
fn lead() -> Agent {
    Agent::builder("lead")
        .name("Lead")
        .model("scripted:lead")
        .subagent(
            Subagent::new("researcher")
                .description("Finds sources and sums them up.")
                .context(SubagentContext::Conversation)
                .timeout(Duration::from_mins(10)),
        )
        .build()
        .unwrap()
}

/// A tool of the researcher that notes who handed it the task.
fn cite(noted: Arc<Mutex<Option<SubagentParent>>>) -> Tool {
    Tool::builder("cite")
        .description("Notes a source.")
        .input_schema(json!({ "type": "object", "properties": { "source": { "type": "string" } } }))
        .function(move |cx, _arguments| {
            noted
                .lock()
                .unwrap()
                .clone_from(&cx.subagent_parent().cloned());
            async move { Ok::<_, ToolError>("noted") }
        })
}

/// The application's runtime: the lead, the researcher with its tool, the observer.
async fn runtime(
    provider: &ScriptedProvider,
    tool: Tool,
    finished: Finished,
) -> stonetread::Result<Runtime> {
    builder(&MemoryStore::new(), provider)
        .agent(lead())
        .agent(
            Agent::builder("researcher")
                .name("Researcher")
                .model("scripted:researcher")
                .tool(tool)
                .build()?,
        )
        .observer("app", finished)
        .limits(stonetread::ExecutionLimits {
            subagent_timeout: Duration::from_mins(15),
            max_subagents_per_step: 4,
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
}

#[tokio::test]
async fn a_lead_hands_a_task_to_a_researcher_and_reads_its_answer() -> stonetread::Result<()> {
    let pause = Pause::new();
    let provider = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "delegate_task",
                    json!({ "agent": "researcher", "task": "Find ACME's 2025 revenue, with the source." }),
                ),
                Reply::text("ACME made 10 billion in 2025, says its annual report."),
            ],
        )
        .script(
            "researcher",
            [
                Reply::call("cite", json!({ "source": "annual report" }))
                    .pause_after(0, pause.clone()),
                Reply::text("10 billion, from the 2025 annual report."),
            ],
        );
    let noted = Arc::new(Mutex::new(None));
    let finished = Finished::default();
    let runtime = runtime(&provider, cite(noted.clone()), finished.clone()).await?;
    let thread = ThreadId::generate();
    let minsu = Author::user("minsu").name("Minsu");
    let handle = runtime
        .run(
            RunRequest::new(&thread, "lead")
                .message(Message::user("How much did ACME make in 2025?").author(minsu)),
        )
        .await?;

    // While the researcher works: the conversation's task, and what the researcher holds.
    pause.entered().await;
    let tasks = runtime.subagent_runs(&thread).await?;
    assert_eq!(tasks.len(), 1);
    let task = &tasks[0];
    assert_eq!(task.agent, "researcher");
    assert_eq!(task.parent, handle.run_ref());
    assert_eq!(task.status, Some(RunStatus::Running));
    // The conversation still works while its sub-agent does: it is not idle.
    let activity = runtime.thread_activity(&thread).await?;
    assert!(activity.subagents_pending);
    assert!(!activity.is_idle());
    let held = runtime.run_handle(&task.run).await?.messages().await?;
    assert_eq!(held.len(), 2, "the background, then the task");
    assert_eq!(held[0].message.role, Role::Developer);
    assert!(
        held[0]
            .message
            .content
            .ends_with("[Minsu] How much did ACME make in 2025?")
    );
    assert_eq!(
        held[1].message.content,
        "Find ACME's 2025 revenue, with the source."
    );
    pause.release();

    // `wait` follows the run that handed the task out to the run that read the answer.
    let result = handle.wait().await?;
    assert_eq!(
        result.text(),
        "ACME made 10 billion in 2025, says its annual report."
    );
    let child = runtime.run_handle(&task.run).await?.wait().await?;
    assert_eq!(child.text(), "10 billion, from the 2025 annual report.");
    let noted = noted.lock().unwrap().clone().unwrap();
    assert_eq!(noted.run_id(), &handle.run_ref().run_id);
    assert_eq!(noted.tool_call_id(), &task.tool_call_id);
    assert_eq!(noted.context(), SubagentContext::Conversation);
    let tasks = runtime.subagent_runs(&thread).await?;
    assert_eq!(tasks[0].status, Some(RunStatus::Succeeded));

    // The observer hears of the three runs; only the researcher's has a parent. Then the
    // conversation is idle.
    observers_delivered(&runtime).await?;
    let activity = runtime.thread_activity(&thread).await?;
    assert!(activity.is_idle(), "{activity:?}");
    assert!(
        runtime
            .thread_activity(&ThreadId::generate())
            .await?
            .is_idle()
    );
    let mut seen = finished.seen.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        [
            (AgentKey::from("lead"), None),
            (AgentKey::from("lead"), None),
            (
                AgentKey::from("researcher"),
                Some(handle.run_ref().run_id.clone())
            ),
        ]
    );

    // A conversation's run is read with `stored_messages`.
    let refused = handle.messages().await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn the_builder_refuses_settings_out_of_range_and_the_engines_observer_name() {
    let provider = ScriptedProvider::new();
    let refusals = [
        builder(&MemoryStore::new(), &provider)
            .limits(stonetread::ExecutionLimits {
                max_subagents_per_step: 0,
                ..stonetread::ExecutionLimits::default()
            })
            .build()
            .await,
        builder(&MemoryStore::new(), &provider)
            .limits(stonetread::ExecutionLimits {
                max_subagents_per_step: 65,
                ..stonetread::ExecutionLimits::default()
            })
            .build()
            .await,
        builder(&MemoryStore::new(), &provider)
            .limits(stonetread::ExecutionLimits {
                subagent_timeout: Duration::from_millis(500),
                ..stonetread::ExecutionLimits::default()
            })
            .build()
            .await,
        builder(&MemoryStore::new(), &provider)
            .observer("stonetread.mine", Finished::default())
            .build()
            .await,
    ];
    for refused in refusals {
        assert_eq!(refused.err().unwrap().code(), ErrorCode::InvalidArgument);
    }
    // An agent cannot name a sub-agent twice.
    let twice = Agent::builder("lead")
        .model("scripted:lead")
        .subagent(Subagent::new("researcher").description("One."))
        .subagent(Subagent::new("researcher").description("Two."))
        .build();
    assert_eq!(twice.unwrap_err().code(), ErrorCode::InvalidArgument);
}

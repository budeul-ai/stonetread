//! Original request data is shared for exactly one dynamic assembly.
use std::{
    panic::{RefUnwindSafe, UnwindSafe},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::{
    Outcome, ResolveError, RunStart,
    definition::{AgentLayer, AgentRead, AgentSource, RunDefinitionRead, StoredAgent},
};
use stonetread::{
    Toolset,
    prelude::*,
    testing::{ScriptedProvider, run_start},
};
use tokio::sync::Barrier;

struct Order {
    id: RunId,
    marker: &'static str,
}

struct Orders {
    barrier: Barrier,
    starts: Mutex<Vec<RunStart>>,
}

fn original(start: &RunStart) -> Result<(), ResolveError> {
    if start.set_assembly_data(5_u8).is_ok() || start.assembly_data::<u8>().is_some() {
        return Err(ResolveError::new("assembly slot still writable"));
    }
    if start.agent() == "empty" {
        assert!(start.assembly_data::<Order>().is_none());
    } else {
        let order = start.assembly_data::<Order>().expect("order");
        assert_eq!(&order.id, start.run_id());
        assert!(!format!("{start:?}").contains(order.marker));
    }
    Ok(())
}

impl AgentSource for Orders {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        Box::pin(async move {
            let tools = if key == "review" {
                "tools: [{use: print, approval: true}]"
            } else {
                "toolsets: [inventory]"
            };
            let spec = AgentSpec::from_yaml(format!(
                "key: {key}\nmodel: desk\ninstructions: advise\n{tools}"
            ))?;
            Ok(Some(StoredAgent {
                spec,
                revision: "v1".into(),
            }))
        })
    }

    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move {
            self.starts.lock().expect("history").push(start.clone());
            assert!(start.assembly_data::<Order>().is_none());
            if start.agent() != "empty" {
                start.set_assembly_data(Order {
                    id: start.run_id().clone(),
                    marker: "internal_order_reference",
                })?;
                assert!(start.set_assembly_data(false).is_err());
            }
            match start.agent().as_str() {
                "parallel" => {
                    self.barrier.wait().await;
                }
                "cancelled" => std::future::pending::<()>().await,
                _ => {}
            }
            Ok(self.get(start.agent()).await?.map(Into::into))
        })
    }
}

#[tokio::test]
async fn only_one_assembly_can_read_the_original_and_policy_still_runs() -> anyhow::Result<()> {
    fn assert_traits<T: Send + Sync + UnwindSafe + RefUnwindSafe>() {}
    assert_traits::<RunStart>();
    let detached = run_start("order", &"unrelated".into());
    assert!(detached.set_assembly_data(true).is_err());
    let orders = Arc::new(Orders {
        barrier: Barrier::new(2),
        starts: Mutex::new(vec![]),
    });
    let model = ScriptedProvider::new()
        .then_text("ok")
        .then_text("ok")
        .then_text("ok");
    let connects = Arc::new(AtomicUsize::new(0));
    let seen = connects.clone();
    let catalog = AgentCatalog::builder()
        .model("desk", "scripted", "desk")
        .toolset_provider("inventory", move |request| {
            let seen = seen.clone();
            async move {
                original(&request.start)?;
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(None::<Arc<dyn Toolset>>)
            }
        })
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .catalog(catalog)
        .agent_source(orders.clone())
        .model_provider(model.clone())
        .agent_policy(|start, uses| async move {
            original(&start)?;
            if uses.tools.contains("restricted") {
                return Err(ResolveError::new("added tool is forbidden"));
            }
            Ok(())
        })
        .source_layer(|start, _| async move {
            original(&start)?;
            let mut layer = AgentLayer::new();
            if start.agent() == "changed" {
                layer = layer.tool(
                    Tool::builder("restricted")
                        .function(|_, _| async { Ok("no") })
                        .open(),
                );
            }
            Ok(layer)
        })
        .limits(stonetread::ExecutionLimits {
            hook_timeout: Some(Duration::from_secs(3)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await?;
    let run = async |name: &'static str| -> anyhow::Result<RunResult> {
        Ok(rt
            .run(RunRequest::threadless(name).message(Message::user("help")))
            .await?
            .wait()
            .await?)
    };
    let (a, b) = tokio::try_join!(run("parallel"), run("parallel"))?;
    assert_eq!(a.text(), "ok");
    assert_eq!(b.text(), "ok");
    assert_eq!(run("empty").await?.text(), "ok");
    assert!(matches!(run("changed").await?.outcome, Outcome::Failed(_)));
    assert_eq!(connects.load(Ordering::SeqCst), 3);
    let handle = rt
        .run(RunRequest::threadless("cancelled").message(Message::user("help")))
        .await?;
    tokio::time::timeout(Duration::from_secs(2), async {
        while orders.starts.lock().expect("history").len() < 5 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    handle.cancel().await?;
    assert!(matches!(handle.wait().await?.outcome, Outcome::Cancelled));
    model.assert_done();
    rt.shutdown().await;
    let starts = orders.starts.lock().expect("history");
    assert_eq!(starts.len(), 5);
    assert_ne!(starts[0].run_id(), starts[1].run_id());
    for start in &*starts {
        assert!(start.assembly_data::<Order>().is_none());
        assert!(start.set_assembly_data("too late").is_err());
    }
    Ok(())
}

#[tokio::test]
async fn approving_after_revocation_reloads_the_order_and_rechecks_policy() -> anyhow::Result<()> {
    use std::sync::atomic::AtomicBool;
    let calls = Arc::new(AtomicUsize::new(0));
    let sent = calls.clone();
    let tool = Tool::builder("print")
        .function(move |_, _| {
            sent.fetch_add(1, Ordering::SeqCst);
            async { Ok("sent") }
        })
        .open();
    let model = ScriptedProvider::new().then_call("print", serde_json::json!({}));
    let orders = Arc::new(Orders {
        barrier: Barrier::new(1),
        starts: Mutex::new(vec![]),
    });
    let revoked = Arc::new(AtomicBool::new(false));
    let status = revoked.clone();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .catalog(
            AgentCatalog::builder()
                .model("desk", "scripted", "desk")
                .tool(tool)
                .build()?,
        )
        .agent_source(orders.clone())
        .agent_policy(move |start, _| {
            let status = status.clone();
            async move {
                original(&start)?;
                if status.load(Ordering::SeqCst) {
                    return Err(ResolveError::new("revoked"));
                }
                Ok(())
            }
        })
        .model_provider(model.clone())
        .may_answer(|_, _, _| async { true })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let who = Author::user("reviewer");
    let run = rt
        .run(
            RunRequest::new(&thread, "review")
                .message(Message::user("approve"))
                .requested_by(who.clone()),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(questions) = run.outcome else {
        panic!("expected approval")
    };
    assert!(
        orders.starts.lock().expect("history")[0]
            .assembly_data::<Order>()
            .is_none()
    );
    revoked.store(true, Ordering::SeqCst);
    let resumed = rt
        .answer(&thread, [Answer::approve(&questions[0].id)], &who)
        .await?
        .wait()
        .await?;
    assert!(matches!(resumed.outcome, Outcome::Failed(_)));
    assert_eq!(orders.starts.lock().expect("history").len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

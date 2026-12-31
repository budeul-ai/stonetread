//! Alter only reads made during a specific inspection. Execution, approvals
//! and restarts use normal runtime calls and genuine committed rows.
use super::*;
use stonetread::store::{RunRecord, StoreFuture, ToolCallQuery, ToolCallRecord};
use stonetread::{RunStart, RunStatus, callbacks::BoxFuture};

#[derive(Clone, Copy, Debug)]
enum Fault {
    MissingParent,
    UnrelatedDispatch,
    WrongRequester,
    Cycle,
    StaleWorker,
    WrongStart,
    WrongArguments,
    MissingSnapshot,
    DamagedInput,
    FailedRead,
    Sibling,
}

tokio::task_local!(static FAULT: Fault);

struct Proxy {
    reads: Reads,
}
struct Reads(MemoryStore);
impl std::ops::Deref for Reads {
    type Target = MemoryStore;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Store for Proxy {
    stonetread::forward_store_methods!((reads);
        event_writes, run_state, sweeps, observers, grants, thread_admin, reads,
        maintenance, event_pages
    );
}
impl Reads {
    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        Box::pin(async move {
            let Some(mut row) = self.0.run(run).await? else {
                return Ok(None);
            };
            let middle = row.status.is_finished() && row.continues.is_some();
            match FAULT.try_with(|fault| *fault) {
                Ok(Fault::MissingParent) if middle => return Ok(None),
                Ok(Fault::UnrelatedDispatch) if middle => {
                    row.request.dispatch_id = Some("other-job".into());
                }
                Ok(Fault::WrongRequester) if middle => {
                    row.requested_by = Some(Author::user("other"));
                }
                Ok(Fault::Cycle) if middle => row.continues = Some(run.run_id.clone()),
                Ok(Fault::MissingSnapshot) if row.continues.is_none() => row.agent_snapshot = None,
                Ok(Fault::StaleWorker) if row.status == RunStatus::Running => row.attempt += 1,
                _ => {}
            }
            Ok(Some(row))
        })
    }

    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        Box::pin(async move {
            let mut rows = self.0.tool_calls(query).await?;
            for row in &mut rows {
                match FAULT.try_with(|fault| *fault) {
                    Ok(Fault::WrongStart) if query.ids.is_some() => row.retries += 1,
                    Ok(Fault::WrongArguments) if query.ids.is_some() => {
                        "{}".clone_into(&mut row.arguments);
                    }
                    Ok(Fault::DamagedInput) if query.ids.is_none() => {
                        "{".clone_into(&mut row.arguments);
                    }
                    Ok(Fault::FailedRead) if query.ids.is_none() => {
                        return Err(stonetread::Error::store("sensitive store details"));
                    }
                    Ok(Fault::Sibling) if query.ids.is_none() => {
                        row.run_id = "sibling".into();
                        "{".clone_into(&mut row.arguments);
                    }
                    _ => {}
                }
            }
            Ok(rows)
        })
    }
}

struct Rack {
    account: &'static str,
    owner: Author,
    log: Trace,
}
const MEMBER: &str = "rack__reserve";

impl Toolset for Rack {
    fn name(&self) -> &'static str {
        "rack"
    }
    fn account(&self) -> Option<&str> {
        Some(self.account)
    }
    fn account_owner(&self) -> Option<&Author> {
        Some(&self.owner)
    }
    fn list_tools<'a>(
        &'a self,
        _: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            Ok(ToolsetListing::new([ToolsetTool::builder(NAME)
                .input_schema(json!({"type":"object"}))
                .build()]))
        })
    }
    fn gate(&self, _: &ToolsetTool, _: &Value, _: &ToolContext) -> PermissionDecision {
        PermissionDecision::Open
    }
    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            let args = &call.arguments;
            assert!(cx.inspect_attempt(&call.tool, args).await.is_err());
            let info = cx.inspect_attempt(MEMBER, args).await.unwrap();
            if self.log.attempts().is_empty() {
                self.log.0.lock().unwrap().push((cx.clone(), info));
                cx.forbid_unknown_retry();
                return Err(ToolsetCallError::Unknown("lost reply".into()));
            }
            if info.prior_unknown {
                // The current start does not require reading a previous call,
                // even if a tool from the same request did not return a result.
                for fault in [Fault::FailedRead, Fault::MissingParent, Fault::DamagedInput] {
                    let start = FAULT
                        .scope(fault, cx.inspect_admission(MEMBER, args))
                        .await
                        .unwrap();
                    assert_eq!(start, info.admission);
                }
                for fault in [Fault::StaleWorker, Fault::WrongStart, Fault::WrongArguments] {
                    assert!(
                        FAULT
                            .scope(fault, cx.inspect_admission(MEMBER, args))
                            .await
                            .is_err()
                    );
                }
                for fault in [
                    Fault::MissingParent,
                    Fault::UnrelatedDispatch,
                    Fault::Cycle,
                    Fault::WrongRequester,
                    Fault::StaleWorker,
                    Fault::WrongStart,
                    Fault::WrongArguments,
                    Fault::MissingSnapshot,
                    Fault::DamagedInput,
                    Fault::FailedRead,
                ] {
                    let error = FAULT
                        .scope(fault, cx.inspect_attempt(MEMBER, args))
                        .await
                        .unwrap_err();
                    assert!(!error.message().contains("sensitive"));
                }
                let other = FAULT
                    .scope(Fault::Sibling, cx.inspect_attempt(MEMBER, args))
                    .await
                    .unwrap();
                assert!(!other.prior_unknown);
            }
            self.log.0.lock().unwrap().push((cx.clone(), info));
            Ok(ToolsetOutput::new("inspected"))
        })
    }
}

#[tokio::test]
async fn toolset_history_crosses_two_approvals_only_for_the_same_owner_and_account()
-> anyhow::Result<()> {
    for (account, owner_id, prior) in [("A", "pat", true), ("B", "pat", false), ("A", "jo", false)]
    {
        let log = Trace::default();
        let model = ScriptedProvider::new()
            .then_call(MEMBER, input())
            .then_call("advance", json!({}))
            .then_call("advance", json!({}))
            .then_call(MEMBER, input())
            .then_text("Done");
        let store: Arc<dyn Store> = Arc::new(Proxy {
            reads: Reads(MemoryStore::new()),
        });
        let station = |a, who| {
            let step = Tool::builder("advance")
                .function(|_, _| async { Ok::<_, ToolError>("next") })
                .approval();
            Agent::builder("desk")
                .model("scripted")
                .toolset(Rack {
                    account: a,
                    owner: Author::user(who),
                    log: log.clone(),
                })
                .tool(step)
                .build()
        };
        let thread = ThreadId::generate();
        let first = runtime(store.clone(), &model, station("A", "pat")?)
            .build()
            .await?;
        let mut result = first.run(request(&thread)).await?.wait().await?;
        first.shutdown().await;
        let second = runtime(store, &model, station(account, owner_id)?)
            .build()
            .await?;
        for _ in 0..2 {
            let Outcome::Interrupted(asks) = &result.outcome else {
                panic!("expected advance")
            };
            assert_eq!(asks[0].tool.as_deref(), Some("advance"));
            result = second
                .answer(&thread, [Answer::approve(&asks[0].id)], &owner())
                .await?
                .wait()
                .await?;
        }
        assert_eq!(result.outcome, Outcome::Succeeded);
        assert_eq!(
            log.attempts()
                .iter()
                .map(|a| a.prior_unknown)
                .collect::<Vec<_>>(),
            [false, prior]
        );
        second.shutdown().await;
        model.assert_done();
    }
    Ok(())
}

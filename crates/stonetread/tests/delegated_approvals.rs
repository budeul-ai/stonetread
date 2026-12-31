//! Delegated approvals through the public SDK. The MySQL cases use a second
//! connection pool for reconnects and competing answers.

#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{AgentBuilder, ClockOffset, RuntimeBuilder, Store, ToolCallStatus};
use stonetread::{CallOrigin, PendingQuestion, Remember, TaskSnapshot, TaskStatus, ToolCallId};
use stonetread_store::testing::TestDatabase;

mod support;

#[derive(Debug, Clone)]
struct Delivery {
    call: ToolCallId,
    to: String,
    origin: CallOrigin,
    requester: Option<Author>,
    approved_by: Option<Author>,
    input: Option<Value>,
}

struct App {
    store: Arc<dyn Store>,
    peer: Arc<dyn Store>,
    clock: ClockOffset,
    thread: ThreadId,
    user: Author,
    model: ScriptedProvider,
    deliveries: Arc<Mutex<Vec<Delivery>>>,
}

impl App {
    fn new(store: Arc<dyn Store>, peer: Arc<dyn Store>, clock: ClockOffset) -> Self {
        Self {
            store,
            peer,
            clock,
            thread: ThreadId::generate(),
            user: Author::user("sam"),
            model: ScriptedProvider::new(),
            deliveries: Arc::default(),
        }
    }

    fn builder(&self, store: &Arc<dyn Store>) -> RuntimeBuilder {
        Runtime::builder()
            .store(store.clone())
            .clock(self.clock.clone())
            .model_provider(self.model.clone())
            .worker(crate::support::test_worker())
            .delegated_approvals(true)
            .agent(
                agent("mail")
                    .collaboration(Collaboration::new())
                    .tool(self.send_tool())
                    .build()
                    .unwrap(),
            )
    }

    fn send_tool(&self) -> Tool {
        let sent = self.deliveries.clone();
        let thread = self.thread.clone();
        Tool::builder("send")
            .description("Send one message.")
            .input_schema(json!({
                "type": "object", "properties": {"to":{"type":"string"}}, "required": ["to"]
            }))
            .function(move |cx, args| {
                sent.lock().unwrap().push(Delivery {
                    call: cx.tool_call_id().clone(),
                    to: args["to"].as_str().unwrap().into(),
                    origin: cx.origin().clone(),
                    requester: cx.requested_by().cloned(),
                    approved_by: cx.approved_by().cloned(),
                    input: cx.input().cloned(),
                });
                async move { Ok::<_, ToolError>("delivered") }
            })
            .gate(move |args, cx| {
                if cx.origin().thread.as_ref() != Some(&thread)
                    || !cx.origin().is_delegated()
                    || cx.conversation_id().is_some()
                {
                    return PermissionDecision::deny("unexpected origin");
                }
                if args["to"] == "input" {
                    return PermissionDecision::input("Subject?", json!({"type":"string"}));
                }
                PermissionDecision::approval("Send?")
                    .remember("mail.send")
                    .upto(Remember::Always)
            })
    }

    fn script(&self, name: &str, replies: impl IntoIterator<Item = Reply>) {
        for reply in replies {
            self.model.queue_for(name, reply);
        }
    }

    fn sent(&self) -> Vec<Delivery> {
        self.deliveries.lock().unwrap().clone()
    }

    async fn task(&self, rt: &Runtime, id: &str, options: TaskOptions) -> TaskHandle {
        rt.start_task(
            stonetread::TaskRequest::new(&self.thread, "mail", &self.user, id, "Send mail")
                .options(options),
        )
        .await
        .unwrap()
    }

    async fn questions(&self, rt: &Runtime) -> Vec<PendingQuestion> {
        rt.questions_for(&self.thread, &self.user).await.unwrap()
    }

    async fn question(&self, task: &TaskHandle) -> PendingQuestion {
        let mut questions = task.wait_for_questions(&self.user).await.unwrap().unwrap();
        assert_eq!(questions.len(), 1, "{questions:?}");
        questions.pop().unwrap()
    }

    async fn answer(&self, rt: &Runtime, answer: Answer) -> RunHandle {
        rt.answer(&self.thread, [answer], &self.user).await.unwrap()
    }

    async fn finish(self, rt: Runtime) {
        assert_eq!(self.questions(&rt).await, []);
        rt.shutdown().await;
        self.model.assert_done();
    }
}

fn agent(key: &str) -> AgentBuilder {
    Agent::builder(key).model(format!("scripted:{key}"))
}

fn send(to: &str) -> Reply {
    Reply::call("send", json!({"to":to}))
}

async fn completed(task: &TaskHandle) -> TaskSnapshot {
    let done = task.wait().await.unwrap();
    assert_eq!(done.status, TaskStatus::Completed, "{done:?}");
    done
}

macro_rules! both {
    ($($case:ident),* $(,)?) => { both!("st_delegated"; $($case),*); };
    ($prefix:literal; $($case:ident),* $(,)?) => {$(
        mod $case {
            use super::*;

            #[tokio::test]
            async fn memory() {
                let clock = ClockOffset::new();
                let store = Arc::new(MemoryStore::with_clock(clock.clone()));
                let app = App::new(store.clone(), store, clock);
                tokio::time::timeout(Duration::from_secs(30), Box::pin(super::$case(app)))
                    .await.unwrap();
            }

            #[tokio::test]
            #[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
            async fn mysql() {
                let Some(db) = TestDatabase::create($prefix).await else { return; };
                let app = App::new(Arc::new(db.store()), Arc::new(db.second_store().await), db.clock().clone());
                tokio::time::timeout(Duration::from_secs(60), Box::pin(super::$case(app)))
                    .await.unwrap();
            }
        }
    )*};
}

#[path = "delegated_approvals/keyed.rs"]
mod keyed;

#[path = "delegated_approvals/permissions.rs"]
mod permissions;

#[path = "delegated_approvals/tasks.rs"]
mod tasks;

#[path = "delegated_approvals/subagents.rs"]
mod subagents;

#[path = "delegated_approvals/outcomes.rs"]
mod outcomes;

#[path = "delegated_approvals/lookup.rs"]
mod lookup;

#[path = "delegated_approvals/resources.rs"]
mod resources;

#[path = "delegated_approvals/timing.rs"]
mod timing;

#[path = "delegated_approvals/observers.rs"]
mod observers;

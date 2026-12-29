//! Exercise the opt-in conversation API at a non-root mount.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request},
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::{prelude::*, testing::ScriptedProvider};
use stonetread_admin::{RunAction, RunApi};
use tower::ServiceExt;

async fn app(
    store: MemoryStore,
    model: ScriptedProvider,
    calls: Arc<AtomicUsize>,
) -> (Runtime, Router) {
    let catalog = AgentCatalog::builder()
        .model("local", "scripted", "offline")
        .tool(
            Tool::builder("record")
                .description("Record the demo")
                .function(move |_, _| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Ok("done") }
                })
                .open(),
        )
        .build()
        .unwrap();
    let runtime = Runtime::builder()
        .agent_source(store.agents())
        .store(store)
        .catalog(catalog)
        .agent_policy(|s, _| async move {
            if s.requested_by() == Some(&Author::user("caller")) {
                Ok(())
            } else {
                Err(ResolveError::new("wrong caller"))
            }
        })
        .model_provider(model)
        .build()
        .await
        .unwrap();
    let server = RunApi::new(runtime.clone(), |h, action| async move {
        if action.thread().as_str() == "private"
            || h.get("authorization").is_none_or(|v| v != "caller")
        {
            return None;
        }
        if let RunAction::Start { agent, .. } = &action
            && agent.as_str() == "restricted"
        {
            return None;
        }
        Some(Author::user("caller"))
    })
    .unwrap();
    (runtime, Router::new().nest("/api", server.router()))
}

async fn request(app: &Router, url: &str, body: Option<Value>, role: &str) -> (u16, Value) {
    let req = Request::builder()
        .uri(format!("/api/{url}"))
        .method(if body.is_some() {
            Method::POST
        } else {
            Method::GET
        })
        .header("content-type", "application/json")
        .header("authorization", role)
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.headers()["cache-control"], "no-store");
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn post(app: &Router, url: &str, body: Value, expected: u16) -> Value {
    let (status, result) = request(app, url, Some(body), "caller").await;
    assert_eq!(status, expected, "{result}");
    result
}

async fn get(app: &Router, url: &str) -> Value {
    let (status, result) = request(app, url, None, "caller").await;
    assert_eq!(status, 200, "{result}");
    result
}

async fn publish(rt: &Runtime) {
    let s=AgentSpec::from_yaml("key: ops\nmodel: local\ninstructions: private-prompt\ntools: [{use: record, approval: true}]").unwrap();
    let checked = rt.check_agent(s).await.unwrap();
    rt.agent_source()
        .unwrap()
        .writable_store()
        .unwrap()
        .create(checked, &Author::user("editor"))
        .await
        .unwrap();
}

async fn settle(rt: &Runtime, thread: &str, run: &Value) {
    let addr = RunRef::new(thread, run["runId"].as_str().unwrap());
    let handle = rt.run_handle(&addr).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), handle.wait())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_saved_definition_can_resume_on_a_different_runtime() {
    let store = MemoryStore::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let initial = ScriptedProvider::new().then_call("record", json!({}));
    let (rt, router) = app(store.clone(), initial, calls.clone()).await;
    publish(&rt).await;
    let created = post(&router, "threads", json!({"agent":"ops"}), 201).await;
    let id = created["threadId"].as_str().unwrap();
    let thread = format!("threads/{id}");
    assert_eq!(get(&router, &thread).await["messages"], json!([]));
    let start = format!("{thread}/runs");
    let message = json!({"agent":"ops","message":"record this","requestId":"message-1"});
    let first = post(&router, &start, message.clone(), 202).await;
    assert_eq!(first["replayed"], false);
    settle(&rt, id, &first).await;
    let run = format!("{start}/{}", first["runId"].as_str().unwrap());
    let paused = get(&router, &run).await;
    assert_eq!(paused["status"], "interrupted");
    assert_eq!(paused["toolCalls"][0]["status"], "awaiting_approval");
    assert_eq!(paused["definitionRevision"], "1");
    assert!(!paused.to_string().contains("private-prompt"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    rt.shutdown().await;
    drop(router);
    drop(rt);

    let (rt, router) = app(
        store,
        ScriptedProvider::new().then_text("recorded"),
        calls.clone(),
    )
    .await;
    let retry = post(&router, &start, message, 202).await;
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["runId"], first["runId"]);
    let q = &paused["pendingQuestions"][0];
    assert_eq!(q["requestedBy"]["id"], "user:caller");
    assert_eq!(get(&router, &thread).await["pendingQuestions"][0], *q);
    let answer = json!({"answers":[{"kind":"approve","questionId":q["id"]}]});
    let resume = format!("{run}/resume");
    assert_eq!(
        request(&router, &resume, Some(answer.clone()), "editor")
            .await
            .0,
        403
    );
    let (a, b) = tokio::join!(
        request(&router, &resume, Some(answer.clone()), "caller"),
        request(&router, &resume, Some(answer), "caller")
    );
    let ((202, next), (409, other)) = (if a.0 == 202 { (a, b) } else { (b, a) }) else {
        panic!("one answer must win")
    };
    assert_eq!(other["code"], "QUESTION_NOT_PENDING");
    assert_ne!(next["runId"], first["runId"]);
    assert_eq!(next["continues"], first["runId"]);
    settle(&rt, id, &next).await;
    let finished = get(
        &router,
        &format!("{start}/{}", next["runId"].as_str().unwrap()),
    )
    .await;
    assert_eq!(finished["status"], "succeeded");
    assert_eq!(finished["text"], "recorded");
    assert_eq!(
        get(&router, &run).await["toolCalls"][0]["status"],
        "succeeded"
    );
    assert_eq!(finished["continues"], first["runId"]);
    assert_eq!(get(&router, &run).await["continuedBy"], next["runId"]);
    assert_eq!(get(&router, &thread).await["pendingQuestions"], json!([]));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    rt.shutdown().await;
}

#[tokio::test]
async fn creation_and_submission_require_live_access_and_a_published_agent() {
    let (rt, router) = app(MemoryStore::new(), ScriptedProvider::new(), Arc::default()).await;
    assert_eq!(
        request(&router, "threads/private", None, "caller").await.0,
        403
    );
    assert_eq!(
        request(&router, "threads/missing", None, "caller").await.0,
        404
    );
    post(&router, "threads", json!({"agent":"missing"}), 404).await;
    publish(&rt).await;
    let c = post(&router, "threads", json!({"agent":"ops"}), 201).await;
    let id = c["threadId"].as_str().unwrap();
    let path = format!("threads/{id}/runs");
    let msg = json!({"agent":"ops","message":"go","requestId":"event-1","requestedBy":"admin"});
    post(&router, &path, msg, 400).await;
    let delivery = |key: &str| json!({"agent":key,"message":"go","requestId":"event-1"});
    post(&router, &path, delivery("restricted"), 403).await;
    post(&router, &path, delivery("not-registered"), 404).await;
    assert_eq!(
        get(&router, &format!("threads/{id}")).await["messages"],
        json!([])
    );
    rt.delete_thread(&ThreadId::from(id)).await.unwrap();
    post(&router, &path, delivery("ops"), 404).await;
    rt.shutdown().await;
}

#[tokio::test]
async fn agent_preflight_obeys_the_runtime_hook_timeout() {
    use std::time::Duration;
    struct Slow;
    impl stonetread::AgentSource for Slow {
        fn get<'a>(&'a self, _: &'a AgentKey) -> stonetread::AgentRead<'a> {
            Box::pin(std::future::pending())
        }
    }
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent_source(Slow)
        .model_provider(ScriptedProvider::new())
        .hook_timeout(Duration::from_millis(100))
        .build()
        .await
        .unwrap();
    let api = RunApi::new(rt.clone(), |_, _| async { Some(Author::user("caller")) }).unwrap();
    let server = Router::new().nest("/api", api.router());
    let (status, body) = tokio::time::timeout(
        Duration::from_secs(2),
        request(&server, "threads", Some(json!({"agent":"slow"})), "caller"),
    )
    .await
    .expect("lookup must not wait forever");
    assert_eq!(status, 503);
    assert_eq!(body, json!({"code":"STORE_FAILED","issues":null}));
    rt.shutdown().await;
}

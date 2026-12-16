//! Exercise a mounted router with real SDK state and per-request authorization.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
};
use serde_json::{Value, json};
use stonetread::{prelude::*, testing::ScriptedProvider};
use stonetread_admin::{Access, Admin};
use tower::ServiceExt;

const INPUT: &str = "key: notes\nmodel: local\ninstructions: first\n";
fn auth(mut headers: HeaderMap) -> std::future::Ready<Option<Access>> {
    std::future::ready(
        match headers
            .remove("authorization")
            .as_ref()
            .and_then(|v| v.to_str().ok())
        {
            Some("editor") => Some(
                Access::read(Author::new("user:editor"))
                    .edit()
                    .delete()
                    .test(),
            ),
            Some("reader") => Some(Access::read(Author::new("user:reader"))),
            _ => None,
        },
    )
}
async fn runtime() -> Runtime {
    let store = MemoryStore::new();
    Runtime::builder()
        .store(store.clone())
        .agent_source(store.agents())
        .catalog(
            Catalog::builder()
                .model("local", "scripted", "offline")
                .build()
                .unwrap(),
        )
        .model_provider(ScriptedProvider::new())
        .build()
        .await
        .unwrap()
}
async fn send(
    app: &Router,
    method: &str,
    path: &str,
    auth: &str,
    body: &str,
    rev: Option<&str>,
) -> (u16, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/console/api/{path}"))
        .header("content-type", "application/yaml")
        .header("authorization", auth)
        .header("x-stonetread-admin", "1");
    if let Some(rev) = rev {
        request = request.header("if-match", format!("\"{rev}\""));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}
#[tokio::test]
async fn authorization_is_checked_on_every_route_and_revision() {
    let rt = runtime().await;
    let agents = MemoryAgents::new();
    let app = Router::new().nest(
        "/console",
        Admin::new(rt.clone(), agents.clone(), auth)
            .policy(|_, draft| {
                if draft.spec().key.as_str() == "denied" {
                    Err(AgentSpecError::one("key", "RESTRICTED", "reserved"))
                } else {
                    Ok(())
                }
            })
            .test_with(|who, row, msg| async move {
                Ok(format!("{} {} {}", who.id(), row.spec.instructions, msg))
            })
            .router(),
    );
    check_permissions(&app).await;
    assert_eq!(agents.list(None, 1).await.unwrap().len(), 0);
    assert_eq!(
        send(&app, "POST", "agents", "editor", INPUT, None).await.0,
        201
    );
    assert_eq!(
        send(&app, "POST", "agents", "editor", INPUT, None).await.0,
        409
    );
    let route = "agent?key=notes";
    let edited = INPUT.replace("first", "second");
    assert_eq!(
        send(&app, "PUT", route, "editor", &edited, None).await.0,
        428
    );
    assert_eq!(
        send(&app, "PUT", route, "reader", &edited, Some("1"))
            .await
            .0,
        403
    );
    assert_eq!(
        send(&app, "PUT", route, "editor", &edited, Some("1"))
            .await
            .1["revision"],
        "2"
    );
    assert_eq!(
        send(&app, "PUT", route, "editor", INPUT, Some("1")).await.0,
        409
    );
    assert_eq!(
        send(&app, "POST", "test?key=notes", "editor", "hello", Some("1"))
            .await
            .0,
        409
    );
    assert_eq!(
        send(&app, "POST", "test?key=notes", "editor", "hello", Some("2"))
            .await
            .1["text"],
        "user:editor second hello"
    );
    assert_eq!(
        send(&app, "DELETE", route, "reader", "", Some("2")).await.0,
        403
    );
    assert_eq!(
        send(&app, "DELETE", route, "editor", "", Some("2")).await.0,
        204
    );
    assert_eq!(send(&app, "GET", route, "editor", "", None).await.0, 404);
    let history = send(&app, "GET", "history?key=notes", "reader", "", None)
        .await
        .1;
    assert_eq!(history["items"][0]["spec"], Value::Null);
    assert_eq!(history["items"][1]["changed_by"], "user:editor");
    assert_eq!(history["items"][2]["revision"], "1");
    assert_eq!(
        send(&app, "POST", "agents", "editor", INPUT, None).await.0,
        409
    );
    rt.shutdown().await;
}
#[tokio::test]
async fn read_only_scope_and_protected_identities() {
    let rt = runtime().await;
    let store = MemoryAgents::new();
    let checked = rt
        .check_agent(AgentSpec::from_yaml(INPUT).unwrap())
        .await
        .unwrap();
    store
        .create(checked, &Author::user("editor"))
        .await
        .unwrap();
    let readonly = Router::new().nest(
        "/console",
        Admin::read_only(rt.clone(), store.clone(), vec![], auth).router(),
    );
    assert_eq!(
        send(&readonly, "GET", "agents", "editor", "", None).await.1["items"],
        json!([])
    );
    assert_eq!(
        send(&readonly, "GET", "agent?key=notes", "editor", "", None)
            .await
            .0,
        404
    );
    assert_eq!(
        send(&readonly, "POST", "agents", "editor", INPUT, None)
            .await
            .0,
        403
    );
    let app = Router::new().nest(
        "/console",
        Admin::new(rt.clone(), store, auth)
            .protect(["notes".into()])
            .router(),
    );
    assert_eq!(
        send(&app, "POST", "test?key=notes", "editor", "go", Some("1"))
            .await
            .0,
        403
    );
    assert_eq!(
        send(&app, "DELETE", "agent?key=notes", "editor", "", Some("1"))
            .await
            .0,
        403
    );
    rt.shutdown().await;
}

async fn check_permissions(app: &Router) {
    let entry = app
        .clone()
        .oneshot(
            Request::get("/console/index.html")
                .header("authorization", "editor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(entry.status(), StatusCode::OK);
    assert!(
        entry.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    assert_eq!(entry.headers()["cache-control"], "no-store");
    for path in ["context", "agents", "agent?key=notes", "history?key=notes"] {
        assert_eq!(send(app, "GET", path, "bad", "", None).await.0, 401);
    }
    for path in ["agents", "test?key=notes"] {
        assert_eq!(send(app, "POST", path, "reader", INPUT, None).await.0, 403);
    }
    for request in [
        Request::post("/console/api/agents"),
        Request::post("/console/api/agents")
            .header("x-stonetread-admin", "1")
            .header("sec-fetch-site", "cross-site"),
    ] {
        let resp = app
            .clone()
            .oneshot(
                request
                    .header("authorization", "editor")
                    .header("content-type", "application/yaml")
                    .body(Body::from(INPUT))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
    for bad in [
        INPUT.replace("first", "{file: other}"),
        INPUT.replace("notes", "denied"),
        format!("{INPUT}key: other"),
        format!("{INPUT}tools: [absent]"),
    ] {
        assert_eq!(
            send(app, "POST", "agents", "editor", &bad, None).await.0,
            422
        );
    }
    assert_eq!(
        send(app, "POST", "check", "reader", INPUT, None).await.1["uses"]["model"]["provider"],
        "scripted"
    );
}

#[tokio::test]
async fn paginated_json_definitions_and_mount_boundaries() {
    let rt = runtime().await;
    let store = MemoryAgents::new();
    let app = Router::new().nest(
        "/console",
        Admin::new(rt.clone(), store, auth)
            .test_with(|_, _, _| async { panic!("oversized input must never run") })
            .router(),
    );
    for path in ["", "/index.html", "/admin.js", "/format.mjs", "/admin.css"] {
        let request = Request::get(format!("/console{path}"))
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(request).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(res.headers()["cache-control"], "no-store");
    }
    let redirect = app
        .clone()
        .oneshot(
            Request::get("/console")
                .header("authorization", "reader")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(redirect.headers()["location"], "/console/index.html");
    for i in 0..21 {
        let value = json!({"key":format!("a{i:02}"), "model":"local", "instructions":"<hello>"});
        let request = Request::post("/console/api/agents")
            .header("authorization", "editor")
            .header("x-stonetread-admin", "1")
            .header("content-type", "application/json; charset=utf-8")
            .body(Body::from(value.to_string()))
            .unwrap();
        let res = app.clone().oneshot(request).await.unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
    }
    let page = send(&app, "GET", "agents", "reader", "", None).await.1;
    assert_eq!(page["items"].as_array().unwrap().len(), 20);
    assert_eq!(page["items"][19]["key"], "a19");
    assert_eq!(page["more"], true);
    let last = send(&app, "GET", "agents?after=a19", "reader", "", None)
        .await
        .1;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["key"], "a20");
    assert_eq!(last["more"], false);
    let text = format!("{}hello", " ".repeat(8192));
    assert_eq!(
        send(&app, "POST", "test?key=a20", "editor", &text, Some("1"))
            .await
            .0,
        413
    );
    rt.shutdown().await;
}

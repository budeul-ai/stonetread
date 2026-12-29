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
            AgentCatalog::builder()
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
    for path in [
        "",
        "/index.html",
        "/admin.js",
        "/form.mjs",
        "/format.mjs",
        "/admin.css",
        "/stonetread.svg",
    ] {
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

#[tokio::test]
async fn catalog_form_round_trips_and_checks_before_publication() {
    let store = MemoryStore::new();
    let agents = store.agents();
    let catalog = AgentCatalog::builder()
        .model("local", "scripted", "offline")
        .tool(
            Tool::builder("status")
                .description("Service health")
                .function(|_, _| async { Ok("OK") })
                .open(),
        )
        .skill(
            Skill::builder("ops")
                .description("Operations")
                .body("private instructions")
                .build(),
        )
        .build()
        .unwrap();
    let runtime = Runtime::builder()
        .store(store)
        .agent_source(agents.clone())
        .catalog(catalog)
        .model_provider(ScriptedProvider::new())
        .build()
        .await
        .unwrap();
    let app = Router::new().nest(
        "/console",
        Admin::from_runtime(runtime.clone(), auth).unwrap().router(),
    );
    let context = send(&app, "GET", "context", "editor", "", None).await.1;
    assert_eq!(context["catalog"]["models"]["local"]["name"], "offline");
    assert_eq!(context["catalog"]["skills"][0]["name"], "ops");
    assert_eq!(context["catalog"]["tools"][0]["name"], "status");
    assert!(!context.to_string().contains("private instructions"));
    for (name, content_type) in [
        ("form.mjs", "text/javascript"),
        ("stonetread.svg", "image/svg+xml"),
    ] {
        let req = Request::get(format!("/console/{name}"))
            .header("authorization", "editor")
            .body(Body::empty())
            .unwrap();
        let result = app.clone().oneshot(req).await.unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        assert!(
            result.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with(content_type)
        );
    }
    assert_eq!(send(&app, "POST", "parse", "bad", INPUT, None).await.0, 401);
    let invalid = format!("{INPUT}tools: [missing]");
    // A user can correct an unknown name in the form. Parsing alone grants no write.
    assert_eq!(
        send(&app, "POST", "parse", "editor", &invalid, None)
            .await
            .0,
        200
    );
    assert_eq!(
        send(&app, "POST", "agents", "editor", &invalid, None)
            .await
            .0,
        422
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "parse",
            "editor",
            &INPUT.replace("first", "{file: private.md}"),
            None
        )
        .await
        .0,
        422
    );
    let draft = format!("{INPUT}tools: [{{use: status, approval: true}}]\nskills: [ops]");
    let (status, parsed) = send(&app, "POST", "parse", "editor", &draft, None).await;
    assert_eq!(status, 200);
    assert_eq!(agents.list(None, 1).await.unwrap().len(), 0);
    let checked = send(&app, "POST", "check", "editor", &draft, None).await.1;
    assert_eq!(checked["spec"], parsed);
    assert_eq!(checked["uses"]["approval_required"], json!(["status"]));
    let (status, stored) = send(&app, "POST", "agents", "editor", &draft, None).await;
    assert_eq!(status, 201);
    assert_eq!(stored["spec"], parsed);
    runtime.shutdown().await;
}

async fn api(
    router: &Router,
    method: &str,
    target: &str,
    body: &str,
    tags: &[&str],
) -> (StatusCode, Option<String>, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/admin/api/{target}"))
        .header("content-type", "application/yaml")
        .header("authorization", "editor")
        .header("x-stonetread-admin", "1");
    for tag in tags {
        request = request.header("if-match", *tag);
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()["content-type"], "application/json");
    let etag = response
        .headers()
        .get("etag")
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, etag, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn publication_and_execution_share_the_runtime_source() {
    let store = MemoryStore::new();
    let model = ScriptedProvider::new().then_text("ok");
    let rt = Runtime::builder()
        .store(store.clone())
        .agent_source(store.agents())
        .catalog(
            AgentCatalog::builder()
                .model("local", "scripted", "demo")
                .build()
                .unwrap(),
        )
        .model_provider(model.clone())
        .build()
        .await
        .unwrap();
    let router = Router::new().nest(
        "/admin",
        Admin::from_runtime(rt.clone(), auth).unwrap().router(),
    );
    let (status, tag, _) = api(&router, "POST", "agents", INPUT, &[]).await;
    assert_eq!(status, StatusCode::CREATED);
    let tag = tag.unwrap();
    assert_eq!(tag, "\"1\"");
    let url = "agent?key=notes";
    for tags in [
        &[][..],
        &["\"\""],
        &["\"a b\""],
        &["W/\"1\""],
        &["\"1\"", "\"1\""],
    ] {
        let (status, _, error) = api(&router, "PUT", url, INPUT, tags).await;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        assert_eq!(error["code"], "IF_MATCH_REQUIRED");
    }
    let edited = INPUT.replace("first", "published");
    let (status, current, _) = api(&router, "PUT", url, &edited, &[&tag]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(current.as_deref(), Some("\"2\""));
    let (_, etag, row) = api(&router, "GET", url, "", &[]).await;
    assert_eq!(current, etag);
    assert_eq!(row["spec"]["instructions"], "published");
    assert_eq!(
        api(&router, "PUT", url, INPUT, &[&tag]).await.0,
        StatusCode::CONFLICT
    );
    let handle = rt
        .run(RunRequest::new("discussion", "notes").message(Message::user("go")))
        .await
        .unwrap();
    assert_eq!(handle.wait().await.unwrap().text(), "ok");
    assert!(model.requests()[0].instructions().contains("published"));
    rt.shutdown().await;
}

#[tokio::test]
async fn invalid_queries_and_oversize_bodies_have_stable_errors() {
    let rt = runtime().await;
    let router = Router::new().nest(
        "/admin",
        Admin::from_runtime(rt.clone(), auth)
            .unwrap()
            .test_with(|_, _, _| async { panic!("missing request precondition") })
            .router(),
    );
    for (path, code) in [
        ("agent", "INVALID_ARGUMENT"),
        ("agent?key=", "INVALID_ID"),
        ("agent?key=bad%20id", "INVALID_ID"),
        ("agent?key=a&key=b", "INVALID_ARGUMENT"),
        ("history?key=", "INVALID_ID"),
        ("agents?after=bad%20key", "INVALID_ID"),
    ] {
        let (status, _, error) = api(&router, "GET", path, "", &[]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(error["code"], code);
    }
    assert_eq!(
        api(&router, "POST", "test?key=missing", "hello", &[])
            .await
            .0,
        StatusCode::PRECONDITION_REQUIRED
    );
    let body = "a".repeat(256 * 1024 + 1);
    let (status, _, error) = api(&router, "POST", "parse", &body, &[]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error["code"], "TOO_LARGE");
    rt.shutdown().await;
}

#[tokio::test]
async fn a_scoped_read_does_not_resolve_hidden_delegation_targets() {
    let rt = runtime().await;
    let source = rt.agent_source().unwrap().writable_store().unwrap();
    let private =
        AgentSpec::from_yaml(format!("{INPUT}description: internal").replace("notes", "private"))
            .unwrap();
    source
        .create(
            rt.check_agent(private).await.unwrap(),
            &Author::user("editor"),
        )
        .await
        .unwrap();
    let app = Router::new().nest(
        "/console",
        Admin::read_only(
            rt.clone(),
            rt.agent_source().unwrap(),
            vec!["notes".into()],
            auth,
        )
        .protect(["private".into()])
        .router(),
    );
    for key in ["private", "unknown"] {
        let request = format!("{INPUT}subagents: [{{key: {key}}}]");
        assert_eq!(
            send(&app, "POST", "check", "reader", &request, None)
                .await
                .0,
            404
        );
    }
    assert_eq!(
        send(&app, "GET", "context", "reader", "", None).await.1["protected"],
        json!([])
    );
    assert_eq!(
        send(&app, "POST", "check", "reader", INPUT, None).await.0,
        200
    );
    rt.shutdown().await;
}

#[tokio::test]
async fn runtime_mount_rejects_a_missing_source() {
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(
            Agent::builder("fixed")
                .model("scripted:local")
                .instructions("demo")
                .build()
                .unwrap(),
        )
        .model_provider(ScriptedProvider::new())
        .build()
        .await
        .unwrap();
    assert!(
        matches!(Admin::from_runtime(rt.clone(), auth), Err(error) if error.code()==ErrorCode::InvalidArgument)
    );
    rt.shutdown().await;
}

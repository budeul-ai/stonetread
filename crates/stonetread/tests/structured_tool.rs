//! A user-defined input must have the same shape at registration, gate and execution.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use stonetread::Outcome;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, tool_context};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Note,
    MeetingMinutes,
}

fn default_limit() -> u8 {
    5
}

// Serde can impose a restriction that a JSON schema alone does not express.
fn nonblank<'de, D: Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let text = String::deserialize(de)?;
    if text.trim().is_empty() {
        return Err(serde::de::Error::custom("expected non-blank text"));
    }
    Ok(text)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Filter {
    /// Maximum number of documents.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 10))]
    limit: u8,
    #[serde(deserialize_with = "nonblank")]
    #[schemars(with = "String")]
    query: String,
}

// The type name can match the one that a simple #[tool] would have generated.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    filters: Vec<Filter>,
    #[serde(rename = "documentKind")]
    kind: Kind,
    page: Option<String>,
}

type Calls = Arc<Mutex<Vec<(&'static str, u8)>>>;

fn search_gate(args: &SearchArgs, cx: &ToolContext) -> PermissionDecision {
    let limit = args.filters.first().map_or(0, |filter| filter.limit);
    cx.data::<Calls>().lock().unwrap().push(("gate", limit));
    PermissionDecision::approval(format!("Read {limit} documents?"))
}

/// Find matching documents.
#[tool(idempotent, gate = search_gate)]
async fn search(cx: &ToolContext, Input(args): Input<SearchArgs>) -> ToolResult<String> {
    let filter = args
        .filters
        .first()
        .ok_or_else(|| ToolError::new("missing filter"))?;
    cx.data::<Calls>()
        .lock()
        .unwrap()
        .push(("body", filter.limit));
    let kind = match args.kind {
        Kind::Note => "notes",
        Kind::MeetingMinutes => "minutes",
    };
    Ok(format!(
        "{kind}:{}:{}:{}",
        args.page.unwrap_or_default(),
        filter.query,
        filter.limit
    ))
}

/// A scalar cannot supply a tool's object schema.
#[tool]
async fn scalar(input: Input<u32>) -> ToolResult<String> {
    Ok(input.0.to_string())
}

fn args() -> Value {
    json!({"filters":[{"query":"서울"}],"documentKind":"meeting_minutes"})
}

#[test]
fn nested_objects_are_inlined_without_root_metadata() {
    #[derive(Deserialize, JsonSchema)]
    struct SearchInput {
        keyword: String,
        filter: SearchFilter,
    }

    #[derive(Deserialize, JsonSchema)]
    struct SearchFilter {
        category: String,
    }

    /// Find documents in a category.
    #[tool]
    async fn find(Input(args): Input<SearchInput>) -> ToolResult<String> {
        Ok(format!("{}:{}", args.keyword, args.filter.category))
    }

    assert_eq!(
        find().input_schema(),
        &json!({
            "type": "object",
            "properties": {
                "keyword": {"type": "string"},
                "filter": {
                    "type": "object",
                    "properties": {"category": {"type": "string"}},
                    "required": ["category"]
                }
            },
            "required": ["keyword", "filter"]
        })
    );
}

#[test]
fn recursive_inputs_keep_a_resolvable_reference() {
    #[derive(Deserialize, JsonSchema)]
    struct Node {
        children: Vec<Node>,
    }

    /// Count direct children.
    #[tool]
    async fn count(Input(node): Input<Node>) -> ToolResult<String> {
        Ok(node.children.len().to_string())
    }

    let tool = count();
    assert_eq!(
        tool.input_schema()["properties"]["children"]["items"]["$ref"],
        "#"
    );
    assert!(
        tool.check_arguments(&json!({"children": [{"children": []}]}))
            .is_ok()
    );
    assert!(tool.check_arguments(&json!({"children": [{}]})).is_err());
}

#[test]
fn inline_schemas_keep_serde_rules_and_field_constraints() {
    let tool = search();
    let schema = tool.input_schema();
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema.get("$defs").is_none());
    let filter = &schema["properties"]["filters"]["items"];
    assert_eq!(filter["additionalProperties"], false);
    let limit = &filter["properties"]["limit"];
    assert_eq!(limit["description"], "Maximum number of documents.");
    assert_eq!(limit["default"], 5);
    assert_eq!(limit["maximum"], 10);
    assert!(tool.is_idempotent());
    assert!(tool.check_arguments(&args()).is_ok());
    assert!(
        Agent::builder("agent")
            .model("demo")
            .tool(scalar)
            .build()
            .is_err()
    );
}

#[tokio::test]
async fn malformed_inputs_never_reach_a_gate_or_body() {
    let tool = search();
    let calls = Calls::default();
    let cx = tool_context("assistant").data(calls.clone()).build();
    for (input, path) in [
        (
            json!({"filters":[{"query":"a","limit":11}],"documentKind":"note"}),
            "/filters/0/limit",
        ),
        (
            json!({"filters":[{"query":"a","limit":300}],"documentKind":"note"}),
            "/filters/0/limit",
        ),
        (
            json!({"filters":[{"query":"a","limit":null}],"documentKind":"note"}),
            "/filters/0/limit",
        ),
        (
            json!({"filters":[{"query":"a","extra":2}],"documentKind":"note"}),
            "/filters/0",
        ),
        (
            json!({"filters":[],"documentKind":"other"}),
            "/documentKind",
        ),
        (
            json!({"filters":[{"query":"ok"},{"query":" "}],"documentKind":"note"}),
            "filters[1].query",
        ),
        (json!(null), "type"),
    ] {
        let error = tool.check_arguments(&input).unwrap_err();
        assert!(error.message().contains(path), "{error}");
        assert!(matches!(
            tool.check(&input, &cx),
            PermissionDecision::Deny(_)
        ));
        let direct = tool.call(cx.clone(), input).await.unwrap_err();
        assert_eq!(direct.message(), error.message());
    }
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_valid_input_applies_the_same_default_to_the_gate_and_body() {
    let tool = search();
    let calls = Calls::default();
    let cx = tool_context("assistant").data(calls.clone()).build();
    let mut input = args();
    input["page"] = Value::Null;
    assert_eq!(
        tool.check(&input, &cx),
        PermissionDecision::approval("Read 5 documents?")
    );
    assert_eq!(
        tool.call(cx, input).await.unwrap().content,
        "minutes::서울:5"
    );
    assert_eq!(*calls.lock().unwrap(), [("gate", 5), ("body", 5)]);
}

async fn runtime(
    store: MemoryStore,
    model: ScriptedProvider,
    calls: Calls,
    tool: Tool,
) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(store)
        .model_provider(model)
        .data(calls)
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tool(tool)
                .build()?,
        )
        .build()
        .await
}

#[tokio::test]
async fn the_model_can_repair_a_bad_field_and_resume_after_restart() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let calls = Calls::default();
    let mut bad = args();
    bad["filters"][0]["limit"] = json!(11);
    let model = ScriptedProvider::new()
        .then_call("search", bad)
        .then_call("search", args())
        .then_text("done");
    let thread = ThreadId::generate();
    let who = Author::user("sam");
    let rt = runtime(store.clone(), model.clone(), calls.clone(), search()).await?;
    let run = rt
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("search").author(who.clone())),
        )
        .await?;
    let Outcome::Interrupted(asks) = run.wait().await?.outcome else {
        panic!("expected approval")
    };
    assert_eq!(asks.len(), 1);
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("/filters/0/limit"))
    );
    assert_eq!(*calls.lock().unwrap(), [("gate", 5)]);
    rt.shutdown().await;

    let reopened = runtime(store, model.clone(), calls.clone(), search()).await?;
    let resumed = reopened
        .answer(&thread, [Answer::approve(&asks[0].id)], &who)
        .await?;
    assert_eq!(resumed.wait().await?.text(), "done");
    assert!(
        model.requests()[2]
            .messages()
            .iter()
            .any(|m| m.text().contains("minutes::서울:5"))
    );
    assert_eq!(
        *calls.lock().unwrap(),
        [("gate", 5), ("gate", 5), ("body", 5)]
    );
    reopened.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_approval_for_the_previous_ref_schema_cannot_execute_the_inlined_tool()
-> stonetread::Result<()> {
    let previous_schema = schemars::schema_for!(SearchArgs).to_value();
    let previous = Tool::builder("search")
        .description("Find matching documents.")
        .input_schema(previous_schema.clone())
        .function(|_cx, _args| async { Ok::<_, ToolError>("old search") })
        .approval();
    assert_eq!(previous.input_schema(), &previous_schema);
    let store = MemoryStore::new();
    let calls = Calls::default();
    let model = ScriptedProvider::new()
        .then_call("search", args())
        .then_text("done");
    let thread = ThreadId::generate();
    let who = Author::user("sam");
    let old = runtime(store.clone(), model.clone(), calls.clone(), previous).await?;
    let run = old
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("search").author(who.clone())),
        )
        .await?;
    let Outcome::Interrupted(asks) = run.wait().await?.outcome else {
        panic!("expected approval")
    };
    old.shutdown().await;

    let new = runtime(store, model.clone(), calls.clone(), search()).await?;
    let resumed = new
        .answer(&thread, [Answer::approve(&asks[0].id)], &who)
        .await?;
    assert_eq!(resumed.wait().await?.outcome, Outcome::Succeeded);
    assert!(model.requests()[1].messages().iter().any(|m| {
        m.text()
            .contains("tool changed after the call was approved")
    }));
    assert_eq!(calls.lock().unwrap().len(), 0);
    new.shutdown().await;
    model.assert_done();
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
struct Measurements {
    samples: Vec<Sample>,
    wide: f64,
}

#[derive(Deserialize, JsonSchema)]
struct Sample {
    value: Option<f32>,
    #[schemars(range(min = -1, max = 1))]
    ratio: f32,
}

/// Read nested measurements.
#[tool]
async fn measure(Input(args): Input<Measurements>) -> ToolResult<String> {
    let sample = &args.samples[0];
    Ok(format!("{:?}:{}:{}", sample.value, sample.ratio, args.wide))
}

#[tokio::test]
async fn nested_floats_keep_their_declared_schema_and_reject_overflow() {
    let tool = measure();
    let schema = &tool.input_schema()["properties"]["samples"]["items"]["properties"];
    assert_eq!(schema["value"]["format"], "float");
    assert!(schema["value"].get("maximum").is_none());
    let cx = tool_context("assistant").build();
    let input =
        |value: Value, ratio: f32| json!({"samples":[{"value":value,"ratio":ratio}],"wide":1e40});
    for n in [1e40, -1e40] {
        let args = input(json!(n), 1.0);
        assert!(
            tool.check_arguments(&args)
                .unwrap_err()
                .message()
                .contains("/samples/0/value")
        );
        assert!(matches!(
            tool.check(&args, &cx),
            PermissionDecision::Deny(_)
        ));
        assert!(tool.call(cx.clone(), args).await.is_err());
    }
    assert!(tool.check_arguments(&input(json!(0), 2.0)).is_err());
    for value in [
        Value::Null,
        json!(f64::from(f32::MAX)),
        json!(f64::from(f32::MIN)),
    ] {
        assert!(tool.call(cx.clone(), input(value, -1.0)).await.is_ok());
    }
}

#[tokio::test]
async fn a_panicking_deserializer_fails_only_the_call() -> stonetread::Result<()> {
    fn broken<'de, D: Deserializer<'de>>(_: D) -> Result<String, D::Error> {
        panic!("private deserializer details")
    }
    #[derive(Deserialize, JsonSchema)]
    struct Broken {
        #[serde(deserialize_with = "broken")]
        #[schemars(with = "String")]
        name: String,
    }
    /// Read a name.
    #[tool(approval)]
    async fn read_name(Input(args): Input<Broken>) -> ToolResult<String> {
        Ok(args.name)
    }
    let model = ScriptedProvider::new()
        .then_call("read_name", json!({"name":"test"}))
        .then_text("recovered");
    let rt = runtime(
        MemoryStore::new(),
        model.clone(),
        Calls::default(),
        read_name(),
    )
    .await?;
    let run = rt
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("read").author("user:1")),
        )
        .await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), run.wait())
        .await
        .unwrap()?;
    assert_eq!(result.text(), "recovered");
    let requests = model.requests();
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|msg| msg.text().contains("deserializer panicked"))
    );
    assert!(
        !requests[1]
            .messages()
            .iter()
            .any(|msg| msg.text().contains("private deserializer details"))
    );
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn each_attempt_binds_once_and_a_resume_binds_again() -> stonetread::Result<()> {
    use std::sync::atomic::{AtomicU8, Ordering};
    static READS: AtomicU8 = AtomicU8::new(0);
    fn count_default() -> u8 {
        READS.fetch_add(1, Ordering::SeqCst);
        5
    }
    #[derive(Deserialize, JsonSchema)]
    struct Page {
        #[serde(default = "count_default")]
        limit: u8,
    }
    fn gate(args: &Page, cx: &ToolContext) -> PermissionDecision {
        cx.data::<Calls>()
            .lock()
            .unwrap()
            .push(("gate", args.limit));
        PermissionDecision::approval("read?")
    }
    /// Read one page.
    #[tool(gate=gate)]
    async fn page(cx: &ToolContext, Input(args): Input<Page>) -> ToolResult<String> {
        cx.data::<Calls>()
            .lock()
            .unwrap()
            .push(("body", args.limit));
        Ok(args.limit.to_string())
    }
    let model = ScriptedProvider::new()
        .then_call("page", json!({}))
        .then_text("done");
    let who = Author::user("sam");
    let thread = ThreadId::generate();
    let calls = Calls::default();
    let rt = runtime(MemoryStore::new(), model.clone(), calls.clone(), page()).await?;
    // Schema generation also asks Serde for the default. Count execution only.
    READS.store(0, Ordering::SeqCst);
    let run = rt
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("read").author(who.clone())),
        )
        .await?;
    let Outcome::Interrupted(asks) = run.wait().await?.outcome else {
        panic!("expected approval")
    };
    assert_eq!(READS.load(Ordering::SeqCst), 1);
    let resumed = rt
        .answer(&thread, [Answer::approve(&asks[0].id)], &who)
        .await?;
    assert_eq!(resumed.wait().await?.outcome, Outcome::Succeeded);
    assert_eq!(READS.load(Ordering::SeqCst), 2);
    assert_eq!(
        *calls.lock().unwrap(),
        [("gate", 5), ("gate", 5), ("body", 5)]
    );
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

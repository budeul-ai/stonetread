//! What a tool server's listing can put into a run, through whole runs of the engine (review
//! F5, F6; rulings section B and D). The engine leaves a tool out, with one warning, when its
//! full name is not one a model can take or its input schema is not an object schema, is nested
//! deeper than 32 or is over 64 KiB as JSON; it cuts a description over 16 KiB. The other tools
//! of the toolset are still offered and the run finishes ("규칙", "서버가 답이 없어도 run은
//! 시작한다": one bad tool does not stop the rest). The inputs are the reviewer's probes `e1` to
//! `e3`.

// Helpers outside `#[test]` functions unwrap as the tests do: a failure is a broken test.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use serde_json::{Value, json};
use stonetread_core::limits::{
    MAX_MODEL_TOOL_NAME_LEN, MAX_TOOLSET_DESCRIPTION_BYTES, MAX_TOOLSET_SCHEMA_BYTES,
};
use stonetread_core::{Gate, Outcome, RunRef, ThreadId, ToolCallStatus};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider, ScriptedRequest};
use support::engine::{Pods, agent_with, offered, result_in};
use support::raw::{Raw, RawRequest, raw_server};
use support::toolset;

fn open(_tool: &stonetread_core::ToolsetTool, _cx: &stonetread_core::ToolContext) -> Gate {
    Gate::Open
}

fn tool(name: &str, description: &str, schema: Value) -> Value {
    let mut tool = json!({"name": name, "description": description});
    tool["inputSchema"] = schema;
    tool
}

fn object() -> Value {
    json!({"type": "object"})
}

/// An object schema `levels` objects deep inside `properties`; its JSON depth is
/// `2 * levels + 1`.
fn nested(levels: usize) -> Value {
    let mut value = json!({"type": "string"});
    for _ in 0..levels {
        value = json!({"type": "object", "properties": {"a": value}});
    }
    value
}

/// An object schema of about `bytes` bytes as JSON.
fn schema_of(bytes: usize) -> Value {
    json!({"type": "object", "properties": {"q": {"type": "string", "description": "s".repeat(bytes)}}})
}

/// One run of an agent whose only toolset lists `tools`; the model reads what it is offered
/// and, when `then_call` names a tool, calls it once.
struct Finished {
    outcome: Outcome,
    first: ScriptedRequest,
    pods: Pods,
    run_ref: RunRef,
    log: String,
}

async fn run_with(tools: Value, then_call: Option<&str>) -> Finished {
    let server = raw_server(move |r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(&r.id, &json!({ "tools": tools })),
        "tools/call" => Raw::tool_text(&r.id, "called"),
        _ => Raw::accepted(),
    })
    .await;
    let url = server.url.clone();
    let model = match then_call {
        Some(name) => ScriptedProvider::new()
            .then(Reply::call(format!("ext__{name}"), json!({})))
            .then_text("done"),
        None => ScriptedProvider::new().then_text("nothing to do"),
    };
    let (log, _guard) = capture();
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).gate(open).build().unwrap())
    })
    .await;
    let run = pods.run(&ThreadId::from("t"), "minsu").await;
    let run_ref = run.run_ref();
    let result = run.wait().await.unwrap();
    pods.assert_script_used();
    drop(server);
    let log = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    Finished {
        outcome: result.outcome,
        first: pods.request(0),
        pods,
        run_ref,
        log,
    }
}

impl Finished {
    /// The names the run's snapshot keeps for the toolset.
    async fn snapshot_names(&self) -> Vec<String> {
        let snapshot = self
            .pods
            .run_record(&self.run_ref)
            .await
            .agent_snapshot
            .unwrap();
        snapshot.toolsets[0]
            .tools
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect()
    }

    /// The engine's warnings that a tool was left out.
    fn left_out_warnings(&self) -> Vec<&str> {
        self.log
            .lines()
            .filter(|line| line.contains("a toolset tool is left out of the run"))
            .collect()
    }

    /// Whether one of the warnings names the tool `name` and says `why`.
    fn warns_of(&self, name: &str, why: &str) -> bool {
        self.left_out_warnings().iter().any(|line| {
            (line.contains(&format!("tool=\"{name}\"")) || line.contains(&format!("tool={name} ")))
                && line.contains(why)
        })
    }

    fn description_of(&self, full_name: &str) -> &str {
        &self
            .first
            .request
            .tools
            .iter()
            .find(|spec| spec.name == full_name)
            .unwrap()
            .description
    }
}

/// The log of this test's thread (the engine runs on it: a current-thread runtime).
fn capture() -> (
    Arc<std::sync::Mutex<Vec<u8>>>,
    tracing::subscriber::DefaultGuard,
) {
    #[derive(Clone)]
    struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Sink(log.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    (log, tracing::subscriber::set_default(subscriber))
}

/// E1: a deep schema (the reviewer's 55 levels) once failed every run with
/// `AGENT_SETUP_FAILED`. Depth 31 is offered, 33 and 111 are left out, and the tool next to
/// them is called.
#[tokio::test(flavor = "current_thread")]
async fn deep_schemas_are_left_out_and_the_other_tools_are_called() {
    let run = run_with(
        json!([
            tool("ok", "", object()),
            tool("deep", "", nested(55)),
            tool("just_too_deep", "", nested(16)),
            tool("deep_enough", "", nested(15)),
        ]),
        Some("ok"),
    )
    .await;

    assert!(
        matches!(run.outcome, Outcome::Succeeded),
        "{:?}",
        run.outcome
    );
    assert_eq!(offered(&run.first, "ext"), ["ext__ok", "ext__deep_enough"]);
    assert_eq!(run.snapshot_names().await, ["ok", "deep_enough"]);
    let call = run.pods.call_of(&ThreadId::from("t"), "ext__ok").await;
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(
        result_in(&run.pods.request(1), &call.tool_call_id),
        "called"
    );
    let warnings = run.left_out_warnings();
    assert_eq!(warnings.len(), 2, "one per tool left out: {}", run.log);
    for name in ["deep", "just_too_deep"] {
        assert!(run.warns_of(name, "nested"), "{name}: {}", run.log);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_schema_over_64_kib_is_left_out() {
    let run = run_with(
        json!([
            tool("ok", "", object()),
            tool("large", "", schema_of(MAX_TOOLSET_SCHEMA_BYTES + 1024)),
            tool("fits", "", schema_of(MAX_TOOLSET_SCHEMA_BYTES - 1024)),
        ]),
        None,
    )
    .await;

    assert!(
        matches!(run.outcome, Outcome::Succeeded),
        "{:?}",
        run.outcome
    );
    assert_eq!(offered(&run.first, "ext"), ["ext__ok", "ext__fits"]);
    let warnings = run.left_out_warnings();
    assert_eq!(warnings.len(), 1, "{}", run.log);
    assert!(run.warns_of("large", "bytes as JSON"), "{}", run.log);
}

/// E2: names MCP allows and a model API refuses. Every name offered is one an OpenAI-style
/// function name takes.
#[tokio::test(flavor = "current_thread")]
async fn tool_names_a_model_cannot_take_are_left_out() {
    let too_long = "l".repeat(MAX_MODEL_TOOL_NAME_LEN - "ext__".len() + 1);
    let longest = "f".repeat(MAX_MODEL_TOOL_NAME_LEN - "ext__".len());
    let run = run_with(
        json!([
            tool("files.read", "", object()),
            tool("search pages", "", object()),
            tool(&too_long, "", object()),
            tool("검색", "", object()),
            tool("fine_name", "", object()),
            tool("dash-ok", "", object()),
            tool(&longest, "", object()),
        ]),
        None,
    )
    .await;

    assert!(
        matches!(run.outcome, Outcome::Succeeded),
        "{:?}",
        run.outcome
    );
    let names = offered(&run.first, "ext");
    assert_eq!(
        names,
        [
            "ext__fine_name".to_owned(),
            "ext__dash-ok".to_owned(),
            format!("ext__{longest}")
        ]
    );
    for name in &names {
        assert!(name.len() <= 64, "{name}");
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "{name}"
        );
    }
    assert_eq!(run.left_out_warnings().len(), 4, "{}", run.log);
}

/// E3, first half: schemas that are not object schemas.
#[tokio::test(flavor = "current_thread")]
async fn schemas_that_are_not_object_schemas_are_left_out() {
    let run = run_with(
        json!([
            tool("stringly", "", json!({"type": "string"})),
            tool(
                "listy",
                "",
                json!({"type": "array", "items": {"type": "string"}})
            ),
            tool(
                "untyped",
                "",
                json!({"properties": {"q": {"type": "string"}}})
            ),
            tool("ok", "", object()),
        ]),
        Some("ok"),
    )
    .await;

    assert!(
        matches!(run.outcome, Outcome::Succeeded),
        "{:?}",
        run.outcome
    );
    assert_eq!(offered(&run.first, "ext"), ["ext__ok"]);
    let warnings = run.left_out_warnings();
    assert_eq!(warnings.len(), 3, "{}", run.log);
    for name in ["stringly", "listy", "untyped"] {
        assert!(
            run.warns_of(name, "not an object schema"),
            "{name}: {}",
            run.log
        );
    }
    let call = run.pods.call_of(&ThreadId::from("t"), "ext__ok").await;
    assert_eq!(call.status, ToolCallStatus::Succeeded);
}

/// E3, second half: a description of 2 MiB went into every model request of the run. It is
/// cut on a character boundary and says how long it was.
#[tokio::test(flavor = "current_thread")]
async fn a_huge_description_is_cut_with_a_marker() {
    // Three bytes a character, so the cut has to find a character boundary.
    let huge = "가".repeat(2 * 1024 * 1024 / 3);
    let run = run_with(
        json!([
            tool("chatty", &huge, object()),
            tool("ok", "short", object())
        ]),
        Some("chatty"),
    )
    .await;

    assert!(
        matches!(run.outcome, Outcome::Succeeded),
        "{:?}",
        run.outcome
    );
    assert_eq!(offered(&run.first, "ext"), ["ext__chatty", "ext__ok"]);
    let description = run.description_of("ext__chatty");
    let marker = format!(" [Cut: the description was {} bytes.]", huge.len());
    assert!(
        description.len() <= MAX_TOOLSET_DESCRIPTION_BYTES,
        "{}",
        description.len()
    );
    assert!(
        description.ends_with(&marker),
        "{}",
        &description[description.len() - 60..]
    );
    assert!(description.starts_with("가가가"));
    assert_eq!(run.description_of("ext__ok"), "short");
    // The second request of the run carries the same cut description.
    let second = &run.pods.request(1);
    let again = second
        .request
        .tools
        .iter()
        .find(|spec| spec.name == "ext__chatty")
        .unwrap();
    assert_eq!(again.description, description);
    let call = run.pods.call_of(&ThreadId::from("t"), "ext__chatty").await;
    assert_eq!(call.status, ToolCallStatus::Succeeded);
}

/// 2 MiB of descriptions over 64 tools, each 32 KiB: every tool is offered, each description
/// is cut, and the descriptions of one request add up to at most 64 x 16 KiB.
#[tokio::test(flavor = "current_thread")]
async fn two_mib_of_descriptions_in_all_are_cut_tool_by_tool() {
    let description = "d".repeat(32 * 1024);
    let tools: Vec<Value> = (0..64)
        .map(|i| tool(&format!("tool{i:02}"), &description, object()))
        .collect();
    let run = run_with(Value::Array(tools), None).await;

    assert!(
        matches!(run.outcome, Outcome::Succeeded),
        "{:?}",
        run.outcome
    );
    let specs: Vec<_> = run
        .first
        .request
        .tools
        .iter()
        .filter(|spec| spec.name.starts_with("ext__"))
        .collect();
    assert_eq!(specs.len(), 64);
    for spec in &specs {
        assert!(
            spec.description.len() <= MAX_TOOLSET_DESCRIPTION_BYTES,
            "{}",
            spec.name
        );
        assert!(
            spec.description
                .ends_with(" [Cut: the description was 32768 bytes.]"),
            "{}",
            spec.name
        );
    }
    let total: usize = specs.iter().map(|spec| spec.description.len()).sum();
    assert!(total <= 64 * MAX_TOOLSET_DESCRIPTION_BYTES, "{total}");
    assert!(run.left_out_warnings().is_empty(), "{}", run.log);
}

/// All of it in one listing: the tools that fit are offered, in the server's order, and one
/// of them is called.
#[tokio::test(flavor = "current_thread")]
async fn a_listing_with_every_kind_of_bad_tool_still_runs_with_the_good_ones() {
    let run = run_with(
        json!([
            tool("first", "", object()),
            tool("files.read", "", object()),
            tool("deep", "", nested(55)),
            tool("stringly", "", json!({"type": "string"})),
            tool("large", "", schema_of(MAX_TOOLSET_SCHEMA_BYTES + 1024)),
            tool("chatty", &"y".repeat(2 * 1024 * 1024), object()),
            tool("last", "", object()),
        ]),
        Some("last"),
    )
    .await;

    assert!(
        matches!(run.outcome, Outcome::Succeeded),
        "{:?}",
        run.outcome
    );
    assert_eq!(
        offered(&run.first, "ext"),
        ["ext__first", "ext__chatty", "ext__last"]
    );
    assert_eq!(run.snapshot_names().await, ["first", "chatty", "last"]);
    assert_eq!(run.left_out_warnings().len(), 4, "{}", run.log);
    let call = run.pods.call_of(&ThreadId::from("t"), "ext__last").await;
    assert_eq!(call.status, ToolCallStatus::Succeeded);
}

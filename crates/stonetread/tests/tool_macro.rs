//! `#[tool]` as an application uses it: the tool it makes, called
//! directly with `stonetread::testing::tool_context`.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use stonetread::prelude::*;
use stonetread::testing::tool_context;
use stonetread::{ErrorCode, Remember};

/// Counts the calls that reached a tool's body.
#[derive(Default)]
struct Calls(AtomicUsize);

impl Calls {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// 도시의 날씨.
#[tool]
async fn weather(city: String) -> ToolResult<String> {
    Ok(format!("{city}: 맑음"))
}

/// 문서에서 찾는다.
#[tool]
async fn search(cx: &ToolContext, query: String, limit: Option<u32>) -> ToolResult<String> {
    cx.data::<Arc<Calls>>().0.fetch_add(1, Ordering::SeqCst);
    Ok(format!("{query}:{}", limit.unwrap_or(5)))
}

/// 메일을 보낸다.
#[tool(approval)]
async fn send_mail(to: String, subject: String, body: String) -> ToolResult<String> {
    Ok(format!("{to} {subject} {body}"))
}

/// 돈을 보낸다.
///
/// 10만 원이 넘으면 승인을 받는다.
#[tool(gate = transfer_gate, approval)]
async fn transfer(cx: &ToolContext, to: String, amount: u64) -> ToolResult<String> {
    cx.data::<Arc<Calls>>().0.fetch_add(1, Ordering::SeqCst);
    Ok(format!("{to} {amount}"))
}

fn transfer_gate(args: &TransferArgs, _cx: &ToolContext) -> PermissionDecision {
    if args.amount > 10_000_000 {
        PermissionDecision::deny("too much")
    } else if args.amount > 100_000 {
        PermissionDecision::approval(format!("{}에게 {}원?", args.to, args.amount))
    } else {
        PermissionDecision::Open
    }
}

/// 읽기만 한다.
#[tool(idempotent)]
async fn memory_read(project: String) -> ToolResult<String> {
    Ok(project)
}

/// 쓴다.
#[tool]
async fn memory_write(project: String, text: String) -> ToolResult<String> {
    Ok(format!("{project}: {text}"))
}

/// Every type of the table.
#[tool]
async fn every_type(
    text: String,
    flag: bool,
    small: i8,
    signed: i64,
    index: isize,
    byte: u8,
    count: usize,
    ratio: f32,
    precise: f64,
    names: Vec<String>,
    grid: Vec<Vec<u32>>,
    maybe: Option<f64>,
    anything: serde_json::Value,
    other: Value,
) -> ToolResult<String> {
    let _ = (
        text, flag, small, signed, index, byte, count, ratio, precise, names, grid, maybe,
    );
    let _ = (anything, other);
    Ok(String::new())
}

mod tools_of_another_module {
    use stonetread::prelude::*;

    /// 공개된 도구.
    #[tool]
    pub async fn shared(name: String) -> ToolResult<String> {
        Ok(format!("hello {name}"))
    }
}

fn counted() -> (Arc<Calls>, ToolContext) {
    let calls = Arc::new(Calls::default());
    let cx = tool_context("assistant").data(calls.clone()).build();
    (calls, cx)
}

#[tokio::test]
async fn a_tool_without_cx_takes_its_arguments() {
    let output = weather()
        .call(tool_context("assistant").build(), json!({ "city": "서울" }))
        .await
        .unwrap();
    assert_eq!(output.content, "서울: 맑음");
}

#[tokio::test]
async fn optional_arguments_are_not_required() {
    let tool = search();
    assert_eq!(tool.input_schema()["required"], json!(["query"]));
    assert_eq!(
        tool.input_schema()["properties"]["limit"],
        json!({ "type": "integer", "minimum": 0, "maximum": 4_294_967_295_u64 })
    );
    let (_, cx) = counted();
    let output = tool.call(cx, json!({ "query": "회의록" })).await.unwrap();
    assert_eq!(output.content, "회의록:5");
}

#[test]
fn required_follows_the_parameter_order() {
    assert_eq!(
        send_mail().input_schema()["required"],
        json!(["to", "subject", "body"])
    );
    assert_eq!(
        transfer().input_schema()["required"],
        json!(["to", "amount"])
    );
}

#[test]
fn the_description_is_the_doc_comment() {
    assert_eq!(weather().description(), "도시의 날씨.");
    assert_eq!(
        transfer().description(),
        "돈을 보낸다.\n\n10만 원이 넘으면 승인을 받는다."
    );
}

#[test]
fn approval_makes_every_call_ask_with_the_values_in_order() {
    let tool = send_mail();
    let cx = tool_context("assistant").build();
    // The arguments in another order than the parameters: the message keeps the parameters'.
    let gate = tool.check(
        &json!({ "body": "내일 회의는 취소합니다.", "subject": "회의 취소", "to": "team@example.com" }),
        &cx,
    );
    assert_eq!(
        gate,
        PermissionDecision::approval(
            "메일을 보낸다: team@example.com, 회의 취소, 내일 회의는 취소합니다."
        )
    );
}

#[test]
fn approval_and_gate_together_take_the_stricter() {
    let tool = transfer();
    let cx = tool_context("assistant").build();
    // The gate opens a small amount; approval asks anyway.
    assert!(matches!(
        tool.check(&json!({ "to": "민수", "amount": 1_000 }), &cx),
        PermissionDecision::Approval(_)
    ));
    // The gate refuses a large amount; the refusal wins over approval.
    assert!(matches!(
        tool.check(&json!({ "to": "민수", "amount": 20_000_000 }), &cx),
        PermissionDecision::Deny(_)
    ));
}

/// `transfer`'s description has two paragraphs; the question is made from the
/// first.
#[test]
fn the_approval_question_uses_the_first_paragraph() {
    let cx = tool_context("assistant").build();
    assert_eq!(
        transfer().check(&json!({ "to": "민수", "amount": 1_000 }), &cx),
        PermissionDecision::approval("돈을 보낸다: 민수, 1000")
    );
}

#[test]
fn idempotent_marks_the_tool() {
    assert!(memory_read().is_idempotent());
    assert!(!memory_write().is_idempotent());
}

#[test]
fn a_gate_sees_the_typed_arguments() {
    /// 돈을 보낸다.
    #[tool(gate = transfer_gate)]
    async fn gated(to: String, amount: u64) -> ToolResult<String> {
        Ok(format!("{to} {amount}"))
    }
    fn transfer_gate(args: &GatedArgs, _cx: &ToolContext) -> PermissionDecision {
        if args.amount > 100_000 {
            PermissionDecision::approval(format!("{}에게 {}원?", args.to, args.amount))
        } else {
            PermissionDecision::Open
        }
    }

    let tool = gated();
    let cx = tool_context("assistant").build();
    assert_eq!(
        tool.check(&json!({ "to": "민수", "amount": 200_000 }), &cx),
        PermissionDecision::approval("민수에게 200000원?")
    );
    assert_eq!(
        tool.check(&json!({ "to": "민수", "amount": 1_000 }), &cx),
        PermissionDecision::Open
    );
}

#[tokio::test]
async fn arguments_that_do_not_fit_fail_the_call_with_a_message() {
    let error = weather()
        .call(tool_context("assistant").build(), json!({}))
        .await
        .unwrap_err();
    assert_problem(error.message(), "/city", "missing field `city`");
}

#[tokio::test]
async fn invalid_arguments_are_rejected_before_either_gate() {
    let tool = transfer();
    let (calls, cx) = counted();
    let misfit = json!({ "to": "민수", "amount": "a lot" });
    // Even an unconditional approval must not prompt for a call that cannot run.
    assert!(tool.check_arguments(&misfit).is_err());
    assert!(matches!(
        tool.check(&misfit, &cx),
        PermissionDecision::Deny(_)
    ));
    let error = tool.call(cx, misfit).await.unwrap_err();
    assert!(error.message().contains("input /amount"), "{error}");
    assert_eq!(calls.count(), 0);

    /// 게이트만 있다.
    #[tool(gate = only_gate)]
    async fn gate_only(amount: u64) -> ToolResult<String> {
        Ok(amount.to_string())
    }
    fn only_gate(_args: &GateOnlyArgs, _cx: &ToolContext) -> PermissionDecision {
        panic!("gate must not be called")
    }
    let cx = tool_context("assistant").build();
    assert!(matches!(
        gate_only().check(&json!({ "amount": -1 }), &cx),
        PermissionDecision::Deny(_)
    ));
    // A sequence with the right values is still not the object the tool declares.
    let positional = json!([100]);
    assert!(matches!(
        gate_only().check(&positional, &cx),
        PermissionDecision::Deny(_)
    ));
    let error = gate_only().call(cx, positional).await.unwrap_err();
    assert!(error.message().contains("expected an object"));
}

#[test]
fn each_supported_type_has_its_schema() {
    let tool = every_type();
    let schema = tool.input_schema();
    let property = |name: &str| schema["properties"][name].clone();
    assert_eq!(property("text"), json!({ "type": "string" }));
    assert_eq!(property("flag"), json!({ "type": "boolean" }));
    // Every integer type carries its bounds.
    assert_eq!(
        property("small"),
        json!({ "type": "integer", "minimum": -128, "maximum": 127 })
    );
    assert_eq!(
        property("signed"),
        json!({ "type": "integer", "minimum": i64::MIN, "maximum": i64::MAX })
    );
    assert_eq!(
        property("index"),
        json!({ "type": "integer", "minimum": isize::MIN, "maximum": isize::MAX })
    );
    assert_eq!(
        property("byte"),
        json!({ "type": "integer", "minimum": 0, "maximum": 255 })
    );
    assert_eq!(
        property("count"),
        json!({ "type": "integer", "minimum": 0, "maximum": usize::MAX })
    );
    for name in ["ratio", "precise", "maybe"] {
        assert_eq!(property(name), json!({ "type": "number" }), "{name}");
    }
    assert_eq!(
        property("names"),
        json!({ "type": "array", "items": { "type": "string" } })
    );
    assert_eq!(
        property("grid"),
        json!({ "type": "array", "items": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 4_294_967_295_u64 } } })
    );
    assert_eq!(property("anything"), json!({}));
    assert_eq!(property("other"), json!({}));
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    let required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    assert_eq!(
        required,
        [
            "text", "flag", "small", "signed", "index", "byte", "count", "ratio", "precise",
            "names", "grid", "anything", "other"
        ]
    );
}

#[test]
fn a_tools_array_of_two_macro_tools_compiles() {
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tools([memory_read, memory_write])
        .build()
        .unwrap();
    let names: Vec<&str> = agent.tools().iter().map(Tool::name).collect();
    assert_eq!(names, ["memory_read", "memory_write"]);
}

#[tokio::test]
async fn a_public_tool_is_usable_from_another_module() {
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(tools_of_another_module::shared)
        .build()
        .unwrap();
    assert_eq!(agent.tools()[0].name(), "shared");
    let args = tools_of_another_module::SharedArgs {
        name: "지영".into(),
    };
    let output = tools_of_another_module::shared()
        .call(
            tool_context("assistant").build(),
            json!({ "name": args.name }),
        )
        .await
        .unwrap();
    assert_eq!(output.content, "hello 지영");
}

// ---- the third pass ----

/// 방을 잡는다.
#[tool]
async fn book_room(
    room: String,
    hours: u8,
    floor: i16,
    budget: f32,
    projector: Option<bool>,
) -> ToolResult<String> {
    Ok(format!("{room} {hours} {floor} {budget} {projector:?}"))
}

async fn booked(arguments: Value) -> Result<String, String> {
    book_room()
        .call(tool_context("assistant").build(), arguments)
        .await
        .map(|output| output.content)
        .map_err(|error| error.message().to_owned())
}

fn assert_problem(message: &str, path: &str, reason: &str) {
    assert!(message.contains(&format!("input {path}")), "{message}");
    assert!(message.contains(reason), "{message}");
}

#[tokio::test]
async fn unknown_arguments_are_refused_with_a_path_and_name() {
    let error =
        booked(json!({ "room": "A", "hours": 2, "floor": 3, "budget": 1.5, "projecter": true }))
            .await
            .unwrap_err();
    assert_problem(&error, "/projecter", "unknown argument `projecter`");
    assert_eq!(book_room().input_schema()["additionalProperties"], false);
    let error = ping()
        .call(tool_context("assistant").build(), json!({ "host": "a" }))
        .await
        .unwrap_err();
    assert_problem(error.message(), "/host", "unknown argument `host`");
}

/// 층마다 잰다.
#[tool]
async fn measure(levels: Vec<i8>, count: Option<u16>) -> ToolResult<String> {
    Ok(format!("{levels:?} {count:?}"))
}

#[tokio::test]
async fn integer_arguments_out_of_range_are_refused() {
    let error = booked(json!({ "room": "A", "hours": 300, "floor": 3, "budget": 1.5 }))
        .await
        .unwrap_err();
    assert_problem(&error, "/hours", "maximum 255");
    let error = booked(json!({ "room": "A", "hours": -1, "floor": 3, "budget": 1.5 }))
        .await
        .unwrap_err();
    assert_problem(&error, "/hours", "minimum 0");
    let error = booked(json!({ "room": "A", "hours": 2, "floor": 40000, "budget": 1.5 }))
        .await
        .unwrap_err();
    assert_problem(&error, "/floor", "maximum 32767");
    // Inside a list, and inside an `Option`.
    let cx = || tool_context("assistant").build();
    let error = measure()
        .call(cx(), json!({ "levels": [1, 200] }))
        .await
        .unwrap_err();
    assert_problem(error.message(), "/levels/1", "maximum 127");
    let error = measure()
        .call(cx(), json!({ "levels": [], "count": 70000 }))
        .await
        .unwrap_err();
    assert_problem(error.message(), "/count", "maximum 65535");
    let output = measure()
        .call(cx(), json!({ "levels": [-128, 127], "count": null }))
        .await
        .unwrap();
    assert_eq!(output.content, "[-128, 127] None");
}

#[test]
fn each_integer_type_has_its_bounds_in_the_schema() {
    let schema = book_room().input_schema().clone();
    assert_eq!(
        schema["properties"]["floor"],
        json!({ "type": "integer", "minimum": -32768, "maximum": 32767 })
    );
    assert_eq!(
        schema["properties"]["hours"],
        json!({ "type": "integer", "minimum": 0, "maximum": 255 })
    );
    assert_eq!(
        measure().input_schema()["properties"]["levels"],
        json!({ "type": "array", "items": { "type": "integer", "minimum": -128, "maximum": 127 } })
    );
}

#[tokio::test]
async fn a_float_that_overflows_is_refused() {
    /// 기록할 값을 받는다.
    #[tool(gate = measure_gate)]
    async fn reading(value: f32) -> ToolResult<String> {
        Ok(value.to_string())
    }
    fn measure_gate(_args: &ReadingArgs, _cx: &ToolContext) -> PermissionDecision {
        PermissionDecision::deny("the gate was called")
    }
    let cx = tool_context("assistant").build();
    let overflow = reading().check(&json!({ "value": 1e40 }), &cx);
    assert!(matches!(overflow, PermissionDecision::Deny(_)));
    assert_ne!(overflow, PermissionDecision::deny("the gate was called"));
    assert_eq!(
        reading().check(&json!({ "value": 1.0 }), &cx),
        PermissionDecision::deny("the gate was called")
    );
    let error = booked(json!({ "room": "A", "hours": 2, "floor": 3, "budget": 1e40 }))
        .await
        .unwrap_err();
    assert!(
        error.contains("`budget` is not a finite number of its type"),
        "{error}"
    );
    assert_eq!(
        booked(json!({ "room": "A", "hours": 2, "floor": 3, "budget": 1.5 })).await,
        Ok("A 2 3 1.5 None".to_owned())
    );
}

/// 살아 있는지 본다.
#[tool]
async fn ping() -> ToolResult<String> {
    Ok("pong".into())
}

#[tokio::test]
async fn a_tool_without_parameters_takes_null_and_an_empty_object() {
    for arguments in [json!(null), json!({})] {
        let output = ping()
            .call(tool_context("assistant").build(), arguments.clone())
            .await
            .unwrap_or_else(|error| panic!("{arguments}: {}", error.message()));
        assert_eq!(output.content, "pong");
    }
    // Something else is refused without naming a struct the model cannot know.
    let error = ping()
        .call(tool_context("assistant").build(), json!("pong?"))
        .await
        .unwrap_err();
    assert!(
        error.message().contains("expected an object"),
        "{}",
        error.message()
    );
}

/// 문서에서 찾는다.
#[doc = concat!("한 번에 ", "다섯 개까지 돌려준다.")]
#[tool]
async fn built_doc(query: String) -> ToolResult<String> {
    Ok(query)
}

#[doc = include_str!("fixtures/tool_description.md")]
#[tool]
async fn doc_from_a_file(query: String) -> ToolResult<String> {
    Ok(query)
}

#[test]
fn a_non_literal_doc_comment_is_taken() {
    assert_eq!(
        built_doc().description(),
        "문서에서 찾는다.\n한 번에 다섯 개까지 돌려준다."
    );
    assert_eq!(
        doc_from_a_file().description(),
        "Searches the documents of the project.\n\nGive the words to look for."
    );
}

/// 예전 검색.
#[tool]
#[deprecated(note = "use new_search")]
#[allow(clippy::needless_pass_by_value)]
async fn old_search(query: String) -> ToolResult<String> {
    Ok(query)
}

#[test]
#[allow(deprecated)] // the deprecation is on `old_search()`, the function the application names
fn attributes_stay_on_the_tools_function() {
    assert_eq!(old_search().name(), "old_search");
}

/// Search by title.
#[tool(name = "search_documents", factory = document_tool, gate = document_gate)]
async fn find_documents(
    /// A word in the title.
    query: String,
    /// Maximum number of results.
    #[arg(default = 5, min = 1, max = 100)]
    limit: usize,
) -> ToolResult<String> {
    Ok(format!("{query}/{limit}"))
}

fn document_gate(args: &FindDocumentsArgs, _cx: &ToolContext) -> PermissionDecision {
    PermissionDecision::approval(format!("Search {} with limit {}?", args.query, args.limit))
}

#[tokio::test]
async fn the_wire_name_is_independent_of_the_rust_function_and_its_factory() {
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(document_tool)
        .build()
        .unwrap();
    let tool = &agent.tools()[0];
    assert_eq!(tool.name(), "search_documents");
    assert_eq!(tool.description(), "Search by title.");
    assert_eq!(
        tool.input_schema(),
        &json!({
            "type":"object",
            "properties":{
                "query":{"type":"string","description":"A word in the title."},
                "limit":{"type":"integer","description":"Maximum number of results.",
                         "default":5,"minimum":1,"maximum":100}
            },
            "required":["query"],
            "additionalProperties":false
        })
    );
    let cx = tool_context("assistant").build();
    let query = json!({"query":"query"});
    let PermissionDecision::Approval(ask) = tool.check(&query, &cx) else {
        panic!("the gate must see the default");
    };
    assert!(ask.message.contains("limit=5 (default)"), "{}", ask.message);
    assert!(
        ask.message.contains("Search query with limit 5?"),
        "{}",
        ask.message
    );
    assert_eq!(
        tool.check(&json!({"query":"query","limit":5}), &cx),
        PermissionDecision::approval("Search query with limit 5?")
    );
    let actual = tool.call(cx, query).await.unwrap().content;
    assert_eq!(actual, find_documents("query".into(), 5).await.unwrap());
}

#[tokio::test]
async fn signed_limits_are_inclusive_and_only_an_omitted_field_gets_a_default() {
    /// Shift a date.
    #[tool]
    async fn shift(#[arg(default = -1, min = -2, max = 3)] days: i8) -> ToolResult<String> {
        Ok(days.to_string())
    }
    let tool = shift();
    assert_eq!(
        tool.input_schema()["properties"]["days"],
        json!({
            "type":"integer", "default":-1, "minimum":-2, "maximum":3
        })
    );
    let cx = tool_context("assistant").build();
    for (args, expected) in [
        (Value::Null, "-1"),
        (json!({}), "-1"),
        (json!({"days":-2}), "-2"),
        (json!({"days":3}), "3"),
    ] {
        assert_eq!(tool.call(cx.clone(), args).await.unwrap().content, expected);
    }
    for days in [json!(-3), json!(4), Value::Null, json!(1.5)] {
        let args = json!({"days":days});
        let error = tool.check_arguments(&args).unwrap_err();
        assert!(error.message().contains("days"), "{error}");
        assert!(matches!(
            tool.check(&args, &cx),
            PermissionDecision::Deny(_)
        ));
        let direct = tool.call(cx.clone(), args).await.unwrap_err();
        assert_eq!(direct.message(), error.message());
    }
}

/// Create a report.
#[tool(approval(
    remember = "report.v1:{team}:{days}",
    upto = "always",
    any_requester,
    remember_expires_in = "30d",
    expires_in = "10m",
    message = "Share?"
))]
async fn share(team: String, #[arg(default = 7)] days: u32) -> ToolResult<String> {
    Ok(format!("{team} {days}"))
}

#[test]
fn approval_templates_use_published_values_and_preserve_the_prompt() {
    let cx = tool_context("assistant").build();
    let action = share();
    let PermissionDecision::Approval(ask) = action.check(&json!({"team":"dev"}), &cx) else {
        panic!("expected an approval");
    };
    assert_eq!(ask.message, "Share?\ndays=7 (default)");
    assert_eq!(ask.expires_in, Some(std::time::Duration::from_mins(10)));
    let offer = ask.offer().unwrap();
    assert_eq!(offer.key, "report.v1:dev:i=7");
    assert_eq!(offer.upto, Remember::Always);
    assert!(offer.any_requester);
    assert_eq!(offer.expires_in, Some(std::time::Duration::from_hours(720)));
    let PermissionDecision::Approval(ask) = action.check(&json!({"team":"개발"}), &cx) else {
        panic!("still asks");
    };
    assert!(ask.offer().is_none());
    assert!(matches!(
        action.check(&json!({"team":3}), &cx),
        PermissionDecision::Deny(_)
    ));
}

#[test]
fn open_cannot_erase_an_approval_or_a_gate() {
    for tool in [
        share().open(),
        weather().open().gate(|_, _| PermissionDecision::Open),
        weather().approval_with(Approval::new().remember("weather:{missing}")),
    ] {
        let error = Agent::builder("a")
            .model("m")
            .tool(tool)
            .build()
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
    }
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct ReportInput {
    team: String,
}

/// A typed tool can use a custom deserializer.
#[tool(approval(remember = "r:{team}"))]
async fn typed_report(Input(input): Input<ReportInput>) -> ToolResult<String> {
    Ok(input.team)
}

/// A float can be written as an integer in a call.
#[tool(approval(remember = "r:{ratio}"))]
async fn floating_report(ratio: f64) -> ToolResult<String> {
    Ok(ratio.to_string())
}

#[test]
fn keys_do_not_guess_transformed_inputs_or_numeric_types() {
    let cx = tool_context("assistant").build();
    for (tool, args) in [
        (typed_report(), json!({"team":"dev"})),
        (floating_report(), json!({"ratio":1})),
    ] {
        let PermissionDecision::Approval(ask) = tool.check(&args, &cx) else {
            panic!("ask once")
        };
        assert!(ask.offer().is_none());
    }
}

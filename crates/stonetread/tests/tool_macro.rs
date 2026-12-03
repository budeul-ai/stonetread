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
    assert!(
        error
            .message()
            .starts_with("the arguments do not fit the tool `weather`: missing field `city`"),
        "{}",
        error.message()
    );
}

#[tokio::test]
async fn arguments_that_do_not_fit_open_the_gate_and_run_nothing() {
    let tool = transfer();
    let (calls, cx) = counted();
    let misfit = json!({ "to": "민수", "amount": "a lot" });
    // Of the two gates only approval is left: the gate function did not judge.
    assert!(matches!(
        tool.check(&misfit, &cx),
        PermissionDecision::Approval(_)
    ));
    let error = tool.call(cx, misfit).await.unwrap_err();
    assert!(
        error
            .message()
            .contains("the arguments do not fit the tool `transfer`")
    );
    assert_eq!(calls.count(), 0);

    /// 게이트만 있다.
    #[tool(gate = only_gate)]
    async fn gate_only(amount: u64) -> ToolResult<String> {
        Ok(amount.to_string())
    }
    fn only_gate(_args: &GateOnlyArgs, _cx: &ToolContext) -> PermissionDecision {
        PermissionDecision::deny("never")
    }
    let cx = tool_context("assistant").build();
    assert_eq!(
        gate_only().check(&json!({ "amount": -1 }), &cx),
        PermissionDecision::Open
    );
    // A sequence with the right values is still not the object the tool declares.
    let positional = json!([100]);
    assert_eq!(
        gate_only().check(&positional, &cx),
        PermissionDecision::Open
    );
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

#[tokio::test]
async fn unknown_arguments_are_refused_with_the_names_the_tool_takes() {
    let error =
        booked(json!({ "room": "A", "hours": 2, "floor": 3, "budget": 1.5, "projecter": true }))
            .await
            .unwrap_err();
    assert_eq!(
        error,
        "the arguments do not fit the tool `book_room`: unknown argument `projecter`; this tool \
         takes `room`, `hours`, `floor`, `budget`, `projector`"
    );
    assert_eq!(book_room().input_schema()["additionalProperties"], false);
    // A tool without parameters says so.
    let error = ping()
        .call(tool_context("assistant").build(), json!({ "host": "a" }))
        .await
        .unwrap_err();
    assert_eq!(
        error.message(),
        "the arguments do not fit the tool `ping`: unknown argument `host`; this tool takes no \
         arguments"
    );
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
    assert_eq!(
        error,
        "the arguments do not fit the tool `book_room`: `hours` is an integer from 0 to 255, not \
         300"
    );
    let error = booked(json!({ "room": "A", "hours": -1, "floor": 3, "budget": 1.5 }))
        .await
        .unwrap_err();
    assert!(
        error.ends_with("`hours` is an integer from 0 to 255, not -1"),
        "{error}"
    );
    let error = booked(json!({ "room": "A", "hours": 2, "floor": 40000, "budget": 1.5 }))
        .await
        .unwrap_err();
    assert!(
        error.ends_with("`floor` is an integer from -32768 to 32767, not 40000"),
        "{error}"
    );
    // Inside a list, and inside an `Option`.
    let cx = || tool_context("assistant").build();
    let error = measure()
        .call(cx(), json!({ "levels": [1, 200] }))
        .await
        .unwrap_err();
    assert!(
        error
            .message()
            .ends_with("`levels` holds integers from -128 to 127, not 200"),
        "{}",
        error.message()
    );
    let error = measure()
        .call(cx(), json!({ "levels": [], "count": 70000 }))
        .await
        .unwrap_err();
    assert!(
        error
            .message()
            .ends_with("`count` is an integer from 0 to 65535, not 70000"),
        "{}",
        error.message()
    );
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
    assert_eq!(
        reading().check(&json!({ "value": 1e40 }), &cx),
        PermissionDecision::Open
    );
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
        error
            .message()
            .contains("expected an object with the tool's arguments"),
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

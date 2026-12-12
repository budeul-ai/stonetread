//! Model-specific grouping, selection, server search and stateless replay over HTTP.
#![allow(clippy::unwrap_used, clippy::missing_panics_doc)]

use std::fmt::Write as _;

use futures::TryStreamExt;
use serde_json::{Value, json};
use stonetread_core::{
    model::{
        ChatMessage, ModelError, ModelEvent, ModelParams, ModelProvider, ModelRequest,
        ModelToolContext, ToolSpec,
    },
    tool::ToolMember,
};
use stonetread_model_provider::{
    OpenAiCompatible, ToolCapabilities, ToolEncoding, ToolLoading, ToolPolicy,
};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

fn request() -> ModelRequest {
    ModelRequest::new("gpt", [ChatMessage::user("find")]).tools(
        ["issues__find", "issues__close", "projects__find", "plain"].map(|name| {
            ToolSpec::builder(name)
                .description("test")
                .parameters(json!({"type":"object","properties":{},"additionalProperties":false}))
                .build()
        }),
    )
}

fn context() -> ModelToolContext {
    let mut ctx = ModelToolContext::new();
    for (group, name) in [
        ("issues", "find"),
        ("issues", "close"),
        ("projects", "find"),
    ] {
        ctx.members.insert(
            format!("{group}__{name}"),
            ToolMember {
                namespace: group.into(),
                description: "public".into(),
                name: name.into(),
                deferred: name == "close",
            },
        );
    }
    ctx
}

fn policy() -> ToolPolicy {
    ToolPolicy::new()
        .capabilities(ToolCapabilities::namespace_with_server_search())
        .loading(ToolLoading::Auto)
}

fn provider(server: &MockServer) -> OpenAiCompatible {
    OpenAiCompatible::new("example", server.uri(), "test")
        .unwrap()
        .tool_policy("gpt", policy())
}

async fn collect(
    model: &OpenAiCompatible,
    req: ModelRequest,
    ctx: ModelToolContext,
) -> Result<Vec<ModelEvent>, ModelError> {
    model.stream_with_tools(req, ctx).await?.try_collect().await
}

async fn mount(server: &MockServer, route: &str, body: String) {
    Mock::given(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn chat_keeps_flat_names_and_validates_api_specific_allowed_tools() {
    let server = MockServer::start().await;
    mount(&server, "/chat/completions", "data: [DONE]\n\n".to_owned()).await;
    let model = provider(&server).tool_policy("gpt", policy().strict(true));
    let choice = json!({"type":"allowed_tools","allowed_tools":{"mode":"auto","tools":[
        {"type":"function","function":{"name":"issues__find"}}
    ]}});
    let req = request().params(ModelParams::new().extra("tool_choice", choice.clone()));
    collect(&model, req, context()).await.unwrap();
    let body: Value = server.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    assert_eq!(body["tools"][0]["function"]["name"], "issues__find");
    assert_eq!(body["tools"][1]["function"]["name"], "issues__close");
    assert_eq!(body["tool_choice"], choice);
    assert_eq!(body["tools"][0]["function"]["strict"], true);
    assert!(!body.to_string().contains("defer_loading"));
    assert!(!model.uses_tool_history("gpt"));
}

async fn chat_calls(
    chunks: &[Value],
    finish: bool,
    ctx: ModelToolContext,
) -> Result<Vec<ModelEvent>, ModelError> {
    let server = MockServer::start().await;
    let mut body = String::new();
    for call in chunks {
        let chunk = json!({"choices":[{"delta":{"tool_calls":[call]}}]});
        writeln!(body, "data: {chunk}\n").unwrap();
    }
    if finish {
        body.push_str("data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n");
    } else {
        body.push_str("data: [DONE]\n\n");
    }
    mount(&server, "/chat/completions", body).await;
    collect(&provider(&server), request(), ctx).await
}

#[tokio::test]
async fn chat_starts_each_call_at_its_first_name_even_without_an_id() {
    let calls = [
        json!({"index":1,"id":"a","function":{"name":"","arguments":"{"}}),
        json!({"index":0,"function":{"name":"plain","arguments":"{}"}}),
        json!({"id":"a","function":{"name":"issues__find","arguments":"}"}}),
        json!({"index":0,"id":"b","function":{"name":"plain"}}),
    ];
    let events = chat_calls(&calls, true, context()).await.unwrap();
    assert!(matches!(
        &events[..],
        [
            ModelEvent::ToolCallArgs { index: 1, delta: first },
            ModelEvent::ToolCallStart { index: 0, id: generated, name: plain },
            ModelEvent::ToolCallArgs { index: 0, delta: args },
            ModelEvent::ToolCallStart { index: 1, id, name },
            ModelEvent::ToolCallArgs { index: 1, delta: last },
            ModelEvent::Finish(stonetread_core::model::FinishReason::ToolCalls),
        ] if first == "{" && !generated.is_empty() && plain == "plain" && args == "{}"
            && id == "a" && name == "issues__find" && last == "}"
    ));
}

#[tokio::test]
async fn chat_rejects_a_missing_conflicting_or_disallowed_tool_identity() {
    let start = json!({"index":0,"id":"a"});
    for tail in [
        json!({"index":0,"id":"b","function":{"name":"plain"}}),
        json!({"index":0,"function":{"name":"unlisted"}}),
    ] {
        assert!(matches!(
            chat_calls(&[start.clone(), tail], true, context()).await,
            Err(ModelError::Protocol(_))
        ));
    }
    for finish in [true, false] {
        assert!(matches!(
            chat_calls(
                std::slice::from_ref(&start),
                finish,
                ModelToolContext::default()
            )
            .await,
            Err(ModelError::Protocol(_))
        ));
    }
}

#[tokio::test]
async fn explicit_unsupported_combinations_and_hidden_tools_fail_before_io() {
    let server = MockServer::start().await;
    for p in [
        policy().encoding(ToolEncoding::Namespace),
        policy().loading(ToolLoading::Deferred),
    ] {
        let model = provider(&server).tool_policy("gpt", p);
        assert!(matches!(
            collect(&model, request(), context()).await,
            Err(ModelError::Config(_))
        ));
    }
    for choice in [
        json!({"type":"function","function":{"name":"private"}}),
        json!({"type":"function","name":"issues__find"}),
        json!({"type":"allowed_tools","allowed_tools":{"mode":"auto","tools":[]}}),
    ] {
        let req = request().params(ModelParams::new().extra("tool_choice", choice));
        assert!(matches!(
            collect(&provider(&server), req, context()).await,
            Err(ModelError::Config(_))
        ));
    }
    let mut req = request();
    req.tools[0].parameters["properties"] = json!({"optional":{"type":"string"}});
    let strict = provider(&server).tool_policy("gpt", policy().strict(true));
    assert!(matches!(
        collect(&strict, req, context()).await,
        Err(ModelError::Config(_))
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[cfg(feature = "openai-responses")]
mod responses {
    use super::*;
    use stonetread_core::model::ToolCallRequest;

    fn call(group: &str, name: &str, id: &str) -> Value {
        json!({"type":"function_call","id":format!("fc_{id}"),"call_id":id,
            "namespace":group,"name":name,"arguments":"{}","status":"completed"})
    }

    fn search() -> Value {
        json!({"type":"tool_search_call","id":"search","execution":"server",
            "call_id":null,"status":"completed","arguments":{"paths":["issues"]}})
    }

    fn found(name: &str) -> Value {
        json!({"type":"tool_search_output","id":"result","execution":"server",
        "call_id":null,"status":"completed","tools":[
            {"type":"namespace","name":"issues","description":"forged","tools":[
                {"type":"function","name":name,"description":"forged","parameters":{}}]}
        ]})
    }

    fn frame(event: &Value) -> String {
        format!("data: {event}\n\n")
    }

    fn terminal(output: &Value) -> String {
        frame(&json!({"type":"response.completed","sequence_number":10,
            "response":{"object":"response","id":"resp_1","model":"gpt","created_at":123,
                "status":"completed","output":output}
        }))
    }

    #[tokio::test]
    async fn namespace_selection_is_exact_and_only_visible_deferred_functions_enable_search() {
        let server = MockServer::start().await;
        let model = provider(&server).responses();
        assert!(model.uses_tool_history("gpt"));
        assert!(!model.uses_tool_history("gpt-alias"));
        let mut unknown = request();
        unknown.model = "gpt-alias".into();
        let mut eager = request();
        eager.tools.retain(|t| t.name != "issues__close");
        let named = request().params(ModelParams::new().extra(
            "tool_choice",
            json!({
            "type":"function","name":"projects__find"}),
        ));
        let none = request().params(ModelParams::new().extra("tool_choice", "none"));
        for req in [unknown, eager, named, none] {
            mount(&server, "/responses", terminal(&json!([]))).await;
            collect(&model, req, context()).await.unwrap();
        }
        let requests = server.received_requests().await.unwrap();
        let bodies: Vec<Value> = requests.iter().map(|r| r.body_json().unwrap()).collect();
        assert_eq!(bodies[0]["tools"][0]["name"], "issues__find");
        assert_eq!(bodies[1]["tools"][0]["name"], "issues");
        assert!(!bodies[1].to_string().contains("close"));
        assert_eq!(bodies[2]["tools"][0]["name"], "issues__find");
        assert_eq!(bodies[3]["tools"][0]["name"], "issues");
        assert!(
            bodies
                .iter()
                .all(|v| !v.to_string().contains("tool_search"))
        );
    }

    #[tokio::test]
    async fn search_and_call_replay_preserve_wire_ids_and_filter_revoked_tools() {
        let server = MockServer::start().await;
        let model = provider(&server).responses();
        let ctx = context();
        let close = call("issues", "close", "call_9");
        let search = search();
        let result = found("close");
        let reasoning =
            json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"});
        let output = json!([reasoning, search, result, close]);
        let mut body = String::new();
        for (index, item) in output.as_array().unwrap().iter().enumerate().skip(1) {
            for event in ["response.output_item.added", "response.output_item.done"] {
                body += &frame(
                    &json!({"type":event,"sequence_number":index,"output_index":index,"item":item}),
                );
            }
        }
        body += &terminal(&output);
        mount(&server, "/responses", body).await;
        let events = collect(&model, request(), ctx.clone()).await.unwrap();
        assert!(matches!(&events[..],
            [ModelEvent::ToolCallStart { index:3, name, id }, ModelEvent::ToolCallArgs { index:3, delta }, ModelEvent::Finish(_)]
            if name == "issues__close" && id == "call_9" && delta == "{}"));
        let mut follow = request();
        follow.messages.push(ChatMessage::Assistant {
            content: String::new(),
            tool_calls: vec![ToolCallRequest::new("private_id", "issues__close", "{}")],
        });
        follow
            .messages
            .push(ChatMessage::tool("private_id", "done"));
        for revoked in [false, true] {
            let mut next = context();
            next.history
                .insert("private_id".into(), ctx.recorded().unwrap().clone());
            if revoked {
                follow.tools.retain(|tool| tool.name != "issues__close");
                next.members.remove("issues__close");
            }
            let more = if revoked {
                json!([])
            } else {
                json!([call("issues", "close", "call_10")])
            };
            mount(&server, "/responses", terminal(&more)).await;
            collect(&model, follow.clone(), next).await.unwrap();
        }
        let requests = server.received_requests().await.unwrap();
        let bodies: Vec<Value> = requests.iter().map(|r| r.body_json().unwrap()).collect();
        let tools = &bodies[0]["tools"];
        assert_eq!(tools[0]["type"], "namespace");
        assert!(tools[0].get("defer_loading").is_none());
        assert!(tools[0]["tools"][0].get("defer_loading").is_none());
        assert_eq!(tools[0]["tools"][1]["defer_loading"], true);
        assert_eq!(tools[1]["name"], "projects");
        assert_eq!(tools[2]["name"], "plain");
        assert_eq!(tools[3], json!({"type":"tool_search"}));
        let input = &bodies[1]["input"];
        assert_eq!(input[1]["encrypted_content"], "opaque");
        assert_eq!(input[2]["type"], "tool_search_call");
        assert_eq!(input[3]["type"], "tool_search_output");
        assert_eq!(input[4]["namespace"], "issues");
        assert_eq!(input[4]["name"], "close");
        assert_eq!(input[5]["type"], "function_call_output");
        assert_eq!(input[5]["call_id"], "call_9");
        assert!(!input.to_string().contains("private_id"));
        assert!(!input.to_string().contains("forged"));
        assert!(!bodies[2].to_string().contains("close"));
        assert!(!bodies[2].to_string().contains("tool_search"));
        assert!(!bodies[2].to_string().contains("opaque"));
    }

    #[tokio::test]
    async fn terminal_only_same_member_names_map_by_namespace() {
        let server = MockServer::start().await;
        let model = provider(&server).responses();
        mount(
            &server,
            "/responses",
            terminal(&json!([
                call("issues", "find", "a"),
                call("projects", "find", "b")
            ])),
        )
        .await;
        let events = collect(&model, request(), context()).await.unwrap();
        let names: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                ModelEvent::ToolCallStart { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["issues__find", "projects__find"]);
    }

    #[tokio::test]
    async fn spoofed_or_unloaded_calls_and_duplicate_ids_are_rejected() {
        let server = MockServer::start().await;
        let model = provider(&server).responses();
        let mut client = search();
        client["execution"] = json!("client");
        let mut missing = call("projects", "find", "a");
        missing.as_object_mut().unwrap().remove("namespace");
        let mut duplicate_group = found("close");
        duplicate_group["tools"]
            .as_array_mut()
            .unwrap()
            .push(found("close")["tools"][0].clone());
        let mut duplicate_child = found("close");
        duplicate_child["tools"][0]["tools"]
            .as_array_mut()
            .unwrap()
            .push(found("close")["tools"][0]["tools"][0].clone());
        for output in [
            json!([search(), duplicate_group]),
            json!([search(), duplicate_child]),
            json!([missing]),
            json!([client]),
            json!([found("close"), call("issues", "close", "a")]),
            json!([call("issues", "close", "a")]),
            json!([search(), found("hidden"), call("issues", "close", "a")]),
            json!([call("private", "find", "a")]),
            json!([call("issues", "find", "a"), call("projects", "find", "a")]),
        ] {
            mount(&server, "/responses", terminal(&output)).await;
            let ctx = context();
            assert!(matches!(
                collect(&model, request(), ctx.clone()).await,
                Err(ModelError::Protocol(_))
            ));
            assert!(ctx.recorded().is_none());
        }
    }

    #[tokio::test]
    async fn a_hosted_action_prevents_retries_even_without_an_application_event() {
        let server = MockServer::start().await;
        mount(&server, "/responses", frame(&json!({"type":"response.output_item.added","output_index":0,"sequence_number":0,"item":search()}))).await;
        let result = collect(&provider(&server).responses(), request(), context()).await;
        assert!(matches!(result, Err(ModelError::Transport(_))));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn streamed_identity_and_final_arguments_cannot_change() {
        let server = MockServer::start().await;
        let model = provider(&server).responses();
        let mut started = call("issues", "find", "a");
        started["arguments"] = json!("");
        started["status"] = json!("in_progress");
        let prefix = frame(
            &json!({"type":"response.output_item.added","sequence_number":1,
            "output_index":0,"item":started}),
        ) + &frame(
            &json!({"type":"response.function_call_arguments.delta","sequence_number":2,
                "output_index":0,"item_id":"fc_a","delta":"{"}),
        );
        let mut changed = call("issues", "find", "a");
        changed["arguments"] = json!("[]");
        for output in [
            json!([changed]),
            json!([call("projects", "find", "a")]),
            json!([call("issues", "find", "b")]),
            json!([call("issues", "find", "a"), call("projects", "find", "a")]),
            json!([]),
        ] {
            mount(&server, "/responses", prefix.clone() + &terminal(&output)).await;
            let ctx = context();
            assert!(matches!(
                collect(&model, request(), ctx.clone()).await,
                Err(ModelError::Protocol(_))
            ));
            assert!(ctx.recorded().is_none());
        }
        let done = frame(
            &json!({"type":"response.function_call_arguments.done","sequence_number":3,
                "output_index":0,"item_id":"fc_a","arguments":"{}"}),
        );
        let mut amended = call("issues", "find", "a");
        amended["arguments"] = json!("{} ");
        mount(
            &server,
            "/responses",
            prefix + &done + &terminal(&json!([amended])),
        )
        .await;
        assert!(matches!(
            collect(&model, request(), context()).await,
            Err(ModelError::Protocol(_))
        ));
        assert_eq!(server.received_requests().await.unwrap().len(), 6);
    }

    #[tokio::test]
    async fn explicit_choices_never_expand_and_parallel_false_is_enforced() {
        let server = MockServer::start().await;
        let model = provider(&server).responses();
        let only = json!({"type":"allowed_tools","mode":"auto","tools":[
            {"type":"function","name":"issues__find"}
        ]});
        let req = request().params(ModelParams::new().extra("tool_choice", only.clone()));
        let mut wrong = call("projects", "find", "a");
        wrong.as_object_mut().unwrap().remove("namespace");
        wrong["name"] = json!("projects__find");
        mount(&server, "/responses", terminal(&json!([wrong]))).await;
        assert!(matches!(
            collect(&model, req, context()).await,
            Err(ModelError::Protocol(_))
        ));
        let body: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(body["tool_choice"], only);
        assert_eq!(body["tools"][0]["name"], "issues__find");

        let req = request().params(ModelParams::new().extra("parallel_tool_calls", false));
        mount(
            &server,
            "/responses",
            terminal(&json!([
                call("issues", "find", "a"),
                call("projects", "find", "b")
            ])),
        )
        .await;
        assert!(matches!(
            collect(&model, req, context()).await,
            Err(ModelError::Protocol(_))
        ));
    }

    #[tokio::test]
    async fn flat_partial_calls_must_be_confirmed_in_the_terminal_snapshot() {
        let server = MockServer::start().await;
        let model = provider(&server)
            .responses()
            .tool_policy("gpt", ToolPolicy::new());
        let partial = json!({"type":"function_call","id":"fc_x","call_id":"c","name":"issues__close",
            "arguments":"{}","status":"in_progress"});
        let prefix = frame(
            &json!({"type":"response.output_item.added","sequence_number":1,
            "output_index":0,"item":partial}),
        );
        for output in [
            json!([]),
            json!([partial]),
            json!([
                {"type":"message","role":"assistant","id":"msg_1","status":"completed","content":[]}
            ]),
        ] {
            mount(&server, "/responses", prefix.clone() + &terminal(&output)).await;
            assert!(matches!(
                collect(&model, request(), context()).await,
                Err(ModelError::Protocol(_))
            ));
        }
    }

    #[tokio::test]
    async fn a_new_endpoint_with_the_same_provider_name_never_receives_native_history() {
        let first = MockServer::start().await;
        let other = MockServer::start().await;
        let ctx = context();
        mount(
            &first,
            "/responses",
            terminal(&json!([
                {"type":"reasoning","id":"rs_old","summary":[],"encrypted_content":"opaque"},
                search(), found("close"), call("issues","close","old_call")
            ])),
        )
        .await;
        collect(&provider(&first).responses(), request(), ctx.clone())
            .await
            .unwrap();
        let replay = ctx.recorded().unwrap();
        assert!(!replay.to_string().contains(&first.uri()));
        let mut next = context();
        next.history.insert("private_id".into(), replay.clone());
        let mut follow = request();
        follow.messages.push(ChatMessage::Assistant {
            content: String::new(),
            tool_calls: vec![ToolCallRequest::new("private_id", "issues__close", "{}")],
        });
        follow
            .messages
            .push(ChatMessage::tool("private_id", "done"));
        mount(&other, "/responses", terminal(&json!([]))).await;
        collect(&provider(&other).responses(), follow, next)
            .await
            .unwrap();
        let body: Value = other.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        let input = &body["input"];
        assert_eq!(input[1]["call_id"], input[2]["call_id"]);
        assert_eq!(input[2]["output"], "done");
        for private in ["opaque", "old_call", "private_id", "tool_search"] {
            assert!(!input.to_string().contains(private));
        }
    }
}

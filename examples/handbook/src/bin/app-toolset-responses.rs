//! API 키 없이 같은 로컬 도구의 Flat, Namespace, 서버 검색 요청을 비교한다.
use anyhow::{Result, ensure};
use axum::{Json, Router, http::header, routing::post};
use serde_json::{Value, json};
use stonetread::Outcome;
use stonetread::prelude::*;
use stonetread::{OpenAiCompatible, ToolCapabilities, ToolLoading, ToolPolicy};

struct Distance;

#[toolset(name = "distance", description = "길이 단위 변환", stateless)]
impl Distance {
    /// 미터를 킬로미터로 변환한다.
    #[tool(idempotent)]
    async fn to_km(&self, meters: u32) -> ToolResult<String> {
        Ok(format!("{} km", f64::from(meters) / 1000.0))
    }

    /// 킬로미터를 미터로 변환한다.
    #[tool(idempotent)]
    async fn to_meters(&self, km: u32) -> ToolResult<String> {
        Ok(format!("{} m", u64::from(km) * 1000))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // 이 프로세스에서만 쓰는 로컬 모의 서버다. 외부 모델과 통신하지 않는다.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new().route("/responses", post(respond));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let flat = ToolPolicy::new();
    let namespace = ToolPolicy::new().capabilities(ToolCapabilities::namespace());
    let deferred = ToolPolicy::new()
        .capabilities(ToolCapabilities::namespace_with_server_search())
        .loading(ToolLoading::Auto);

    for (mode, policy) in [
        ("Flat", flat),
        ("Namespace", namespace),
        ("Deferred", deferred),
    ] {
        let provider = OpenAiCompatible::new("local", &url, "demo")?
            .responses()
            .tool_policy("demo", policy);
        let agent = Agent::builder("converter")
            .model("local:demo")
            .tool_group(Distance.into_group().defer(["to_meters"])?)
            .build()?;
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider)
            .agent(agent)
            .build()
            .await?;
        let request = RunRequest::new("demo", "converter").message(Message::user("3 km는 몇 m야?"));
        let answer = runtime.run(request).await?.wait().await?;
        runtime.shutdown().await;
        ensure!(answer.outcome == Outcome::Succeeded, "{:?}", answer.outcome);
        ensure!(
            answer.text() == format!("{mode} → 3000 m"),
            "{}",
            answer.text()
        );
        println!("{}", answer.text());
    }
    server.abort();
    Ok(())
}

// 첫 요청에서 받은 공개 정의로 모의 호출을 만든다. 두 번째에는 런타임이 보낸
// 실제 계산 결과를 읽는다. 서버 검색 결과가 포함된 경우 이력 순서도 검사한다.
async fn respond(Json(request): Json<Value>) -> impl axum::response::IntoResponse {
    let tools = &request["tools"];
    let group = &tools[0];
    let grouped = group["type"] == "namespace";
    let deferred = tools[1]["type"] == "tool_search";
    let mode = if deferred {
        "Deferred"
    } else if grouped {
        "Namespace"
    } else {
        "Flat"
    };
    let input = request["input"].as_array().expect("input");
    let mut output = Vec::new();
    if let Some(result) = input.last().filter(|i| i["type"] == "function_call_output") {
        let call = &input[input.len() - 2];
        assert_eq!(call["call_id"], result["call_id"]);
        if grouped {
            assert_eq!(call["namespace"], "distance");
            assert_eq!(call["call_id"], "call_1");
        }
        if deferred {
            assert_eq!(input[input.len() - 4]["type"], "tool_search_call");
            assert_eq!(input[input.len() - 3]["type"], "tool_search_output");
        }
        let text = format!("{mode} → {}", result["output"].as_str().expect("text"));
        output.push(
            json!({"type":"message","role":"assistant","id":"msg_1","status":"completed",
            "content":[{"type":"output_text","text":text,"annotations":[]}]}),
        );
    } else {
        if std::env::args().any(|arg| arg == "--json") {
            println!("{}", serde_json::to_string_pretty(tools).expect("tools"));
        }
        let mut call = json!({"type":"function_call","name":"distance__to_meters",
            "id":"fc_1","call_id":"call_1","arguments":"{\"km\":3}","status":"completed"});
        if grouped {
            call["namespace"] = group["name"].clone();
            call["name"] = group["tools"][1]["name"].clone();
        }
        if deferred {
            assert_eq!(group["tools"][1]["defer_loading"], true);
            let mut loaded = group.clone();
            loaded["tools"] = json!([group["tools"][1]]);
            output.push(
                json!({"type":"tool_search_call","id":"ts_1","execution":"server",
                "call_id":null,"status":"completed","arguments":{"paths":["distance"]}}),
            );
            output.push(
                json!({"type":"tool_search_output","id":"tso_1","execution":"server",
                "call_id":null,"status":"completed","tools":[loaded]}),
            );
        }
        output.push(call);
    }
    let event = json!({"type":"response.completed","sequence_number":1,"response":{
        "object":"response","model":"demo","id":"resp_1","status":"completed","created_at":123,"output":output}});
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {event}\n\n"),
    )
}

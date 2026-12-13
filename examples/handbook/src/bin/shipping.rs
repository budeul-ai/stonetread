use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

/// 주문 금액으로 배송비를 계산한다.
#[tool]
async fn shipping_fee(total: u32) -> ToolResult<String> {
    let fee = if total >= 50_000 {
        "무료"
    } else {
        "3,000원"
    };
    println!("shipping_fee({total}) → {fee}");
    Ok(fee.into())
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let agent = Agent::builder("shop")
        .model("scripted")
        .tool(shipping_fee)
        .build()?;

    // API 키 없이 도구 호출과 답변을 재현한다.
    let (total, amount, expected) = match std::env::args().nth(1).as_deref() {
        None | Some("32000") => (32_000, "32,000원", "3,000원"),
        Some("50000") => (50_000, "50,000원", "무료"),
        _ => {
            eprintln!("주문 금액은 32000 또는 50000을 입력하세요.");
            std::process::exit(1);
        }
    };
    let model = ScriptedProvider::new()
        .then_call("shipping_fee", json!({"total": total}))
        .then_text(format!("배송비는 {expected}입니다."));
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .build()
        .await?;

    let question = format!("{amount} 주문 시 배송비는?");
    println!("{question}");
    let thread = ThreadId::generate();
    let request = RunRequest::new(&thread, "shop").message(Message::user(question));
    let result = runtime.run(request).await?.wait().await?;
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains(expected))
    );
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}

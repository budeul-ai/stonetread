//! Streams one request to Qwen Cloud and prints what comes back, piece by piece.
//!
//! ```sh
//! cargo run -p stonetread-model-provider --example qwen_chat
//! cargo run -p stonetread-model-provider --example qwen_chat -- qwen3.8-flash "서울과 도쿄의 날씨를 알려줘"
//! ```
//!
//! Needs `QWEN_API_KEY`. The request offers one tool, `get_weather`, so a question about
//! weather shows how tool calls arrive.

use std::time::Instant;

use futures::StreamExt;
use serde_json::json;
use stonetread_core::model::{
    ChatMessage, ModelEvent, ModelParams, ModelProvider, ModelRequest, ToolSpec,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let model = args.next().unwrap_or_else(|| "qwen3.7-plus".into());
    let question = args
        .next()
        .unwrap_or_else(|| "서울의 가을을 두 문장으로 소개해줘.".into());
    let thinking = std::env::var("THINKING").is_ok_and(|value| value == "1");

    let qwen = stonetread_model_provider::qwen_cloud()?;
    let started = Instant::now();
    let mut response = qwen
        .stream(
            ModelRequest::new(model.clone(), [ChatMessage::user(question)])
                .tools([ToolSpec::builder("get_weather")
                    .description("Get the current weather for a city.")
                    .parameters(json!({
                        "type": "object",
                        "properties": { "city": { "type": "string" } },
                        "required": ["city"],
                    }))
                    .build()])
                .params(ModelParams::new().thinking(thinking)),
        )
        .await?;

    println!("{model} (thinking: {thinking})");
    while let Some(event) = response.next().await {
        let at = started.elapsed().as_secs_f32();
        match event? {
            ModelEvent::File(file) => println!("{at:6.2}s  file       {}", file.name),
            ModelEvent::Reasoning(piece) => println!("{at:6.2}s  reasoning  {piece:?}"),
            ModelEvent::Text(piece) => println!("{at:6.2}s  text       {piece:?}"),
            ModelEvent::ToolCallStart { index, id, name } => {
                println!("{at:6.2}s  tool #{index}    {name} ({id})");
            }
            ModelEvent::ToolCallArgs { index, delta } => {
                println!("{at:6.2}s  args #{index}    {delta:?}");
            }
            ModelEvent::Usage(usage) => println!("{at:6.2}s  usage      {usage:?}"),
            ModelEvent::Finish(reason) => println!("{at:6.2}s  finish     {reason:?}"),
        }
    }
    Ok(())
}

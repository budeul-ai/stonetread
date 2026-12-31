use std::time::Duration;
use stonetread::agui::Event;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{OutputSpeed, Subscribe};

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let text = "가나다라마바사아자차카타파하";
    let model = ScriptedProvider::new().then_text(text).then_text(text);
    let agent = Agent::builder("writer")
        .model("scripted")
        .output_speed(OutputSpeed::chars_per_sec(40).max_lag(Duration::from_secs(2)))
        .build()?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(agent)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(100),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    for name in ["chat", "widget"] {
        let thread = ThreadId::parse(name)?;
        let mut request =
            RunRequest::new(&thread, "writer").message(Message::user("글자를 읽어 줘."));
        if name == "widget" {
            request = request.output_speed(OutputSpeed::Unlimited);
        }
        let result = runtime.run(request).await?.wait().await?;
        assert_eq!(result.text(), text);
        let mut stream = runtime
            .subscribe(&thread, Subscribe::beginning().until_idle())
            .await?;
        let mut pieces = Vec::new();
        while let Some(frame) = stream.next().await {
            if let Some(Event::TextMessageContent(content)) = frame?.event()? {
                pieces.push(content.delta.chars().count());
            }
        }
        assert_eq!(pieces.iter().sum::<usize>(), text.chars().count());
        if name == "chat" {
            assert!(pieces.len() > 1);
        } else {
            assert_eq!(pieces.len(), 1);
        }
        println!("{name} → {pieces:?}");
    }
    runtime.shutdown().await;
    Ok(())
}

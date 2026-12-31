use stonetread::prelude::*;
use stonetread::{ModelParams, OpenAiCompatible};
use stonetread::{ModelSpec, Outcome};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base_url = std::env::var("STONETREAD_MODEL_BASE_URL")
        .map_err(|_| "STONETREAD_MODEL_BASE_URL을 설정하세요.")?;
    let api_key = std::env::var("STONETREAD_MODEL_API_KEY")
        .map_err(|_| "STONETREAD_MODEL_API_KEY를 설정하세요.")?;
    let model_name = std::env::var("STONETREAD_MODEL_NAME")
        .map_err(|_| "STONETREAD_MODEL_NAME을 설정하세요.")?;
    let spec = ModelSpec::new()
        .context_window(32_768)
        .params(ModelParams::new().temperature(0.5).max_tokens(512));
    let provider = OpenAiCompatible::new("office", &base_url, &api_key)?.model(&model_name, spec);
    let writer = Agent::builder("writer")
        .model(format!("office:{model_name}"))
        .instructions("회의에서 결정한 사항만 정리한다.")
        .params(ModelParams::new().temperature(0.25))
        .build()?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider)
        .agent(writer)
        .build()
        .await?;
    let request =
        RunRequest::new("meeting-42", "writer").message(Message::user("금요일에 배포합니다."));
    let result = runtime.run(request).await?.wait().await?;
    runtime.shutdown().await;
    match result.outcome {
        Outcome::Succeeded => {
            println!("{}", result.text());
            Ok(())
        }
        Outcome::Failed(error) => Err(error.into()),
        outcome => Err(format!("예상하지 않은 종료 상태: {outcome:?}").into()),
    }
}

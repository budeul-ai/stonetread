//! 같은 문장 두 건 중 두 번째에 첨부한 도면만 별도 조사 업무로 보낸다.
use serde_json::json;
use stonetread::files::{FileContext, FileStore};
use stonetread::model::{ModelError, ModelRequest, ModelStream, ModelToolContext};
use stonetread::prelude::*;
use stonetread::task::BackgroundDecision;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{FileRef, ModelProvider};

const CHECK: &str = "이 도면의 축척을 확인해 줘.";

// 호스트는 원문을 확인하고 이번 요청에서 선택된 파일의 판본을 다시 검사한다.
struct Survey(FileRef, Author);
impl FileStore for Survey {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<()>> {
        Box::pin(async move {
            if cx.by != self.1
                || *file != self.0
                || cx.team.as_ref().is_some_and(|t| t.task != t.root)
            {
                return Err(stonetread::Error::invalid_argument("공유하지 않은 도면"));
            }
            Ok(())
        })
    }
    fn read<'a>(
        &'a self,
        _: &'a FileContext,
        _: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<Vec<u8>>> {
        Box::pin(async { Ok(b"sample".to_vec()) })
    }
}

struct SurveyModel(ScriptedProvider);
impl ModelProvider for SurveyModel {
    fn name(&self) -> &str {
        "survey"
    }
    fn supports_files(&self, model: &str) -> bool {
        self.0.supports_files(model)
    }
    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.0.stream(request)
    }
    fn stream_with_tools(
        &self,
        request: ModelRequest,
        cx: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        // 사용자 텍스트를 비교하지 않아도 원문과 이번 단계의 자료 위치를 찾을 수 있다.
        let i = cx.input_positions["plan-2"];
        assert!(request.messages[i].text().contains(CHECK));
        assert_eq!(cx.parts.keys().copied().collect::<Vec<_>>(), [i]);
        if request.model == "desk" {
            assert_ne!(cx.input_positions["plan-1"], i);
        } else {
            assert!(!cx.input_positions.contains_key("plan-1"));
        }
        self.0.stream_with_tools(request, cx)
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let owner = Author::user("surveyor");
    let drawing = FileRef::new("drawing", 2, "plan.pdf", "application/pdf", 6)?;
    let script = ScriptedProvider::new()
        .script(
            "desk",
            [
                Reply::call("start_task", json!({"instruction":"check drawing"})),
                Reply::text("조사를 요청했어요."),
            ],
        )
        .script("scale", [Reply::text("축척은 1:500입니다.")]);
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(SurveyModel(script.clone()))
        .file_store(Survey(drawing.clone(), owner.clone()))
        .agent(
            Agent::builder("desk")
                .model("survey:desk")
                .background_agent("scale")
                .build()?,
        )
        .agent(
            Agent::builder("scale")
                .model("survey:scale")
                .collaboration(Collaboration::new())
                .build()?,
        )
        .background_task_policy(|call| async move {
            if call
                .origin
                .source
                .is_none_or(|m| m.message_id.as_str() != "plan-2")
                || call.requested_by != Author::user("surveyor")
            {
                return Ok(None);
            }
            // 모델이 쓴 도구 인수 대신 확인한 원문과 요청 키를 선택한다.
            let task = TaskRequest::new("archive", "scale", &call.requested_by, "survey-2", CHECK)
                .inherit_attachments(true);
            Ok(Some(BackgroundDecision::start(task)))
        })
        .build()
        .await?;
    let room = ThreadId::from("intake");
    runtime
        .append(&room, [Message::user(CHECK).author(&owner).id("plan-1")])
        .await?;
    let message = Message::user(CHECK)
        .author(&owner)
        .id("plan-2")
        .attachment(drawing);
    let run = runtime
        .run(
            RunRequest::new(&room, "desk")
                .requested_by(&owner)
                .message(message),
        )
        .await?;
    assert_eq!(run.wait().await?.text(), "조사를 요청했어요.");
    let task = runtime
        .task_for_request(&ThreadId::from("archive"), "survey-2", &owner)
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing task"))?;
    let result = task.wait().await?;
    assert_eq!(result.result.as_deref(), Some("축척은 1:500입니다."));
    script.assert_done();
    runtime.shutdown().await;
    println!("도면 2판의 축척을 확인했습니다.");
    Ok(())
}

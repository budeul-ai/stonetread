//! 하나의 서비스 객체에서 이슈 조회와 승인 후 종료를 제공한다.
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Outcome, ToolTarget};

struct Issue {
    target: ToolTarget,
    open: AtomicBool,
}

#[toolset(name = "issues", description = "담당 이슈 관리", target = issue_target)]
impl Issue {
    fn issue_target(&self) -> ToolTarget {
        self.target.clone()
    }

    /// 이슈가 열려 있는지 확인한다.
    #[tool(idempotent)]
    async fn status(&self) -> ToolResult<String> {
        Ok(if self.open.load(Ordering::Relaxed) {
            "열림"
        } else {
            "종료"
        }
        .into())
    }

    /// 사유를 남기고 이슈를 종료한다.
    #[tool(approval)]
    async fn close(&self, reason: String) -> ToolResult<String> {
        self.open.store(false, Ordering::Relaxed);
        Ok(format!("종료 사유는 {reason}입니다."))
    }
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let issue = Issue {
        target: ToolTarget::new("issues", "demo/123")?,
        open: AtomicBool::new(true),
    };
    let agent = Agent::builder("developer")
        .model("scripted")
        .tool_group(issue.into_group())
        .build()?;
    // ScriptedProvider는 그룹명과 메서드명을 합친 공개 이름을 사용한다.
    let model = ScriptedProvider::new()
        .then_call("issues__status", json!({}))
        .then_call("issues__close", json!({"reason": "수정 완료"}))
        .then_call("issues__status", json!({}))
        .then_text("이슈를 종료했습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .build()
        .await?;

    let thread = ThreadId::generate();
    let user = Author::user("min");
    let request = RunRequest::new(&thread, "developer")
        .message(Message::user("수정한 이슈를 닫고 상태를 확인해 줘").author(&user));
    let result = runtime.run(request).await?.wait().await?;
    let Outcome::Interrupted(asks) = result.outcome else {
        panic!("이슈 종료에는 승인이 필요합니다.");
    };
    assert_eq!(asks[0].tool.as_deref(), Some("issues__close"));
    let result = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &user)
        .await?
        .wait()
        .await?;
    let requests = model.requests();
    assert_eq!(requests[1].messages().last().unwrap().text(), "열림");
    assert_eq!(requests[3].messages().last().unwrap().text(), "종료");
    model.assert_done();
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}

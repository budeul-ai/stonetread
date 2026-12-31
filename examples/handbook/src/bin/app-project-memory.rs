use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{
    AgentResolver, ContextAddition, ContextError, ContextSource, ErrorCode, Instruction, Outcome,
    RecentRuns, ResolveError, RunStart, callbacks::BoxFuture,
};

const PROJECT_THREADS: [&str; 2] = ["t-a", "t-b"];

#[derive(Clone, Default)]
struct Project {
    documents: Arc<Mutex<BTreeMap<String, String>>>,
    paused: Arc<std::sync::atomic::AtomicBool>,
}

fn project(cx: &ToolContext) -> ToolResult<&Project> {
    if cx
        .conversation_id()
        .is_some_and(|t| PROJECT_THREADS.contains(&t.as_str()))
    {
        Ok(cx.data::<Project>())
    } else {
        Err(ToolError::new("프로젝트 접근 권한이 없습니다."))
    }
}

/// 프로젝트의 메모리 문서를 갱신한다.
#[tool(idempotent)]
async fn memory_write(cx: &ToolContext, path: String, body: String) -> ToolResult<String> {
    project(cx)?.documents.lock().unwrap().insert(path, body);
    Ok("저장했습니다.".into())
}

/// 프로젝트의 메모리 문서를 읽는다.
#[tool(idempotent)]
async fn memory_read(cx: &ToolContext, path: String) -> ToolResult<String> {
    project(cx)?
        .documents
        .lock()
        .unwrap()
        .get(&path)
        .cloned()
        .ok_or_else(|| ToolError::new("문서가 없습니다."))
}

struct Notices;

impl ContextSource for Notices {
    fn before_run<'a>(
        &'a self,
        _start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ContextAddition, ContextError>> {
        Box::pin(async {
            Ok(ContextAddition::new()
                .messages([
                    Message::user("프로젝트 공지: 금요일에 예산을 검토합니다.").id("notice-7")
                ]))
        })
    }
}

impl AgentResolver for Project {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        Box::pin(async move {
            let thread = start
                .conversation_id()
                .ok_or_else(|| ResolveError::new("대화가 필요합니다."))?;
            if !PROJECT_THREADS.contains(&thread.as_str())
                || start.agent().as_str() != "instance:aa"
                || self.paused.load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(ResolveError::not_found(start.agent()));
            }
            let index = self
                .documents
                .lock()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            let others = PROJECT_THREADS
                .into_iter()
                .filter(|t| *t != thread.as_str());
            Ok(Agent::builder(start.agent().clone())
                .name("AA")
                .model("scripted")
                .instruction(Instruction::new("workspace", "프로젝트 지침을 우선한다."))
                .instruction(Instruction::new("agent", "계산 근거를 한 줄 적는다."))
                .instruction(Instruction::new("instance", "존댓말로 답한다."))
                .instruction(Instruction::new("project", "행사 예산은 원 단위로 적는다."))
                .instruction(Instruction::new("memory", index))
                .tools([memory_read, memory_write])
                .context_source(RecentRuns::in_threads(others).limit(20))
                .context_source(Notices)
                .build()?)
        })
    }
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let project = Project::default();
    let model = ScriptedProvider::new()
        .then_call(
            "memory_write",
            json!({"path":"budget.md", "body":"예산은 30만 원입니다."}),
        )
        .then_text("예산을 기록했습니다.")
        .then_call("memory_read", json!({"path":"budget.md"}))
        .then_text("예산은 30만 원입니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .data(project.clone())
        .agent_resolver(project.clone())
        .model_provider(model.clone())
        .build()
        .await?;
    for (thread, prompt) in [
        ("t-a", "행사 예산 30만 원을 기억해 줘"),
        ("t-b", "행사 예산은 얼마야?"),
    ] {
        let run = runtime
            .run(RunRequest::new(thread, "instance:aa").message(Message::user(prompt)))
            .await?;
        let result = run.wait().await?;
        assert_eq!(result.outcome, Outcome::Succeeded);
        println!("{}", result.text());
    }
    let requests = model.requests();
    assert!(requests[2].instructions().contains("budget.md"));
    assert!(
        requests[2]
            .messages()
            .iter()
            .any(|m| m.text().contains("예산을 기록했습니다."))
    );
    assert!(
        requests[3]
            .messages()
            .iter()
            .any(|m| m.text().contains("예산은 30만 원입니다."))
    );
    let stored = runtime.stored_messages(&ThreadId::parse("t-b")?).await?;
    assert_eq!(
        stored
            .iter()
            .filter(|m| !m.visible && m.text().contains("금요일"))
            .count(),
        1
    );

    project
        .paused
        .store(true, std::sync::atomic::Ordering::Release);
    let stopped = runtime
        .run(RunRequest::new("t-a", "instance:aa"))
        .await?
        .wait()
        .await?;
    assert!(
        matches!(stopped.outcome, Outcome::Failed(ref e) if e.code() == ErrorCode::AgentNotFound)
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider, observers_delivered};
use stonetread::{FinishedRun, ObserverError, Outcome, RunObserver, callbacks::BoxFuture};

const MEMBERS: [(&str, &str, bool); 2] = [("search", "검색봇", true), ("summary", "정리봇", true)];

fn responders(
    text: &str,
    users: usize,
    agents: &[(&'static str, &str, bool)],
) -> Vec<&'static str> {
    if text.is_empty() {
        return vec![];
    }
    if let [(key, _, true)] = agents
        && users == 1
    {
        return vec![*key];
    }
    let mut called: Vec<_> = agents
        .iter()
        .filter(|(_, _, active)| *active)
        .filter_map(|(key, name, _)| text.find(&format!("@{name}")).map(|at| (at, *key)))
        .collect();
    called.sort_by_key(|(at, _)| *at);
    called.into_iter().map(|(_, key)| key).collect()
}

/// 검색 결과를 프로젝트에 게시한다.
#[tool(approval)]
async fn publish() -> ToolResult<String> {
    Ok("회의록을 게시했습니다.".into())
}

struct Handoff;

impl RunObserver for Handoff {
    fn run_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            // 이 워크플로에서는 정리봇만 검색봇에 추가 검색을 요청한다.
            if run.agent.as_str() == "summary"
                && run.outcome == Outcome::Succeeded
                && run.text().contains("@검색봇")
                && let Some(thread) = run.scope.conversation_id()
            {
                let mut request =
                    RunRequest::new(thread, "search").run_id(format!("{}-search", run.run_id));
                if let Some(who) = &run.requested_by {
                    request = request.requested_by(who.clone());
                }
                runtime.run(request).await?;
            }
            Ok(())
        })
    }
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let model = ScriptedProvider::new()
        .script(
            "search",
            [
                Reply::call("publish", json!({})),
                Reply::text("회의록을 게시했습니다."),
                Reply::text("11월 자료도 찾았습니다."),
            ],
        )
        .script(
            "summary",
            [Reply::text(
                "세 줄로 정리했습니다. @검색봇 11월 자료도 찾아 주세요.",
            )],
        );
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("search")
                .name("검색봇")
                .model("scripted:search")
                .tool(publish)
                .build()?,
        )
        .agent(
            Agent::builder("summary")
                .name("정리봇")
                .model("scripted:summary")
                .build()?,
        )
        .observer("handoff", Handoff)
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::new("user:jiyoung").name("지영");
    let text = "@검색봇 @정리봇 지난주 회의록을 찾아 정리해 줘";
    runtime
        .append(&thread, [Message::user(text).author(me.clone())])
        .await?;
    let called = responders(text, 2, &MEMBERS);
    assert_eq!(called, ["search", "summary"]);
    let search = runtime
        .run(RunRequest::new(&thread, called[0]).requested_by(me.clone()))
        .await?;
    let summary = runtime
        .run(
            RunRequest::new(&thread, called[1])
                .requested_by(me.clone())
                .starts_after(&search.run_id),
        )
        .await?;
    let Outcome::Interrupted(asks) = search.wait().await?.outcome else {
        panic!("게시 승인 필요")
    };
    assert!(model.requests_for("summary").is_empty());
    runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &me)
        .await?
        .wait()
        .await?;
    println!("{}", summary.wait().await?.text());
    observers_delivered(&runtime).await?;
    let next = runtime
        .run_handle(&RunRef::new(&thread, format!("{}-search", summary.run_id)))
        .await?;
    println!("{}", next.wait().await?.text());
    assert!(
        model.requests_for("summary")[0]
            .messages()
            .iter()
            .any(|m| m.text().contains("[검색봇] 회의록을 게시했습니다."))
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

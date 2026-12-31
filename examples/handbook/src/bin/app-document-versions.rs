//! 앱이 `ArtifactStore`를 구현해 문서의 버전을 보관한다. 실제 앱에서는 문서와 호출 키를
//! 한 트랜잭션으로 DB에 저장한다.
use serde_json::json;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use stonetread::Outcome;
use stonetread::artifact::{ArtifactRef, ArtifactStore, ArtifactWrite};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
#[cfg(test)]
use stonetread::{TaskStatus, task::TaskEvent};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug)]
struct Edition {
    reference: ArtifactRef,
    content: String,
    saved_by: String,
    approved_by: Option<String>,
}

#[derive(Debug, PartialEq)]
enum SaveError {
    /// 같은 호출 키로 다른 내용을 보냈다.
    KeyConflict,
    /// 읽은 뒤에 다른 사람이 저장했다. 현재 버전을 함께 알린다.
    Stale(u32),
}

/// 저장한 순서대로 쌓인 (호출 키, 버전).
#[derive(Clone, Default)]
struct Documents(Arc<Mutex<Vec<(String, Edition)>>>);

impl Documents {
    /// `base`는 수정하기 전에 읽은 버전이다. 새 문서는 0이다. `None`이면 확인하지 않는다.
    fn save_on(
        &self,
        write: ArtifactWrite<'_>,
        base: Option<u32>,
    ) -> Result<ArtifactRef, SaveError> {
        let mut entries = self.0.lock().unwrap();
        // 재시도를 먼저 확인한다. 이미 저장한 호출은 그 사이 버전이 올라도 성공이다.
        let saved = entries
            .iter()
            .find(|(key, e)| key == write.key && e.reference.task_id == write.task);
        if let Some((_, old)) = saved {
            let same = old.reference.name == write.name
                && old.content == write.content
                && old.saved_by == write.saved_by
                && old.approved_by.as_deref() == write.approved_by;
            return if same {
                Ok(old.reference.clone())
            } else {
                Err(SaveError::KeyConflict)
            };
        }
        let current = latest(&entries, write.task, write.name).map_or(0, |e| e.reference.revision);
        if base.is_some_and(|base| base != current) {
            return Err(SaveError::Stale(current));
        }
        let reference = ArtifactRef {
            task_id: write.task.to_owned(),
            name: write.name.to_owned(),
            revision: current + 1,
        };
        entries.push((
            write.key.to_owned(),
            Edition {
                reference: reference.clone(),
                content: write.content.to_owned(),
                saved_by: write.saved_by.to_owned(),
                approved_by: write.approved_by.map(str::to_owned),
            },
        ));
        Ok(reference)
    }
}

fn latest<'a>(entries: &'a [(String, Edition)], task: &str, name: &str) -> Option<&'a Edition> {
    entries
        .iter()
        .rev()
        .map(|(_, e)| e)
        .find(|e| e.reference.task_id == task && e.reference.name == name)
}

impl ArtifactStore for Documents {
    type Artifact = Edition;
    type StorageError = SaveError;

    fn save<'a>(
        &'a self,
        write: ArtifactWrite<'a>,
    ) -> BoxFuture<'a, Result<ArtifactRef, SaveError>> {
        Box::pin(async move { self.save_on(write, None) })
    }

    fn list<'a>(&'a self, task: &'a str) -> BoxFuture<'a, Result<Vec<Edition>, SaveError>> {
        Box::pin(async move {
            let entries = self.0.lock().unwrap();
            Ok(entries
                .iter()
                .map(|(_, e)| e)
                .filter(|e| e.reference.task_id == task)
                .filter(|e| {
                    latest(&entries, task, &e.reference.name)
                        .is_some_and(|last| last.reference == e.reference)
                })
                .cloned()
                .collect())
        })
    }

    fn read<'a>(
        &'a self,
        task: &'a str,
        name: &'a str,
        revision: Option<u32>,
    ) -> BoxFuture<'a, Result<Option<Edition>, SaveError>> {
        Box::pin(async move {
            let entries = self.0.lock().unwrap();
            Ok(match revision {
                None => latest(&entries, task, name).cloned(),
                Some(revision) => entries
                    .iter()
                    .map(|(_, e)| e)
                    .find(|e| {
                        e.reference.task_id == task
                            && e.reference.name == name
                            && e.reference.revision == revision
                    })
                    .cloned(),
            })
        })
    }
}

/// 문서를 저장한다. base에는 수정하기 전에 읽은 버전을 넣는다. 새 문서는 0이다.
#[tool]
async fn save_draft(
    cx: &ToolContext,
    name: String,
    content: String,
    base: u32,
) -> ToolResult<String> {
    let task = cx.scope().to_string();
    let editor = cx
        .requested_by()
        .ok_or_else(|| ToolError::new("요청자가 없습니다."))?;
    let write = ArtifactWrite {
        task: &task,
        key: cx.tool_call_id().as_str(),
        name: &name,
        content: content.as_str(),
        saved_by: editor.id(),
        approved_by: cx.approved_by().map(Author::id),
    };
    match cx.data::<Documents>().save_on(write, Some(base)) {
        Ok(saved) => Ok(format!("버전 {}로 저장했습니다.", saved.revision)),
        Err(SaveError::Stale(now)) => Err(ToolError::new(format!(
            "문서가 바뀌었습니다. 버전 {now}을 읽고 다시 수정하세요."
        ))),
        Err(SaveError::KeyConflict) => Err(ToolError::new("이미 다른 내용으로 저장한 호출입니다.")),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let documents = Documents::default();
    let draft =
        |content: &str, base: u32| json!({"name": "공지", "content": content, "base": base});
    let model = ScriptedProvider::new()
        .then_call("save_draft", draft("초안", 0))
        .then_call("save_draft", draft("오래된 내용에서 고친 글", 0))
        .then_call("save_draft", draft("수정본", 1))
        .then_text("수정본을 저장했습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("writer")
                .model("scripted")
                .tool(save_draft)
                .build()?,
        )
        .data(documents.clone())
        .build()
        .await?;
    let thread = ThreadId::parse("notice")?;
    let request = RunRequest::new(&thread, "writer")
        .message(Message::user("공지를 써 줘.").author(Author::user("editor")));
    let result = runtime.run(request).await?.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    model.assert_done();

    // 두 번째 저장은 버전 1을 읽지 않아 거절됐다. 이전 버전은 그대로 남는다.
    let task = documents.0.lock().unwrap()[0].1.reference.task_id.clone();
    let first = documents
        .read(&task, "공지", Some(1))
        .await
        .unwrap()
        .unwrap();
    let last = documents.read(&task, "공지", None).await.unwrap().unwrap();
    assert_eq!(
        (first.content.as_str(), last.content.as_str()),
        ("초안", "수정본")
    );
    assert_eq!(last.reference.revision, 2);
    assert_eq!(documents.list(&task).await.unwrap().len(), 1);
    assert!(
        documents
            .read(&task, "공지", Some(3))
            .await
            .unwrap()
            .is_none()
    );

    // 같은 호출을 다시 받으면 처음 버전을 돌려주고, 같은 키의 다른 내용은 거절한다.
    let key = documents.0.lock().unwrap()[0].0.clone();
    let retry = ArtifactWrite {
        task: &task,
        key: &key,
        name: "공지",
        content: "초안",
        saved_by: &first.saved_by,
        approved_by: None,
    };
    assert_eq!(documents.save(retry).await.unwrap().revision, 1);
    let other = ArtifactWrite {
        content: "바뀐 글",
        ..retry
    };
    assert_eq!(documents.save(other).await, Err(SaveError::KeyConflict));
    println!("공지 버전 {}: {}", last.reference.revision, last.content);
    runtime.shutdown().await;
    Ok(())
}

/// 검토 결과를 기다리는 동안 런타임을 다시 시작해도 한 업무의 초안 저장은 한 번으로 제한한다.
#[tokio::test]
async fn review_event_keeps_the_save_limit_after_restart() -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::ToolCallStatus;

    let documents = Documents::default();
    let store = MemoryStore::new();
    let thread = ThreadId::from("notice");
    let owner = Author::user("editor");
    let draft = |content: &str, base: u32| json!({"name":"공지","content":content,"base":base});
    let model = ScriptedProvider::new()
        .then_call("save_draft", draft("초안", 0))
        .then_call(
            "wait_agent",
            json!({"tasks":[],"mode":"any","timeout_ms":60000}),
        )
        .then_call("save_draft", draft("수정본", 1))
        .then_text("검토가 끝났습니다.");
    let writer = Agent::builder("writer")
        .model("scripted")
        .collaboration(Collaboration::new())
        .tool(save_draft)
        .tool_call_limit("save_draft", 1)
        .build()?;
    let app = || {
        Runtime::builder()
            .store(store.clone())
            .model_provider(model.clone())
            .agent(writer.clone())
            .data(documents.clone())
            .build()
    };

    let first = app().await?;
    let task = first
        .start_task(TaskRequest::new(
            &thread,
            "writer",
            &owner,
            "draft-1",
            "공지를 저장하고 검토 결과를 기다리세요.",
        ))
        .await?;
    let id = task.id().to_owned();
    let mut watch = first.watch_tasks(&thread, &owner).await?;
    let limit = Duration::from_secs(10);
    tokio::time::timeout(limit, async {
        while let Some(update) = watch.next().await {
            if update?
                .iter()
                .any(|t| t.id == id && t.status == TaskStatus::Waiting)
            {
                return Ok(());
            }
        }
        anyhow::bail!("검토 대기 전에 구독이 종료됐습니다.")
    })
    .await??;
    drop((watch, task));
    first.shutdown().await;
    drop(first);

    let second = app().await?;
    let resumed = second.task_handle(&thread, &id).await?;
    resumed
        .deliver_event(&owner, TaskEvent::new("review", "done-1", "revision-1")?)
        .await?;
    let done = tokio::time::timeout(limit, resumed.wait()).await??;
    assert_eq!(done.status, TaskStatus::Completed);
    let calls = resumed
        .tool_outcomes(&owner)
        .await?
        .into_iter()
        .filter(|call| call.tool == "save_draft")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].run_id, calls[1].run_id);
    assert_eq!(calls[0].status, ToolCallStatus::Succeeded);
    assert_eq!(calls[1].status, ToolCallStatus::Denied);
    {
        let editions = documents.0.lock().unwrap();
        assert_eq!(editions.len(), 1);
        assert_eq!(editions[0].1.content, "초안");
    }
    second.shutdown().await;
    model.assert_done();
    Ok(())
}

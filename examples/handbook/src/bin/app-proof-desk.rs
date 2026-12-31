//! 조류 도감 8쪽의 본문과 도판을 따로 검토하고 두 검토가 통과한 경우에만 인쇄 의견을 공개한다.
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider, ScriptedToolset};
use stonetread::{Ask, ClockOffset, RememberOffer, ToolCallStatus};
use stonetread::{
    Grant, GrantQuery, QuestionKind, Remember, TaskStatus, ToolEffect,
    task::{
        TaskAction, TaskEvent, TaskGraph, TaskInputKey, TaskInputStatus, TaskNode, TaskObservation,
    },
};

#[path = "app-proof-desk/typesetter.rs"]
mod typesetter;

const TTL: Duration = Duration::from_secs(120);
const LIMIT: Duration = Duration::from_secs(20);

struct Book {
    thread: ThreadId,
    editor: Author,
    store: MemoryStore,
    clock: ClockOffset,
}

impl Book {
    fn new() -> Self {
        let clock = ClockOffset::new();
        Self {
            thread: ThreadId::generate(),
            editor: Author::user("editor"),
            store: MemoryStore::with_clock(clock.clone()),
            clock,
        }
    }

    // 편집부가 고른 교정지에만 접근한다. 도구 인자로 다른 판본을 고를 수 없다.
    async fn open(&self, revision: u32, dpi: u16) -> Result<Desk<'_>> {
        let model = ScriptedProvider::new();
        let resource = format!("seabirds/page-8/photo/revision-{revision}");
        let offer = RememberOffer::for_resource("inspect", &resource, TTL)?;
        let plates = ScriptedToolset::new("plates")
            .account("illustrations")
            .account_owner(self.editor.clone())
            .tool("inspect", "선택한 도판의 인쇄 해상도를 읽는다.")
            .effect("inspect", ToolEffect::ReadOnly)
            .returns("inspect", json!({"revision":revision,"dpi":dpi}))
            .gate(move |_, _, _| {
                PermissionDecision::Approval(
                    Ask::new(format!("8쪽 도판 {revision}판을 검토할까요?"))
                        .remember(offer.clone()),
                )
            });
        let tray = Arc::new(OnceLock::<typesetter::Sheet>::new());
        let sheets = tray.clone();
        let read=Tool::builder("caption")
            .description("조판을 마친 교정지에서 도판 설명을 읽는다.")
            .input_schema(json!({"type":"object","properties":{"reference":{"type":"string"}},"required":["reference"]}))
            .function(move |_,args| {
                let sheets=sheets.clone();
                async move {
                    let sheet=sheets.get().filter(|s|args["reference"]==s.reference)
                        .ok_or_else(||ToolError::new("확인한 교정지가 없습니다."))?;
                    Ok::<_,ToolError>(sheet.lines.join("\n"))
                }
            }).effect(ToolEffect::ReadOnly).open();
        let agent = |key: &str| {
            Agent::builder(key)
                .model(format!("scripted:{key}"))
                .collaboration(Collaboration::new())
        };
        let rt = Runtime::builder()
            .clock(self.clock.clone())
            .store(self.store.clone())
            .model_provider(model.clone())
            .worker(stonetread::WorkerSettings {
                max_concurrent_runs: 2,
                flush_interval: Duration::from_millis(2),
                ..stonetread::WorkerSettings::default()
            })
            .delegated_approvals(true)
            .agent(agent("copy").tool(read).build()?)
            .agent(agent("art").toolset(plates.clone()).build()?)
            .agent(agent("editor").build()?)
            .build()
            .await?;
        Ok(Desk {
            book: self,
            rt,
            model,
            plates,
            tray,
            dpi,
        })
    }
}

struct Desk<'a> {
    book: &'a Book,
    rt: Runtime,
    model: ScriptedProvider,
    plates: ScriptedToolset,
    tray: Arc<OnceLock<typesetter::Sheet>>,
    dpi: u16,
}

impl Desk<'_> {
    async fn inspect(&self, id: &str, options: TaskOptions) -> stonetread::Result<TaskHandle> {
        self.model
            .queue_for("art", Reply::call("plates__inspect", json!({})));
        self.model
            .queue_for("art", Reply::text("도판 검토를 마쳤습니다."));
        self.rt
            .start_task(
                TaskRequest::new(
                    &self.book.thread,
                    "art",
                    &self.book.editor,
                    id,
                    "사진의 인쇄 해상도를 확인하세요.",
                )
                .options(options),
            )
            .await
    }

    // 예제의 편집자가 선택한 답을 재현한다. 실제 앱에서는 이 시점에 확인 화면을 연다.
    async fn approve(&self, task: &TaskHandle) -> Result<Grant> {
        let Book { thread, editor, .. } = self.book;
        let questions = task
            .wait_for_questions(editor)
            .await?
            .context("도판 열람 승인 누락")?;
        let [question] = questions.as_slice() else {
            anyhow::bail!("승인 요청은 한 건이어야 합니다")
        };
        ensure!(
            question.kind == QuestionKind::Approval
                && question.origin.task.as_deref() == Some(task.id())
        );
        ensure!(question.toolset.as_deref() == Some("plates"));
        let offer = question.remember.as_ref().context("허용 범위 누락")?;
        ensure!(
            offer.is_resource() && offer.expires_in == Some(TTL) && offer.upto == Remember::Thread
        );
        let answer = Answer::approve(&question.id).remember(Remember::Thread);
        self.rt.answer(thread, [answer], editor).await?;
        ensure!(task.wait().await?.status == TaskStatus::Completed);
        self.rt
            .grants(GrantQuery::new().thread(thread))
            .await?
            .into_iter()
            .find(|g| g.is_resource() && g.question_id.as_ref() == Some(&question.id))
            .context("판본 열람 권한 누락")
    }

    async fn unattended(&self, id: &str, options: TaskOptions, allowed: bool) -> Result<()> {
        let before = self.plates.calls().len();
        let task = self.inspect(id, options.refuse_questions(true)).await?;
        ensure!(task.wait().await?.status == TaskStatus::Completed);
        let calls = task.tool_outcomes(&self.book.editor).await?;
        let [call] = calls.as_slice() else {
            anyhow::bail!("도판 조회 기록 누락")
        };
        let expected = if allowed {
            ToolCallStatus::Succeeded
        } else {
            ToolCallStatus::Denied
        };
        ensure!(
            call.status == expected && self.plates.calls().len() == before + usize::from(allowed)
        );
        ensure!(
            self.rt
                .questions_for(&self.book.thread, &self.book.editor)
                .await?
                .is_empty()
        );
        Ok(())
    }

    async fn close(self) {
        self.rt.shutdown().await;
        self.model.assert_done();
    }
}

fn reuse() -> TaskOptions {
    TaskOptions::new().reuse_resource_grants(true)
}

async fn check_revisions() -> Result<()> {
    let book = Book::new();
    let first = book.open(1, 300).await?;
    let task = first.inspect("original-plate", reuse()).await?;
    first.approve(&task).await?;
    first.close().await;

    let same = book.open(1, 300).await?;
    same.unattended("same-sheet", reuse(), true).await?;
    same.unattended("no-opt-in", TaskOptions::new(), false)
        .await?;
    same.close().await;

    let next = book.open(2, 360).await?;
    next.unattended("changed", reuse(), false).await?;
    let grant = next
        .approve(&next.inspect("ask-again", reuse()).await?)
        .await?;
    next.unattended("retouched", reuse(), true).await?;
    next.rt.revoke_grant(grant.id, &book.editor).await?;
    next.unattended("revoked", reuse(), false).await?;
    next.approve(&next.inspect("renew", reuse()).await?).await?;
    book.clock.advance(TTL + Duration::from_secs(1));
    next.unattended("expired", reuse(), false).await?;
    next.close().await;
    Ok(())
}

// 조판기는 교정지 전체를 메시지로 보내지 않고, 편집부에서 확인한 교정지 번호만 전달한다.
async fn accept_sheet(desk: &Desk<'_>, copy: &TaskHandle, pause: Pause) -> Result<()> {
    let sheet = typesetter::reflow().await?;
    let reference = sheet.reference.clone();
    desk.tray
        .set(sheet)
        .ok()
        .context("같은 교정지를 두 번 수신했습니다")?;
    let by = &desk.book.editor;
    let key = TaskInputKey::event("typesetter", "caption-8");
    let event = TaskEvent::new("typesetter", "caption-8", &reference)?;
    let receipt = copy.deliver_event(by, event.clone()).await?;
    ensure!(receipt.status == TaskInputStatus::Queued);
    ensure!(copy.deliver_event(by, event.clone()).await? == receipt);
    ensure!(
        copy.deliver_event(
            by,
            TaskEvent::new("typesetter", "caption-8", "wrong-sheet")?
        )
        .await
        .is_err()
    );
    desk.model.queue_for(
        "copy",
        Reply::call("caption", json!({"reference":reference})),
    );
    desk.model.queue_for(
        "copy",
        Reply::text("두 줄로 나눠도 바다오리의 이름은 끊기지 않습니다."),
    );
    pause.release();
    ensure!(copy.wait().await?.status == TaskStatus::Completed);
    let scheduled = copy
        .input_receipt(by, key)
        .await?
        .context("조판 통지의 접수 기록 누락")?;
    let usage = copy.usage(by).await?;
    ensure!(scheduled.status == TaskInputStatus::Scheduled && scheduled.seq == receipt.seq);
    ensure!(usage.run_ids.len() == 2 && scheduled.run_id.as_ref() == usage.run_ids.last());
    ensure!(copy.deliver_event(by, event).await? == scheduled);
    let turns = desk.model.requests_for("copy");
    let resumed = turns.get(1).context("재개한 교정 작업 누락")?;
    let notices = resumed
        .messages()
        .iter()
        .filter(|m| m.text().contains(&reference))
        .count();
    ensure!(notices == 1);
    ensure!(
        copy.input_receipt(
            &Author::user("guest"),
            TaskInputKey::event("typesetter", "caption-8")
        )
        .await
        .is_err()
    );
    Ok(())
}

async fn verified_read(
    task: &TaskHandle,
    by: &Author,
    name: &str,
    source: Option<&str>,
) -> Result<bool> {
    let outcomes = task.tool_outcomes(by).await?;
    let [call] = outcomes.as_slice() else {
        return Ok(false);
    };
    Ok(call.tool == name
        && call.toolset.as_deref() == source
        && call.origin.task.as_deref() == Some(task.id())
        && call.effect == ToolEffect::ReadOnly
        && call.status == ToolCallStatus::Succeeded)
}

async fn review(dpi: u16) -> Result<Option<String>> {
    let book = Book::new();
    let desk = book.open(1, dpi).await?;
    let by = &book.editor;
    let graph = TaskGraph::new([
        TaskNode::new("copy"),
        TaskNode::new("art"),
        TaskNode::new("editor").after(["copy", "art"]),
    ])?;
    let plan = |c, a, e| graph.plan([("copy", c), ("art", a), ("editor", e)], 2);
    let pending = TaskObservation::pending;
    let initial = plan(pending(), pending(), pending())?;
    ensure!(
        initial
            .steps
            .iter()
            .filter(|s| s.action == TaskAction::Start)
            .map(|s| s.node.as_str())
            .eq(["copy", "art"])
    );

    let pause = Pause::new();
    desk.model.queue_for(
        "copy",
        Reply::text("조판 확인 전입니다.").pause_after(0, pause.clone()),
    );
    let (copy, art) = tokio::try_join!(
        desk.rt.start_task(TaskRequest::new(
            &book.thread,
            "copy",
            by,
            "p8-copy",
            "8쪽 설명의 줄바꿈을 확인하세요."
        )),
        desk.inspect("p8-photo", reuse())
    )?;
    pause.entered().await;
    desk.approve(&art).await?;
    let art_result = art.snapshot().await?;
    let art_obs = TaskObservation::from_snapshot(&art_result)?;
    let waiting = plan(
        TaskObservation::from_snapshot(&copy.snapshot().await?)?,
        art_obs.clone(),
        pending(),
    )?;
    ensure!(waiting.active == 1 && waiting.steps[2].action == TaskAction::Wait);
    accept_sheet(&desk, &copy, pause).await?;
    let copy_result = copy.snapshot().await?;
    let copy_obs = TaskObservation::from_snapshot(&copy_result)?
        .usable(verified_read(&copy, by, "caption", None).await?);
    // 도판이 300 dpi 미만이면 검토가 완료됐어도 인쇄 허가의 근거로 쓸 수 없다.
    let art_obs = art_obs.usable(
        verified_read(&art, by, "plates__inspect", Some("plates")).await? && desk.dpi >= 300,
    );
    let ready = plan(copy_obs.clone(), art_obs.clone(), pending())?;
    ensure!(desk.rt.stored_messages(&book.thread).await?.is_empty());
    let (decision, report) = match ready.steps[2].action {
        TaskAction::Start => {
            let notes = format!(
                "조판 검토: {}\n도판 검토: {} ({} dpi)",
                copy_result.result.context("조판 의견 누락")?,
                art_result.result.context("도판 의견 누락")?,
                desk.dpi
            );
            desk.model.queue_for(
                "editor",
                Reply::text(
                    "8쪽의 바다오리 표기와 도판 해상도를 확인했습니다. 인쇄할 수 있습니다.",
                ),
            );
            let final_note = desk
                .rt
                .start_task(TaskRequest::new(
                    &book.thread,
                    "editor",
                    by,
                    "p8-signoff",
                    &notes,
                ))
                .await?;
            let result = final_note.wait().await?;
            ensure!(result.status == TaskStatus::Completed);
            let editor_input = desk.model.requests_for("editor");
            ensure!(editor_input.len() == 1);
            ensure!(
                editor_input[0]
                    .messages()
                    .iter()
                    .any(|m| m.text().contains(&notes))
            );
            let message = final_note.publish_result(by).await?;
            ensure!(final_note.publish_result(by).await? == message);
            let rows = desk.rt.stored_messages(&book.thread).await?;
            ensure!(rows.len() == 1 && rows[0].id == message);
            (
                TaskObservation::from_snapshot(&result)?,
                Some(rows[0].content.clone()),
            )
        }
        TaskAction::Skip => {
            ensure!(ready.steps[2].blocked_by.as_deref() == Some("art"));
            ensure!(desk.rt.tasks(&book.thread).await?.len() == 2);
            (TaskObservation::skipped(), None)
        }
        _ => anyhow::bail!("검토 결과를 정산하지 못했습니다"),
    };
    ensure!(plan(copy_obs, art_obs, decision)?.is_settled());
    let key = TaskInputKey::event("typesetter", "caption-8");
    let before = copy.input_receipt(by, key.clone()).await?;
    desk.close().await;
    let reopened = book.open(1, dpi).await?;
    let restored = reopened.rt.task_handle(&book.thread, copy.id()).await?;
    ensure!(restored.input_receipt(by, key).await? == before);
    ensure!(
        reopened.rt.stored_messages(&book.thread).await?.len() == usize::from(report.is_some())
    );
    reopened.close().await;
    Ok(report)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tokio::time::timeout(LIMIT, async {
        let report = review(360).await?.context("인쇄 검토 결과가 없습니다")?;
        println!("조판 · 워커 인계 후 교정지 한 장을 확정하고 교정 작업을 한 번 재개했습니다.");
        println!("360 dpi · {report}");
        ensure!(review(150).await?.is_none());
        println!("150 dpi · 고해상도 도판으로 교체할 때까지 인쇄 의견을 보류합니다.");
        check_revisions().await?;
        println!("열람 승인 · 같은 판본 재사용, 교체·철회·만료 후 차단 확인");
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    #[tokio::test]
    async fn parallel_checks_publish_one_final_note_after_the_corrected_caption() -> Result<()> {
        ensure!(timeout(LIMIT, review(300)).await??.is_some());
        Ok(())
    }
    #[tokio::test]
    async fn a_completed_check_with_insufficient_resolution_blocks_signoff() -> Result<()> {
        ensure!(timeout(LIMIT, review(299)).await??.is_none());
        Ok(())
    }
    #[tokio::test]
    async fn the_reader_rechecks_the_edition_revocation_and_expiry() -> Result<()> {
        timeout(LIMIT, check_revisions()).await?
    }
    #[tokio::test]
    async fn another_editor_cannot_reuse_a_grant_for_the_same_image() -> Result<()> {
        timeout(LIMIT, async {
            let mut book = Book::new();
            let first = book.open(1, 300).await?;
            let task = first.inspect("original", reuse()).await?;
            first.approve(&task).await?;
            first.close().await;
            book.editor = Author::user("guest");
            let other = book.open(1, 300).await?;
            other.unattended("guest", reuse(), false).await?;
            other.close().await;
            Ok(())
        })
        .await?
    }

    #[tokio::test]
    async fn the_print_deadline_closes_an_unread_notice() -> Result<()> {
        timeout(LIMIT, async {
            let book = Book::new();
            let desk = book.open(1, 300).await?;
            let pause = Pause::new();
            desk.model
                .queue_for("copy", Reply::text("검토 중").pause_after(0, pause.clone()));
            let copy = desk
                .rt
                .start_task(
                    TaskRequest::new(
                        &book.thread,
                        "copy",
                        &book.editor,
                        "deadline",
                        "마감 전 검토",
                    )
                    .options(TaskOptions::new().task_timeout(Duration::from_secs(10))),
                )
                .await?;
            pause.entered().await;
            let event = TaskEvent::new("typesetter", "late", "revised-caption")?;
            let queued = copy.deliver_event(&book.editor, event.clone()).await?;
            ensure!(queued.status == TaskInputStatus::Queued);
            book.clock.advance(Duration::from_secs(11));
            let late = copy.deliver_event(&book.editor, event).await?;
            ensure!(
                late.seq == queued.seq
                    && late.run_id.is_none()
                    && late.status == TaskInputStatus::ClosedUnused
            );
            ensure!(copy.snapshot().await?.status == TaskStatus::Expired);
            pause.release();
            desk.close().await;
            Ok(())
        })
        .await?
    }

    #[tokio::test]
    async fn a_replacement_worker_commits_only_one_corrected_sheet() -> Result<()> {
        let sheet = timeout(LIMIT, typesetter::reflow()).await??;
        ensure!(sheet.lines == ["비 갠 아침 바위", "위의 바다오리"]);
        Ok(())
    }
}

//! examples/tools.md as tests.
//!
//! | block | lines | placed |
//! | --- | --- | --- |
//! | T1 | 23–74 | `tests/app/tools.rs`, verbatim |
//! | T2 | 196–200 | `tools_block_2(runtime, thread)` |
//! | T3 | 232–251 | `tools_block_3(runtime, thread)` |
//! | T4 | 321–327 | `tools_block_4(runtime, thread, ask, me)`, `use serde_json::json;` added |
//! | T5 | 347–354 | `tests/app/tools.rs` |
//!
//! Lint allowances for the page's code: `unused_variables` (T4's `agent`).
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod app;
mod support;

use std::time::Duration;
use stonetread::agui;

use serde_json::json;
use stonetread::ToolCallStatus;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ClockOffset, NewGrant};
use stonetread::{ErrorCode, Outcome, PendingQuestion, QuestionKind, Remember};
use support::{calls, questions, request_text, wait_idle, wait_until, within};

// ---- T2, lines 196–200 ----

#[rustfmt::skip]
async fn tools_block_2(runtime: &Runtime, thread: ThreadId) -> stonetread::Result<()> {
    let snapshot = agui::snapshot(runtime, &thread).await?;
    for q in snapshot.pending_questions.iter().filter(|q| q.kind == QuestionKind::Retry) {
        // 은행을 보고 이미 나갔으면 다시 보내지 않는다.
        runtime.answer(&thread, [Answer::reject(&q.id).reason("이미 보냈다")], &Author::user("1")).await?;
    }
    Ok(())
}

// ---- T3, lines 232–251 ----

#[rustfmt::skip]
async fn tools_block_3(runtime: &Runtime, thread: ThreadId) -> stonetread::Result<()> {
    let run = runtime
        .run(RunRequest::new(&thread, "assistant")
            .message(Message::user("내일 회의를 취소한다고 팀에 메일 보내 줘").author("user:1")))
        .await?;

    // 1. run이 승인 질문을 남기고 끝난다.
    let result = run.wait().await?;
    let Outcome::Interrupted(interrupts) = &result.outcome else { unreachable!() };
    let ask = &interrupts[0];
    println!("{}", ask.message);                   // "메일을 보낸다: team@example.com ..."

    // 2. 사람이 승인한다. 이어 갈 run의 handle이 돌아온다. 같은 사람이 시킨 그 agent의 줄 선 run이고,
    //    없으면 승인을 물은 run의 요청을 물려받은 run이 새로 생긴다.
    let resumed = runtime
        .answer(&thread, [Answer::approve(&ask.id)], &Author::user("1"))
        .await?;

    // 3. 그 run이 승인된 도구를 먼저 실행하고 답을 마저 쓴다.
    let result = resumed.wait().await?;
    println!("{}", result.text());                 // "팀에 메일을 보냈습니다."
    Ok(())
}

// ---- T4, lines 321–327 ----

#[rustfmt::skip]
#[allow(unused_variables)]
async fn tools_block_4(runtime: &Runtime, thread: ThreadId, ask: &PendingQuestion, me: Author) -> stonetread::Result<()> {
    use serde_json::json;

    let agent = Agent::builder("assistant")
        .model("qwen3.7-plus")
        .tool(stonetread::tools::ask_user())   // 모델이 wait를 고른다. .always_wait(), .never_wait()로 고정한다
        .build()?;

    // 답할 때. 돌아오는 handle은 답을 읽을 run의 것이다.
    runtime.answer(&thread, [Answer::reply(&ask.id, json!({"choice": "화요일"}))], &me).await?;
    Ok(())
}

// ---- tests ----

/// A Runtime with `assistant` holding the page's tools, and the fake services as data.
struct Setup {
    store: MemoryStore,
    clock: ClockOffset,
    provider: ScriptedProvider,
    mailer: app::Mailer,
    bank: app::Bank,
    git: app::Git,
    docs: app::Docs,
    runtime: Runtime,
}

impl Setup {
    async fn new(provider: ScriptedProvider) -> Self {
        Self::with(provider, app::Mailer::fake(), false).await
    }

    /// With `manual`, a Runtime with manual ticks on a clock the test moves.
    async fn with(provider: ScriptedProvider, mailer: app::Mailer, manual: bool) -> Self {
        let clock = ClockOffset::new();
        let store = MemoryStore::with_clock(clock.clone());
        let (bank, git) = (app::Bank::fake(), app::Git::fake());
        let docs = app::Docs::with([
            "11월 회의록: 예산을 정했다",
            "10월 회의록: 장소를 정했다",
            "행사 안내",
        ]);
        let runtime = Self::runtime(
            &store, &clock, &provider, &mailer, &bank, &git, &docs, manual,
        )
        .await;
        Self {
            store,
            clock,
            provider,
            mailer,
            bank,
            git,
            docs,
            runtime,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn runtime(
        store: &MemoryStore,
        clock: &ClockOffset,
        provider: &ScriptedProvider,
        mailer: &app::Mailer,
        bank: &app::Bank,
        git: &app::Git,
        docs: &app::Docs,
        manual: bool,
    ) -> Runtime {
        let agent = Agent::builder("assistant")
            .model("scripted")
            .tools([app::search, app::send_mail, app::transfer, app::push])
            .tool(app::plan_release_tool())
            .tool(stonetread::tools::ask_user())
            .build()
            .unwrap();
        let mut builder = support::builder(store, provider)
            .agent(agent)
            .data(mailer.clone())
            .data(bank.clone())
            .data(git.clone())
            .data(docs.clone())
            .clock(clock.clone());
        if manual {
            builder = builder.manual_ticks();
        }
        builder.build().await.unwrap()
    }

    /// A run of `assistant` for user:1 with this message.
    async fn ask(&self, thread: &ThreadId, text: &str) -> RunHandle {
        self.runtime
            .run(RunRequest::new(thread, "assistant").message(Message::user(text).author("user:1")))
            .await
            .unwrap()
    }

    async fn end(self) {
        self.runtime.shutdown().await;
        self.provider.assert_done();
    }
}

fn interrupts(result: &RunResult) -> Vec<PendingQuestion> {
    match &result.outcome {
        Outcome::Interrupted(asks) => asks.clone(),
        other => panic!("the run should be interrupted: {other:?}"),
    }
}

#[tokio::test]
async fn search_reads_the_apps_state_from_the_context() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call("search", json!({ "query": "회의록" }))
            .then_text("찾았습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    s.ask(&thread, "회의록 찾아 줘").await.wait().await?;

    assert_eq!(
        s.docs.searched(),
        [(thread.clone(), "회의록".to_owned(), 5)]
    );
    let told = request_text(&s.provider, 1);
    assert!(
        told.contains("11월 회의록: 예산을 정했다\n10월 회의록: 장소를 정했다"),
        "{told}"
    );
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn send_mail_asks_with_its_description_and_argument_values() -> stonetread::Result<()> {
    let s = Setup::new(ScriptedProvider::new().then_call(
        "send_mail",
        json!({ "body": "내일 회의는 취소합니다.", "subject": "회의 취소", "to": "team@example.com" }),
    ))
    .await;
    let thread = ThreadId::generate();
    let asks = interrupts(&s.ask(&thread, "메일 보내 줘").await.wait().await?);
    assert_eq!(
        asks[0].message,
        "메일을 보낸다: team@example.com, 회의 취소, 내일 회의는 취소합니다."
    );
    assert_eq!(asks[0].kind, QuestionKind::Approval);
    assert!(s.mailer.sent().is_empty());
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn a_transfer_up_to_100000_runs_without_asking() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call("transfer", json!({ "to": "민수", "amount": 100_000 }))
            .then_text("보냈습니다"),
    )
    .await;
    let result = s
        .ask(&ThreadId::generate(), "민수에게 10만 원")
        .await
        .wait()
        .await?;
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );
    let transfers = s.bank.transfers();
    assert_eq!(transfers.len(), 1);
    assert_eq!(transfers[0].amount, 100_000);
    assert_eq!(transfers[0].approver, None, "a gate opened it");
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn a_transfer_above_100000_asks() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new().then_call("transfer", json!({ "to": "민수", "amount": 100_001 })),
    )
    .await;
    let asks = interrupts(
        &s.ask(&ThreadId::generate(), "민수에게 보내 줘")
            .await
            .wait()
            .await?,
    );
    assert_eq!(asks[0].message, "민수에게 100001원을 보낼까요?");
    assert!(
        asks[0].expires_at.is_some(),
        "the gate gave the question an hour"
    );
    assert!(s.bank.transfers().is_empty());
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn an_unanswered_transfer_approval_expires_after_an_hour() -> stonetread::Result<()> {
    let s = Setup::with(
        ScriptedProvider::new()
            .then_call("transfer", json!({ "to": "민수", "amount": 200_000 }))
            .then_text("승인이 없어서 보내지 않았습니다"),
        app::Mailer::fake(),
        true,
    )
    .await;
    let control = s.runtime.test_control();
    let thread = ThreadId::generate();
    let asks = interrupts(&s.ask(&thread, "민수에게 20만 원").await.wait().await?);

    s.clock.advance(Duration::from_mins(61));
    control.tick_sweep().await;
    let question = questions(&s.store, &thread).await;
    assert_eq!(question[0].question_id, asks[0].id);
    assert_eq!(question[0].status, stonetread::QuestionStatus::Expired);
    assert_eq!(
        calls(&s.store, &thread).await[0].status,
        ToolCallStatus::Expired
    );

    // The agent's run carries on and the model is told.
    wait_until("the model to be told", || async {
        s.provider.requests().len() == 2
    })
    .await;
    wait_idle(&s.store, &thread).await;
    let told = request_text(&s.provider, 1);
    assert!(told.contains("expired"), "{told}");
    assert!(s.bank.transfers().is_empty());
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn a_transfer_above_10000000_is_refused_without_asking() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call("transfer", json!({ "to": "민수", "amount": 20_000_000 }))
            .then_text("보낼 수 없습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    let result = s.ask(&thread, "민수에게 2천만 원").await.wait().await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert_eq!(
        calls(&s.store, &thread).await[0].status,
        ToolCallStatus::Denied
    );
    assert!(request_text(&s.provider, 1).contains("한 번에 1,000만 원을 넘게 보낼 수 없다"));
    assert!(s.bank.transfers().is_empty());
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn an_approved_transfer_reads_who_approved_it() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call("transfer", json!({ "to": "민수", "amount": 300_000 }))
            .then_text("보냈습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    let asks = interrupts(&s.ask(&thread, "민수에게 30만 원").await.wait().await?);
    s.runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1"))
        .await?
        .wait()
        .await?;
    let transfers = s.bank.transfers();
    assert_eq!(transfers.len(), 1);
    assert_eq!(
        transfers[0].approver.as_ref().map(Author::id),
        Some("user:1")
    );
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn push_offers_remember_keyed_by_the_repo() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call("push", json!({ "repo": "acme/site", "branch": "feature" })),
    )
    .await;
    let asks = interrupts(
        &s.ask(&ThreadId::generate(), "push해 줘")
            .await
            .wait()
            .await?,
    );
    assert_eq!(asks[0].message, "acme/site에 push할까요?");
    let offer = asks[0].remember.as_ref().expect("push offers to remember");
    assert_eq!(offer.key, "github.push:acme/site");
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn push_to_main_is_refused_even_with_a_remembered_approval() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call("push", json!({ "repo": "acme/site", "branch": "main" }))
            .then_text("main에는 push하지 않았습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    // "항상"으로 기억한 승인.
    s.runtime
        .grant(
            NewGrant::new("assistant", "github.push:acme/site")
                .requested_by("user:1")
                .every_thread()
                .granted_by("user:1"),
        )
        .await?;
    let result = s.ask(&thread, "main에 push해 줘").await.wait().await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert_eq!(
        calls(&s.store, &thread).await[0].status,
        ToolCallStatus::Denied
    );
    assert!(s.git.pushes().is_empty());
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn the_approval_flow_of_the_page() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call(
                "send_mail",
                json!({ "to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다." }),
            )
            .then_text("팀에 메일을 보냈습니다."),
    )
    .await;
    let thread = ThreadId::generate();
    tools_block_3(&s.runtime, thread.clone()).await?;
    let sent = s.mailer.sent();
    assert_eq!(sent.len(), 1, "the mail is sent once");
    assert_eq!(sent[0].to, "team@example.com");
    assert_eq!(sent[0].by.as_ref().map(Author::id), Some("user:1"));
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn answering_twice_is_question_not_pending() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call(
                "send_mail",
                json!({ "to": "a@example.com", "subject": "s", "body": "b" }),
            )
            .then_text("보냈습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    let asks = interrupts(&s.ask(&thread, "보내 줘").await.wait().await?);
    let first = s
        .runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1"))
        .await?;
    let again = s
        .runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1"))
        .await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::QuestionNotPending);
    first.wait().await?;
    assert_eq!(s.mailer.sent().len(), 1);
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn remember_on_send_mail_is_remember_not_offered() -> stonetread::Result<()> {
    let s = Setup::new(ScriptedProvider::new().then_call(
        "send_mail",
        json!({ "to": "a@example.com", "subject": "s", "body": "b" }),
    ))
    .await;
    let thread = ThreadId::generate();
    let asks = interrupts(&s.ask(&thread, "보내 줘").await.wait().await?);
    let refused = s
        .runtime
        .answer(
            &thread,
            [Answer::approve(&asks[0].id).remember(Remember::Thread)],
            &Author::user("1"),
        )
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::RememberNotOffered);
    assert_eq!(
        agui::snapshot(&s.runtime, &thread)
            .await?
            .pending_questions
            .len(),
        1
    );
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn a_retry_question_is_answered_no_and_the_call_stays_unknown() -> stonetread::Result<()> {
    let hold = app::Hold::new();
    let mailer = app::Mailer::fake().holding(hold.clone());
    let provider = ScriptedProvider::new()
        .then_call(
            "send_mail",
            json!({ "to": "team@example.com", "subject": "취소", "body": "..." }),
        )
        .then_text("다시 보내지 않았습니다");
    // Process A asks, is approved, and dies while `send_mail` is held.
    let a = Setup::with(provider.clone(), mailer.clone(), true).await;
    let thread = ThreadId::generate();
    let asks = interrupts(&a.ask(&thread, "메일 보내 줘").await.wait().await?);
    a.runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1"))
        .await?;
    within("send_mail to start", hold.entered()).await;
    a.runtime.test_control().kill().await;
    hold.release();

    // Process B, on the same store and clock, takes the run over and asks whether to run it again.
    let b = Setup::runtime(
        &a.store, &a.clock, &provider, &mailer, &a.bank, &a.git, &a.docs, true,
    )
    .await;
    a.clock.advance(Duration::from_secs(17));
    b.test_control().tick_sweep().await;
    wait_until("the retry question", || async {
        agui::snapshot(&b, &thread)
            .await
            .unwrap()
            .pending_questions
            .iter()
            .any(|q| q.kind == QuestionKind::Retry)
    })
    .await;

    tools_block_2(&b, thread.clone()).await?;
    wait_idle(&a.store, &thread).await;

    let call = calls(&a.store, &thread).await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert!(
        request_text(&provider, 1).contains(not_run_again_sentence()),
        "{}",
        request_text(&provider, 1)
    );
    assert!(mailer.sent().is_empty());
    b.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// What the model is told when a person chose not to run an unknown call again, with the
/// reason the page's answer gives (`.reason("이미 보냈다")`). The engine's
/// sentence is not public.
fn not_run_again_sentence() -> &'static str {
    "A person chose not to run it again: 이미 보냈다."
}

#[tokio::test]
async fn ask_user_waits_when_the_model_says_so() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call(
                "ask_user",
                json!({ "question": "어느 요일로 할까요?", "wait": true }),
            )
            .then_text("화요일로 하겠습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    let asks = interrupts(&s.ask(&thread, "회의 잡아 줘").await.wait().await?);
    assert_eq!(asks[0].message, "어느 요일로 할까요?");
    let result = s
        .runtime
        .answer(
            &thread,
            [Answer::reply(&asks[0].id, json!("화요일"))],
            &Author::user("1"),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "화요일로 하겠습니다");
    assert!(request_text(&s.provider, 1).contains("화요일"));
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn ask_user_without_waiting_goes_on() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call(
                "ask_user",
                json!({ "question": "스테이징부터 할까요?", "wait": false }),
            )
            .then_text("우선 준비하겠습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    let result = s.ask(&thread, "릴리스 준비해 줘").await.wait().await?;
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );
    assert_eq!(result.text(), "우선 준비하겠습니다");
    let pending = agui::snapshot(&s.runtime, &thread).await?.pending_questions;
    assert_eq!(pending.len(), 1);
    assert!(!pending[0].blocking);
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn ask_user_answered_with_a_reply_reaches_the_model() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call(
                "ask_user",
                json!({ "question": "어느 요일?", "wait": true }),
            )
            .then_text("화요일로 잡았습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    let asks = interrupts(&s.ask(&thread, "회의 잡아 줘").await.wait().await?);
    tools_block_4(&s.runtime, thread.clone(), &asks[0], Author::user("1")).await?;
    wait_idle(&s.store, &thread).await;
    wait_until("the reading run's request", || async {
        s.provider.requests().len() == 2
    })
    .await;
    assert!(
        request_text(&s.provider, 1).contains("화요일"),
        "{}",
        request_text(&s.provider, 1)
    );
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn plan_release_posts_a_question_and_the_run_goes_on() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then_call("plan_release", json!({ "version": "1.4.0" }))
            .then_text("준비를 시작했습니다"),
    )
    .await;
    let thread = ThreadId::generate();
    let result = s
        .ask(&thread, "1.4.0 릴리스 준비해 줘")
        .await
        .wait()
        .await?;
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );

    let call = calls(&s.store, &thread).await.remove(0);
    let question = format!("{}:q1", call.tool_call_id);
    let pending = agui::snapshot(&s.runtime, &thread).await?.pending_questions;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, question.as_str());
    assert_eq!(pending[0].choices, ["보낸다", "보내지 않는다"]);
    assert!(request_text(&s.provider, 1).contains(&format!("질문 {question}의 답은")));
    // The card is the activity message `card-<question>`.
    let stored = s.runtime.stored_messages(&thread).await?;
    let card = format!("card-{question}");
    assert!(stored.iter().any(|m| m.id == card.as_str()), "{stored:?}");
    s.end().await;
    Ok(())
}

//! `.gate(f)` and `.may_answer(f)` take a plain value or a `Result`, from
//! a sync closure returning a ready future, a closure returning an `async move` block, an `async
//! fn` item, an async closure, or a closure that clones the application's state into its future.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use stonetread::agui;

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ErrorCode, GateError, Outcome, PendingQuestion, ToolCall};
use support::{approval_tool, builder, scripted_agent, within};

/// A tool without a gate of its own that counts its runs.
fn counted(runs: &Arc<AtomicUsize>) -> Tool {
    let runs = runs.clone();
    Tool::builder("send")
        .description("보낸다.")
        .input_schema(json!({ "type": "object" }))
        .function(move |_cx, _| {
            let runs = runs.clone();
            async move {
                runs.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ToolError>("sent")
            }
        })
}

/// The model calls `send`, then answers; what the model was told about the call.
fn calls_send() -> ScriptedProvider {
    ScriptedProvider::new()
        .then_call("send", json!({}))
        .then_text("끝")
}

/// Runs one request on `runtime` and returns the tool result the model read in its second
/// request.
async fn told(runtime: &Runtime, provider: &ScriptedProvider) -> stonetread::Result<String> {
    let thread = ThreadId::generate();
    let result = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("보내 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 2, "the run went on after the call");
    let told = requests[1]
        .messages()
        .last()
        .map_or_else(String::new, |message| message.text().to_owned());
    Ok(told)
}

#[tokio::test]
async fn a_gate_returning_a_plain_gate_is_taken() -> stonetread::Result<()> {
    let provider = calls_send();
    let runs = Arc::new(AtomicUsize::new(0));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        .gate(|_call, _cx| async { PermissionDecision::deny("참여자가 아니다") })
        .build()
        .await?;

    let told = told(&runtime, &provider).await?;
    assert!(told.contains("참여자가 아니다"), "{told}");
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_gate_written_as_an_async_closure_is_taken() -> stonetread::Result<()> {
    let provider = calls_send();
    let runs = Arc::new(AtomicUsize::new(0));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        .gate(async |call, cx| match cx.requested_by() {
            Some(who) if who.id() == "user:1" && call.name == "send" => {
                PermissionDecision::deny("user:1은 보낼 수 없다")
            }
            _ => PermissionDecision::Open,
        })
        .build()
        .await?;

    let told = told(&runtime, &provider).await?;
    assert!(told.contains("user:1은 보낼 수 없다"), "{told}");
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_gate_with_the_applications_state_clones_it_before_its_future() -> stonetread::Result<()>
{
    let provider = calls_send();
    let runs = Arc::new(AtomicUsize::new(0));
    let members: Arc<Vec<String>> = Arc::new(vec!["user:2".to_owned()]);
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        .gate(move |_call, cx| {
            let members = members.clone();
            async move {
                match cx.requested_by() {
                    Some(who) if members.iter().any(|member| member == who.id()) => {
                        PermissionDecision::Open
                    }
                    _ => PermissionDecision::deny("참여자가 아니다"),
                }
            }
        })
        .build()
        .await?;

    let told = told(&runtime, &provider).await?;
    assert!(told.contains("참여자가 아니다"), "{told}");
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// The gate as an `async fn` item.
async fn refuse_sending(call: ToolCall, _cx: ToolContext) -> PermissionDecision {
    if call.name == "send" {
        PermissionDecision::deny("보내기는 막혀 있다")
    } else {
        PermissionDecision::Open
    }
}

#[tokio::test]
async fn a_gate_written_as_an_async_fn_item_is_taken() -> stonetread::Result<()> {
    let provider = calls_send();
    let runs = Arc::new(AtomicUsize::new(0));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        .gate(refuse_sending)
        .build()
        .await?;

    let told = told(&runtime, &provider).await?;
    assert!(told.contains("보내기는 막혀 있다"), "{told}");
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_gate_that_decides_at_once_returns_a_ready_future() -> stonetread::Result<()> {
    let provider = calls_send();
    let runs = Arc::new(AtomicUsize::new(0));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        .gate(|call, _cx| {
            std::future::ready(PermissionDecision::deny(format!(
                "{}는 막혀 있다",
                call.name
            )))
        })
        .build()
        .await?;

    let told = told(&runtime, &provider).await?;
    assert!(told.contains("send는 막혀 있다"), "{told}");
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_gate_returning_a_result_is_taken() -> stonetread::Result<()> {
    let provider = calls_send();
    let runs = Arc::new(AtomicUsize::new(0));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        .gate(|_call, _cx| async {
            Ok::<_, GateError>(PermissionDecision::deny("규칙이 막았다"))
        })
        .build()
        .await?;

    let told = told(&runtime, &provider).await?;
    assert!(told.contains("규칙이 막았다"), "{told}");
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_gate_that_fails_refuses_the_call_and_the_run_goes_on() -> stonetread::Result<()> {
    let provider = calls_send();
    let runs = Arc::new(AtomicUsize::new(0));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        // Any `std::error::Error` becomes a `GateError`.
        .gate(|_call, _cx| async {
            Err::<PermissionDecision, _>(std::io::Error::other("the members table is down"))
        })
        .build()
        .await?;

    let told = told(&runtime, &provider).await?;
    assert!(
        told.contains(stonetread::sentences::PERMISSION_NOT_CHECKED),
        "{told}"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// A run of `send` with approval, interrupted; its question's id.
async fn asked(runtime: &Runtime, thread: &ThreadId) -> stonetread::Result<stonetread::QuestionId> {
    let result = runtime
        .run(
            RunRequest::new(thread, "assistant").message(Message::user("보내 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("the approval interrupts the run: {:?}", result.outcome);
    };
    Ok(asks[0].id.clone())
}

/// `runtime`'s `may_answer` lets only user:2 answer: the requester (user:1) is refused, user:2's
/// answer carries the run on.
async fn only_user_2_may_answer(
    runtime: Runtime,
    provider: ScriptedProvider,
) -> stonetread::Result<()> {
    let thread = ThreadId::generate();
    let question = asked(&runtime, &thread).await?;

    let refused = runtime
        .answer(&thread, [Answer::approve(&question)], &Author::user("1"))
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    runtime
        .answer(&thread, [Answer::approve(&question)], &Author::user("2"))
        .await?
        .wait()
        .await?;

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

fn approving() -> (ScriptedProvider, stonetread::RuntimeBuilder) {
    let provider = calls_send();
    let builder = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]));
    (provider, builder)
}

#[tokio::test]
async fn may_answer_written_as_an_async_closure_is_taken() -> stonetread::Result<()> {
    let (provider, builder) = approving();
    let runtime = builder
        .may_answer(async |_question, _answer, by| by.id() == "user:2")
        .build()
        .await?;
    only_user_2_may_answer(runtime, provider).await
}

/// `may_answer` as an `async fn` item.
async fn only_user_2(_question: PendingQuestion, _answer: Answer, by: Author) -> bool {
    by.id() == "user:2"
}

#[tokio::test]
async fn may_answer_written_as_an_async_fn_item_is_taken() -> stonetread::Result<()> {
    let (provider, builder) = approving();
    let runtime = builder.may_answer(only_user_2).build().await?;
    only_user_2_may_answer(runtime, provider).await
}

#[tokio::test]
async fn may_answer_that_decides_at_once_returns_a_ready_future() -> stonetread::Result<()> {
    let (provider, builder) = approving();
    let runtime = builder
        .may_answer(|_question, _answer, by| std::future::ready(by.id() == "user:2"))
        .build()
        .await?;
    only_user_2_may_answer(runtime, provider).await
}

#[tokio::test]
async fn may_answer_returning_a_bool_is_taken() -> stonetread::Result<()> {
    let (provider, builder) = approving();
    let runtime = builder
        // The future keeps the arguments it is given.
        .may_answer(|question, _answer, by| async move {
            question.requested_by.as_ref() != Some(&by) && by.id() == "user:2"
        })
        .build()
        .await?;
    only_user_2_may_answer(runtime, provider).await
}

#[tokio::test]
async fn may_answer_returning_a_result_is_taken() -> stonetread::Result<()> {
    let (provider, builder) = approving();
    let runtime = builder
        .may_answer(|_question, _answer, by| async move { Ok::<_, GateError>(by.id() == "user:2") })
        .build()
        .await?;
    only_user_2_may_answer(runtime, provider).await
}

#[tokio::test]
async fn may_answer_with_the_applications_state_clones_it_before_its_future()
-> stonetread::Result<()> {
    let (provider, builder) = approving();
    let deciders: Arc<Vec<String>> = Arc::new(vec!["user:2".to_owned()]);
    let runtime = builder
        .may_answer(move |_question, _answer, by| {
            let deciders = deciders.clone();
            async move { deciders.iter().any(|decider| decider == by.id()) }
        })
        .build()
        .await?;
    only_user_2_may_answer(runtime, provider).await
}

#[tokio::test]
async fn may_answer_that_fails_is_a_refusal() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_call("send", json!({}));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .may_answer(|_question, _answer, _by| async {
            Err::<bool, _>(GateError::new("the members table is down"))
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let question = asked(&runtime, &thread).await?;

    // Even the requester, whom the default rule would let answer.
    let refused = runtime
        .answer(&thread, [Answer::approve(&question)], &Author::user("1"))
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(
        agui::snapshot(&runtime, &thread)
            .await?
            .pending_questions
            .len(),
        1
    );

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_gate_that_panics_when_called_refuses_the_call_and_the_run_goes_on()
-> stonetread::Result<()> {
    let provider = calls_send();
    let runs = Arc::new(AtomicUsize::new(0));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        .gate(|_call, _cx| -> std::future::Ready<PermissionDecision> { panic!("the gate's bug") })
        .build()
        .await?;

    let told = told(&runtime, &provider).await?;
    assert!(
        told.contains(stonetread::sentences::PERMISSION_NOT_CHECKED),
        "{told}"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// A `may_answer` that panics refuses the answer; the caller of `answer()` gets
/// `ANSWER_NOT_ALLOWED`, not the panic.
async fn a_panicking_may_answer_refuses(
    runtime: Runtime,
    provider: ScriptedProvider,
) -> stonetread::Result<()> {
    let thread = ThreadId::generate();
    let question = asked(&runtime, &thread).await?;
    let answering = tokio::spawn({
        let runtime = runtime.clone();
        let thread = thread.clone();
        async move {
            runtime
                .answer(&thread, [Answer::approve(&question)], &Author::user("1"))
                .await
                .map(|_| ())
        }
    });
    let refused = answering.await.expect("the caller does not panic");
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(
        agui::snapshot(&runtime, &thread)
            .await?
            .pending_questions
            .len(),
        1
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn may_answer_that_panics_in_its_future_is_a_refusal() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_call("send", json!({}));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .may_answer(|_question, _answer, _by| async move {
            panic!("may_answer bug");
            #[allow(unreachable_code)]
            true
        })
        .build()
        .await?;
    a_panicking_may_answer_refuses(runtime, provider).await
}

#[tokio::test]
async fn may_answer_that_panics_when_called_is_a_refusal() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_call("send", json!({}));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .may_answer(|_question, _answer, _by| -> std::future::Ready<bool> {
            panic!("may_answer bug")
        })
        .build()
        .await?;
    a_panicking_may_answer_refuses(runtime, provider).await
}

/// A gate that never returns cannot hold a stop. `cancel_thread` ends the run
/// `cancelled` while the gate still waits, and the next run on the thread goes on.
#[tokio::test]
async fn a_gate_that_never_returns_does_not_hold_a_stop() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new()
        .then_call("send", json!({}))
        .then_text("다음 에이전트");
    let runs = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let gate_entered = entered.clone();
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![counted(&runs)]))
        .agent(scripted_agent("next", vec![]))
        .gate(move |_call, _cx| {
            let entered = gate_entered.clone();
            async move {
                entered.notify_one();
                std::future::pending::<PermissionDecision>().await
            }
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let stuck = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("보내 줘").author("user:1")),
        )
        .await?;
    within("the gate", entered.notified()).await;

    runtime.cancel_thread(&thread).await?;
    let result = within("the stopped run", stuck.wait()).await?;
    assert!(
        matches!(result.outcome, Outcome::Cancelled),
        "{:?}",
        result.outcome
    );
    let next = runtime
        .run(RunRequest::new(&thread, "next").message(Message::user("이어서").author("user:1")))
        .await?;
    let result = within("the next run", next.wait()).await?;
    assert_eq!(result.text(), "다음 에이전트");
    assert_eq!(runs.load(Ordering::SeqCst), 0, "the tool did not run");

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

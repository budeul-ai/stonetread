use serde_json::json;
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ErrorCode, GrantQuery, Outcome, Remember};

async fn runtime_with(
    provider: &ScriptedProvider,
    agent: Agent,
    data: impl Send + Sync + 'static,
) -> Result<Runtime, Box<dyn std::error::Error>> {
    Ok(Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(agent)
        .data(data)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?)
}

#[derive(Default, Clone)]
struct Mailer(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

/// 메일 발송기에 전달할 메시지를 기록한다.
#[tool(approval)]
async fn send_mail(
    cx: &ToolContext,
    to: String,
    subject: String,
    body: String,
) -> ToolResult<String> {
    cx.data::<Mailer>()
        .0
        .lock()
        .unwrap()
        .push(format!("{to}: {subject} — {body}"));
    Ok(format!("{to}에게 보냈다"))
}
/// 수취인, 송금액, 승인자 순서의 대역 기록.
type TransferRecord = (String, u64, Option<Author>);

#[derive(Default, Clone)]
struct Bank(std::sync::Arc<std::sync::Mutex<Vec<TransferRecord>>>);
#[derive(Default, Clone)]
struct Git(std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>);
/// 돈을 보낸다. 10만 원이 넘으면 승인을 받고, 1,000만 원이 넘으면 보내지 않는다.
#[tool(gate = transfer_gate)]
pub async fn transfer(cx: &ToolContext, to: String, amount: u64) -> ToolResult<String> {
    cx.data::<Bank>()
        .0
        .lock()
        .unwrap()
        .push((to.clone(), amount, cx.approved_by().cloned()));
    Ok(format!("{amount}원을 보냈다"))
}

fn transfer_gate(args: &TransferArgs, _cx: &ToolContext) -> PermissionDecision {
    if args.amount > 10_000_000 {
        PermissionDecision::deny("한 번에 1,000만 원을 넘게 보낼 수 없다") // 묻지 않고 거절한다
    } else if args.amount > 100_000 {
        PermissionDecision::approval(format!("{}에게 {}원을 보낼까요?", args.to, args.amount))
            .expires_in(Duration::from_hours(1)) // 한 시간 안에 답이 없으면 보내지 않는다
    } else {
        PermissionDecision::Open
    }
}

/// 저장소에 push한다.
#[tool(gate = push_gate, approval(remember = "github.push:{repo}"))]
pub async fn push(cx: &ToolContext, repo: String, branch: String) -> ToolResult<String> {
    cx.data::<Git>()
        .0
        .lock()
        .unwrap()
        .push((repo.clone(), branch.clone()));
    Ok(format!("{repo}에 {branch}를 push했다"))
}

fn push_gate(args: &PushArgs, _cx: &ToolContext) -> PermissionDecision {
    if args.branch == "main" {
        return PermissionDecision::deny("main에는 직접 push하지 않는다");
    }
    PermissionDecision::Open
}

async fn gate_refuses_without_asking() -> Result<(), Box<dyn std::error::Error>> {
    let provider = ScriptedProvider::new()
        .then_call("transfer", json!({"to": "민수", "amount": 20_000_000}))
        .then_text("한 번에 보낼 수 있는 금액을 넘었습니다");
    let bank = Bank::default();
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(transfer)
        .build()?;
    let runtime = runtime_with(&provider, agent, bank.clone()).await?;
    let thread = ThreadId::generate();

    let result = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("민수에게 2천만 원 보내 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;

    // 묻지 않고 거절했다. run은 끝까지 갔고, 열린 질문이 없고, 돈은 나가지 않았다.
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert_eq!(result.pending_questions.len(), 0);
    assert_eq!(bank.0.lock().unwrap().len(), 0);
    // 거절의 이유가 그 호출의 결과로 모델에게 갔다.
    assert!(
        provider.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("1,000만 원을 넘게"))
    );
    provider.assert_done();

    runtime.shutdown().await;
    Ok(())
}

async fn only_the_requester_may_approve() -> Result<(), Box<dyn std::error::Error>> {
    let provider = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
        .then_text("보냈습니다");
    let mailer = Mailer::default();
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(send_mail)
        .build()?;
    let runtime = runtime_with(&provider, agent, mailer.clone()).await?;
    let thread = ThreadId::generate();

    // requested_by를 주지 않았다. 사람 메시지의 글쓴이(user:1)가 시킨 사람이 된다.
    let result = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("팀에 회의 취소 메일 보내 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
    };

    // 시킨 사람이 아닌 user:2가 승인한다. 기본 규칙으로는 시킨 사람(user:1)만 답할 수 있다.
    let refused = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("2"))
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    // 아무것도 저장되지 않았다. 질문은 열려 있고 메일은 나가지 않았다.
    assert_eq!(runtime.snapshot(&thread).await?.pending_questions.len(), 1);
    assert_eq!(mailer.0.lock().unwrap().len(), 0);

    // 시킨 사람이 답하면 받는다.
    runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1"))
        .await?
        .wait()
        .await?;
    assert_eq!(mailer.0.lock().unwrap().len(), 1);
    provider.assert_done();

    runtime.shutdown().await;
    Ok(())
}

async fn remembered_approval_skips_the_second_question() -> Result<(), Box<dyn std::error::Error>> {
    let provider = ScriptedProvider::new()
        .then_call("push", json!({"repo": "acme/site", "branch": "feature"}))
        .then_call("push", json!({"repo": "acme/site", "branch": "fix"}))
        .then_text("두 브랜치를 push했습니다");
    let git = Git::default();
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(push)
        .build()?;
    let runtime = runtime_with(&provider, agent, git.clone()).await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    // 여기서도 메시지의 글쓴이(user:1)가 시킨 사람이다. 기억한 승인은 그 사람의 일에 맞는다.
    let result = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("feature와 fix를 push해 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("첫 push에서 물어야 한다: {:?}", result.outcome);
    };

    let offer = asks[0].remember.as_ref().expect("저장소별 동의");
    assert_eq!(offer.key, "github.push:acme/site");
    assert_eq!(offer.upto, Remember::Thread);
    let resumed = runtime
        .answer(
            &thread,
            [Answer::approve(&asks[0].id).remember(Remember::Thread)],
            &me,
        )
        .await?;
    let result = resumed.wait().await?;

    // 두 번째 push는 같은 키(github.push:acme/site)라서 묻지 않고 실행했다.
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert_eq!(git.0.lock().unwrap().len(), 2);
    let grants = runtime.grants(GrantQuery::new().granted_by(&me)).await?;
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].key, "github.push:acme/site");
    provider.assert_done();

    runtime.shutdown().await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    gate_refuses_without_asking().await?;
    only_the_requester_may_approve().await?;
    remembered_approval_skips_the_second_question().await?;
    println!("모든 검증을 통과했습니다.");
    Ok(())
}

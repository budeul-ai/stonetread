# 앱 테스트하기

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

네트워크와 데이터베이스 없이 앱을 테스트한다. MemoryStore와 정해 둔 대로 답하는 모델로 승인, 권한, 기다리지 않는 질문, agent 조립, observer를 테스트한다.

앱의 테스트에는 두 가지를 바꿔 끼운다. 저장소는 `MemoryStore`, 모델은 `ScriptedProvider`다. 둘 다
프레임워크에 들어 있고, 나머지(도구, resolver, observer, `Runtime`)는 운영과 같은 코드다. 앱의
데이터베이스와 메일 발송기 같은 것은 앱이 테스트용으로 만든다.

## 정해 둔 대로 답하는 모델

`ScriptedProvider`는 모델 요청을 받을 때마다 대본의 다음 줄을 낸다. `Call`은 도구 호출, `Text`는 답이다.
다른 모델 제공자처럼 등록하고, agent의 모델을 `"scripted"`로 둔다.

**Rust**

```rust
use serde_json::json;
use stonetread::testing::{Reply, ScriptedProvider};

let model = ScriptedProvider::new()
    .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
    .then_text("보냈습니다");

// 값싸게 복제되는 핸들이다. 하나는 Runtime에 주고, 하나는 테스트가 들고 있다가 받은 요청을 본다.
let runtime = Runtime::builder().model_provider(model.clone()) /* ... */;
model.queue(Reply::text("하나 더 보냈습니다")); // Runtime을 만든 뒤에 대본 끝에 더한다
let requests = model.requests();   // 지금까지 받은 모델 요청
```

**Python**

```python
from stonetread.testing import Call, ScriptedProvider, Text

model = ScriptedProvider([
    Call("send_mail", {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
    Text("보냈습니다"),
])

runtime = Runtime(model_providers=[model])   # 나머지 설정은 그대로
model.queue(Text("하나 더 보냈습니다"))          # Runtime을 만든 뒤에 대본 끝에 더한다
requests = model.requests                     # 지금까지 받은 모델 요청
```

- 대본이 다 떨어졌는데 요청이 오면 그 모델 요청은 실패하고(`MODEL_FAILED`), 글이 "the scripted model `m` was asked
  for reply 2, but its script has 1"처럼 몇 번째 답을 바랐는지 말한다. 테스트가 생각보다 모델을 많이 불렀다는 뜻이다.
- **테스트는 `model.assert_done()`으로 끝난다.** 셋을 본다: 대본의 답을 모두 썼는가, 대본이 빈 채로 온 요청이
  없는가, 대본의 호출이 그 요청이 내놓지 않은 도구를 부르지 않았는가(`then_call("send_mial", ..)` 같은 오타). 하나라도
  어긋나면 "the scripted model was not used as scripted:"와 어긋난 것의 목록으로 panic한다. 없는 도구를 부르는 답이
  일부러인 테스트는 그 답에 `.allow_unoffered()`를 붙인다(`Reply::call("no_such_tool", json!({})).allow_unoffered()`).
  수를 따로 보려면 `remaining()`(아직 쓰지 않은 답)과 `overdrawn()`(대본이 빈 채로 온 요청)을 읽는다. Python은
  `model.assert_done()`(같은 글로 `AssertionError`를 던진다), `model.remaining`, `model.overdrawn`이고, 일부러인
  답은 `Reply(.., allow_unoffered=True)`나 `Call(name, arguments, allow_unoffered=True)`다.
- `queue(reply)`는 `Runtime`을 만든 뒤에 대본 끝에 답을 더한다. 복제한 핸들끼리 대본을 나눠 쓰므로 `Runtime`이
  가진 쪽이 그 답을 낸다. 한 모델의 대본에는 `queue_for(model, reply)`로 더한다.
- `requests()`로 모델이 무엇을 보고 답했는지 테스트한다. 하나가 모델 요청 하나이고, `instructions()`가
  지침을 합친 글, `messages()`가 메시지 목록이다. 한 모델이 받은 것만 보려면 `requests_for(model)`이다.
- 테스트에만 쓰는 것은 `stonetread::testing`(Python `stonetread.testing`)에 따로 있다.
- **Python에서 실패한 hook과 도구의 로그.** 도구, resolver, observer 같은 hook이 예외를 내면 바인딩이
  `logging.getLogger("stonetread")`로 WARNING과 traceback을 남긴다. 도구를 일부러 실패시키는 테스트는 pytest의
  `caplog`로 그 로그를 읽거나, 그 logger의 level을 올려 조용히 한다(`logging.getLogger("stonetread").setLevel(logging.ERROR)`).
- **기다림에는 끝을 둔다.** 시작할 수 없는 run(열린 승인 뒤에 줄 선 run 같은 것)의 `wait()`는 끝없이 기다린다.
  테스트가 틀렸을 때 멈춰 있지 않고 실패하도록 Rust는 `tokio::time::timeout`, Python은
  `asyncio.wait_for(run.wait(), 5)`로 감싼다.

### agent가 여럿이면 대본도 모델마다

agent가 둘 이상인 테스트는 agent마다 모델을 따로 주고(`"scripted:writer"`), 대본도 그 모델마다 준다
(`script("writer", [..])`). 대본 하나를 나눠 쓰면 두 run이 모델을 부르는 차례에 따라 답이 서로 바뀔 수 있다.
모델의 이름이 대본에 없는 요청은 기본 대본(`then_*`)에서 받는다.

**Rust**

```rust
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};

#[tokio::test]
async fn each_agent_reads_its_own_script() -> anyhow::Result<()> {
    // agent마다 모델 하나, 모델마다 대본 하나. 두 run이 어느 차례로 모델을 불러도 각자 자기 대본에서 받는다.
    let model = ScriptedProvider::new()
        .script("writer", [Reply::text("초안입니다: 내일 회의는 취소합니다.")])
        .script("reviewer", [Reply::text("좋습니다. 그대로 보내도 됩니다.")]);
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("writer").model("scripted:writer").build()?)
        .agent(Agent::builder("reviewer").model("scripted:reviewer").build()?)
        .flush_interval(Duration::from_millis(1))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    // 한 메시지로 둘을 부른다. reviewer는 writer의 일이 끝난 뒤에 시작한다.
    let draft = runtime
        .run(RunRequest::new(&thread, "writer").message(Message::user("회의 취소 공지를 써 줘").author(me.clone())))
        .await?;
    let review = runtime
        .run(RunRequest::new(&thread, "reviewer").requested_by(me.clone()).starts_after(&draft.run_id))
        .await?;
    assert_eq!(draft.wait().await?.text(), "초안입니다: 내일 회의는 취소합니다.");
    assert_eq!(review.wait().await?.text(), "좋습니다. 그대로 보내도 됩니다.");

    // reviewer가 받은 요청에는 writer의 초안이 있다.
    assert!(model.requests_for("reviewer")[0].messages().iter().any(|m| m.text().contains("초안입니다")));
    model.assert_done(); // 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다

    runtime.shutdown().await;
    Ok(())
}
```

**Python**

```python
import pytest
from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text


@pytest.mark.asyncio
async def test_each_agent_reads_its_own_script():
    # agent마다 모델 하나, 모델마다 대본 하나. 두 run이 어느 차례로 모델을 불러도 각자 자기 대본에서 받는다.
    model = (
        ScriptedProvider()
        .script("writer", [Text("초안입니다: 내일 회의는 취소합니다.")])
        .script("reviewer", [Text("좋습니다. 그대로 보내도 됩니다.")])
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted:writer"), Agent("reviewer", model="scripted:reviewer")],
        flush_interval=0.001,
    ) as runtime:
        # 한 메시지로 둘을 부른다. reviewer는 writer의 일이 끝난 뒤에 시작한다.
        draft = await runtime.run("t-1", "writer", messages=[Message.user("회의 취소 공지를 써 줘", author="user:1")])
        review = await runtime.run("t-1", "reviewer", requested_by="user:1", starts_after=draft.run_id)
        assert (await draft.wait()).text == "초안입니다: 내일 회의는 취소합니다."
        assert (await review.wait()).text == "좋습니다. 그대로 보내도 됩니다."

        # reviewer가 받은 요청에는 writer의 초안이 있다.
        assert any("초안입니다" in m.text for m in model.requests_for("reviewer")[0].messages)
        model.assert_done()  # 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다
```

- 기본 대본은 agent가 하나인 테스트에 쓴다. agent가 하나여도 그 agent의 run 둘이 모델을 차례 없이 부를 수
  있으면, 먼저 것이 끝나기를 기다린 뒤에 다음 것을 시작해 차례를 정한다.

## 승인에서 멈추고 이어 가는지

[도구와 승인](tools.md)의 `send_mail`을 그대로 쓴다. 메일 발송기는 앱의 것을 테스트용으로
바꾼다. 보낸 것을 기억하기만 한다.

**Rust**

```rust
use app::{send_mail, Mailer};
use serde_json::json;
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::test]
async fn send_mail_waits_for_approval() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
        .then_text("보냈습니다");
    let mailer = Mailer::fake(); // 보내지 않고 기억만 한다

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("assistant").model("scripted").tool(send_mail).build()?)
        .data(mailer.clone())
        .flush_interval(Duration::from_millis(1)) // 테스트가 쓰기 주기를 오래 기다리지 않게
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    // 1. run이 승인 질문을 남기고 끝난다. 메일은 아직 나가지 않았다.
    let run = runtime
        .run(RunRequest::new(&thread, "assistant")
            .message(Message::user("팀에 회의 취소 메일 보내 줘").author("user:1"))
            .requested_by(me.clone()))
        .await?;
    let result = run.wait().await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
    };
    assert_eq!(mailer.sent().len(), 0);

    // 2. 승인을 기다리는 동안 한 번 더 말한다. assistant의 run은 줄에서 기다린다.
    let waiting = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("제목에 [공지]를 붙여 줘").author("user:1")))
        .await?;
    assert_eq!(waiting.status, RunStatus::Queued);

    // 3. 승인하면 따로 된 run이 생기지 않는다. 돌아오는 handle은 같은 사람(user:1)이 시켜 줄에서 기다리던 그 run의 것이다.
    let resumed = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &me).await?;
    assert_eq!(resumed.run_id, waiting.run_id);

    // 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
    let result = resumed.wait().await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert_eq!(result.text(), "보냈습니다");
    assert_eq!(mailer.sent().len(), 1);
    assert_eq!(model.requests().len(), 2); // 멈춰 있는 동안 모델을 부르지 않았다
    assert!(model.requests()[1].messages().iter().any(|m| m.text().contains("[공지]")));

    // 5. 같은 질문에 다시 답할 수 없다.
    let again = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &me).await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::QuestionNotPending);
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}
```

**Python**

```python
import pytest
from stonetread import Agent, Answer, MemoryStore, Message, QuestionNotPendingError, Runtime
from stonetread.testing import Call, ScriptedProvider, Text

from app.mail import FakeMailer
from app.tools import send_mail


@pytest.mark.asyncio
async def test_send_mail_waits_for_approval():
    model = ScriptedProvider([
        Call("send_mail", {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
        Text("보냈습니다"),
    ])
    mailer = FakeMailer()  # 보내지 않고 기억만 한다

    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted", tools=[send_mail])],
        data={"mailer": mailer},
        flush_interval=0.001,  # 테스트가 쓰기 주기를 오래 기다리지 않게
    ) as runtime:
        # 1. run이 승인 질문을 남기고 끝난다. 메일은 아직 나가지 않았다.
        run = await runtime.run(
            "t-1",
            "assistant",
            messages=[Message.user("팀에 회의 취소 메일 보내 줘", author="user:1")],
            requested_by="user:1",
        )
        result = await run.wait()
        assert result.outcome == "interrupted"
        assert mailer.sent == []
        ask = result.interrupts[0]

        # 2. 승인을 기다리는 동안 한 번 더 말한다. assistant의 run은 줄에서 기다린다.
        waiting = await runtime.run(
            "t-1", "assistant", messages=[Message.user("제목에 [공지]를 붙여 줘", author="user:1")]
        )
        assert waiting.status == "queued"

        # 3. 승인하면 따로 된 run이 생기지 않는다. 돌아오는 handle은 같은 사람(user:1)이 시켜 줄에서 기다리던 그 run의 것이다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        assert resumed.run_id == waiting.run_id

        # 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
        result = await resumed.wait()
        assert result.outcome == "succeeded"
        assert result.text == "보냈습니다"
        assert len(mailer.sent) == 1
        assert len(model.requests) == 2  # 멈춰 있는 동안 모델을 부르지 않았다
        assert any("[공지]" in m.text for m in model.requests[1].messages)

        # 5. 같은 질문에 다시 답할 수 없다.
        with pytest.raises(QuestionNotPendingError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        model.assert_done()
```

- 모델 요청은 둘이다. 첫 요청에 모델이 `send_mail`을 부르고, gate가 승인을 요구해 run이 끝난다.
  승인한 뒤에 시작하는 run은 모델을 부르기 전에 답이 온 `send_mail`을 실행하고, 그다음 쌓인 메시지를
  읽고 두 번째 요청을 보낸다.
- 이어 가기가 따로 된 run이 아니라는 것을 2와 3이 테스트한다. 2의 run은 메시지의 글쓴이가 시킨 사람(`requested_by`)이라서
  승인을 물은 run과 시킨 사람이 같다. 그런 run이 없었다면 `answer`가 승인을 물은 run의 요청을 물려받은
  run을 새로 만들어 그 handle을 돌려준다.
- 거절도 같은 모양으로 테스트한다. `Answer::reject`로 답하면 도구는 실행되지 않고, 대본의 다음 줄이
  거절을 받은 모델의 답이 된다.
- `error.code()`는 `ErrorCode`를 돌려준다. 값의 이름은 오류 코드를 PascalCase로 쓴 것이다
  (`QUESTION_NOT_PENDING`은 `QuestionNotPending`). Python의 예외 클래스에는 `Error`가 붙는다
  (`QuestionNotPendingError`).

## 거절, 답할 수 없는 사람, 기억한 승인

[도구와 승인](tools.md)의 `transfer`, `send_mail`, `push`를 쓴다. 은행과 git은 앱의 것을 테스트용으로 바꾼다.
셋 다 기본 규칙 그대로다. 앱이 `Runtime`에 gate나 `may_answer`를 주었다면 테스트의 `Runtime`에도 같은 것을 준다.

**Rust**

```rust
use app::{push, send_mail, transfer, Bank, Git, Mailer};
use serde_json::json;
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

async fn runtime_with(model: &ScriptedProvider, agent: Agent, data: impl Send + Sync + 'static) -> anyhow::Result<Runtime> {
    Ok(Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .data(data)
        .flush_interval(Duration::from_millis(1))
        .build()
        .await?)
}

#[tokio::test]
async fn gate_refuses_without_asking() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("transfer", json!({"to": "민수", "amount": 20_000_000}))
        .then_text("한 번에 보낼 수 있는 금액을 넘었습니다");
    let bank = Bank::fake();
    let agent = Agent::builder("assistant").model("scripted").tool(transfer).build()?;
    let runtime = runtime_with(&model, agent, bank.clone()).await?;
    let thread = ThreadId::generate();

    let result = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("민수에게 2천만 원 보내 줘").author("user:1")))
        .await?
        .wait()
        .await?;

    // 묻지 않고 거절했다. run은 끝까지 갔고, 열린 질문이 없고, 돈은 나가지 않았다.
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert_eq!(result.pending_questions.len(), 0);
    assert_eq!(bank.transfers().len(), 0);
    // 거절의 이유가 그 호출의 결과로 모델에게 갔다.
    assert!(model.requests()[1].messages().iter().any(|m| m.text().contains("1,000만 원을 넘게")));
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn only_the_requester_may_approve() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
        .then_text("보냈습니다");
    let mailer = Mailer::fake();
    let agent = Agent::builder("assistant").model("scripted").tool(send_mail).build()?;
    let runtime = runtime_with(&model, agent, mailer.clone()).await?;
    let thread = ThreadId::generate();

    // requested_by를 주지 않았다. 사람 메시지의 글쓴이(user:1)가 시킨 사람이 된다.
    let result = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("팀에 회의 취소 메일 보내 줘").author("user:1")))
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
    };

    // 시킨 사람이 아닌 user:2가 승인한다. 기본 규칙으로는 시킨 사람(user:1)만 답할 수 있다.
    let refused = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("2")).await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    // 아무것도 저장되지 않았다. 질문은 열려 있고 메일은 나가지 않았다.
    assert_eq!(runtime.snapshot(&thread).await?.pending_questions.len(), 1);
    assert_eq!(mailer.sent().len(), 0);

    // 시킨 사람이 답하면 받는다.
    runtime.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1")).await?.wait().await?;
    assert_eq!(mailer.sent().len(), 1);
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn remembered_approval_skips_the_second_question() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("push", json!({"repo": "acme/site", "branch": "feature"}))
        .then_call("push", json!({"repo": "acme/site", "branch": "fix"}))
        .then_text("두 브랜치를 push했습니다");
    let git = Git::fake();
    let agent = Agent::builder("assistant").model("scripted").tool(push).build()?;
    let runtime = runtime_with(&model, agent, git.clone()).await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    // 여기서도 메시지의 글쓴이(user:1)가 시킨 사람이다. 기억한 승인은 그 사람의 일에 맞는다.
    let result = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("feature와 fix를 push해 줘").author("user:1")))
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("첫 push에서 물어야 한다: {:?}", result.outcome);
    };

    // "이 thread에서 계속"으로 승인한다. push_gate가 기억을 내놓았으므로 받는다.
    let resumed = runtime
        .answer(&thread, [Answer::approve(&asks[0].id).remember(Remember::Thread)], &me)
        .await?;
    let result = resumed.wait().await?;

    // 두 번째 push는 같은 키(github.push:acme/site)라서 묻지 않고 실행했다.
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert_eq!(git.pushes().len(), 2);
    let grants = runtime.grants(GrantQuery::new().granted_by(&me)).await?;
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].key, "github.push:acme/site");
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}
```

**Python**

```python
import pytest
from stonetread import Agent, Answer, AnswerNotAllowedError, MemoryStore, Message, Runtime
from stonetread.testing import Call, ScriptedProvider, Text

from app.bank import FakeBank
from app.git import FakeGit
from app.mail import FakeMailer
from app.tools import push, send_mail, transfer


def runtime_with(model, tool, data):
    return Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted", tools=[tool])],
        data=data,
        flush_interval=0.001,
    )


@pytest.mark.asyncio
async def test_gate_refuses_without_asking():
    model = ScriptedProvider([Call("transfer", {"to": "민수", "amount": 20_000_000}), Text("한 번에 보낼 수 있는 금액을 넘었습니다")])
    bank = FakeBank()
    async with runtime_with(model, transfer, {"bank": bank}) as runtime:
        run = await runtime.run("t-1", "assistant", messages=[Message.user("민수에게 2천만 원 보내 줘", author="user:1")])
        result = await run.wait()

        # 묻지 않고 거절했다. run은 끝까지 갔고, 열린 질문이 없고, 돈은 나가지 않았다.
        assert result.outcome == "succeeded"
        assert result.pending_questions == []
        assert bank.transfers == []
        # 거절의 이유가 그 호출의 결과로 모델에게 갔다.
        assert any("1,000만 원을 넘게" in m.text for m in model.requests[1].messages)
        model.assert_done()


@pytest.mark.asyncio
async def test_only_the_requester_may_approve():
    model = ScriptedProvider([
        Call("send_mail", {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
        Text("보냈습니다"),
    ])
    mailer = FakeMailer()
    async with runtime_with(model, send_mail, {"mailer": mailer}) as runtime:
        # requested_by를 주지 않았다. 사람 메시지의 글쓴이(user:1)가 시킨 사람이 된다.
        run = await runtime.run("t-1", "assistant", messages=[Message.user("팀에 회의 취소 메일 보내 줘", author="user:1")])
        ask = (await run.wait()).interrupts[0]

        # 시킨 사람이 아닌 user:2가 승인한다. 기본 규칙으로는 시킨 사람(user:1)만 답할 수 있다.
        with pytest.raises(AnswerNotAllowedError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:2")
        # 아무것도 저장되지 않았다. 질문은 열려 있고 메일은 나가지 않았다.
        assert len((await runtime.snapshot("t-1"))["pendingQuestions"]) == 1
        assert mailer.sent == []

        # 시킨 사람이 답하면 받는다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        await resumed.wait()
        assert len(mailer.sent) == 1
        model.assert_done()


@pytest.mark.asyncio
async def test_remembered_approval_skips_the_second_question():
    model = ScriptedProvider([
        Call("push", {"repo": "acme/site", "branch": "feature"}),
        Call("push", {"repo": "acme/site", "branch": "fix"}),
        Text("두 브랜치를 push했습니다"),
    ])
    git = FakeGit()
    async with runtime_with(model, push, {"git": git}) as runtime:
        # 여기서도 메시지의 글쓴이(user:1)가 시킨 사람이다. 기억한 승인은 그 사람의 일에 맞는다.
        run = await runtime.run("t-1", "assistant", messages=[Message.user("feature와 fix를 push해 줘", author="user:1")])
        ask = (await run.wait()).interrupts[0]

        # "이 thread에서 계속"으로 승인한다. push_gate가 기억을 내놓았으므로 받는다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id, remember="thread")], by="user:1")
        result = await resumed.wait()

        # 두 번째 push는 같은 키(github.push:acme/site)라서 묻지 않고 실행했다.
        assert result.outcome == "succeeded"
        assert len(git.pushes) == 2
        grants = await runtime.grants(granted_by="user:1")
        assert [g.key for g in grants] == ["github.push:acme/site"]
        model.assert_done()
```

- **거절은 질문을 남기지 않는다.** run은 끝까지 가고, 그 tool call의 상태는 `denied`다. 모델은 이유를 도구의
  결과로 받는다. 모델 요청이 둘이라는 것으로 거절 뒤에도 run이 계속된 것을 본다.
- **답할 수 없는 사람의 답은 아무것도 바꾸지 않는다.** 기본 규칙에서 승인은 물은 run을 시킨 사람이 한다.
  toolset에 계정의 주인이 적혀 있으면 주인이다([스킬과 toolset 쓰기](skills-and-toolsets.md#누가-승인하는가)).
  `may_answer`를 준 앱은 그 함수의 규칙을 같은 모양으로 테스트한다.
- **기억한 승인은 답과 함께 저장된다.** 같은 agent, 같은 키, 같은 계정, 같은 시킨 사람, 같은 thread의 다음
  호출에 맞는다. 다른 thread에서나 다른 사람이 시키면 다시 묻는다. `main`으로의 push는 기억한 승인이 있어도
  gate가 거절한다. gate가 기억한 승인보다 먼저다.
- 기억을 내놓지 않은 `send_mail`의 질문에 `remember`를 붙여 답하면 `REMEMBER_NOT_OFFERED`다.

## 기다리지 않는 질문의 답을 다음 단계에서 읽는지

agent가 `ask_user(wait=false)`로 묻고 나서 빌드를 돌리고, 빌드가 도는 중에 답이 온다. 같은 run의 다음
단계가 답을 읽어야 한다([도는 run에 온 입력과 기다리지 않는 질문](../design/mid-run-input.md)).
`build`와 `deploy`는 앱의 도구이고, `Hold`는 앱이 테스트용으로 만든 것이다. 도구가 들어오면 알리고,
풀어 줄 때까지 붙잡아 둔다.

**Rust**

```rust
use app::{build, deploy, Hold};
use serde_json::json;
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::tools;

#[tokio::test]
async fn reads_the_answer_at_the_next_step() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question": "스테이징부터 할까요?", "wait": false}))  // 단계 1
        .then_call("build", json!({}))                                                      // 단계 2
        .then_call("deploy", json!({"env": "staging"}))                                     // 단계 3
        .then_text("스테이징에 배포했습니다");
    let building = Hold::new(); // 테스트가 build()를 붙잡아 둔다

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("deployer").model("scripted")
            .tool(build).tool(deploy).tool(tools::ask_user()).build()?)
        .data(building.clone())
        .flush_interval(Duration::from_millis(1))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    let run = runtime
        .run(RunRequest::new(&thread, "deployer")
            .message(Message::user("릴리스 준비해서 배포해 줘").author(me.clone())))
        .await?;

    // 1. build()가 도는 중이다. 질문은 열려 있고 run은 끝나지 않았다.
    building.entered().await;
    let question = runtime.snapshot(&thread).await?.pending_questions.remove(0);

    // 2. 답한다. 새 run이 생기지 않고, 돌아오는 handle은 답을 읽을 run의 것이다.
    let reader = runtime
        .answer(&thread, [Answer::reply(&question.id, json!("스테이징부터"))], &me)
        .await?;
    assert_eq!(reader.run_id, run.run_id);
    building.release();

    // 3. 단계 3의 모델 요청에 답이 들어 있다. 단계 2의 요청에는 없다.
    let result = run.wait().await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    let seen = |i: usize| model.requests()[i].messages().iter().any(|m| m.text().contains("스테이징부터"));
    assert!(!seen(1) && seen(2));
    assert_eq!(runtime.snapshot(&thread).await?.pending_questions.len(), 0);
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}
```

**Python**

```python
import pytest
from stonetread import Agent, Answer, MemoryStore, Message, Runtime, tools
from stonetread.testing import Call, ScriptedProvider, Text

from app.testing import Hold
from app.tools import build, deploy


@pytest.mark.asyncio
async def test_reads_the_answer_at_the_next_step():
    model = ScriptedProvider([
        Call("ask_user", {"question": "스테이징부터 할까요?", "wait": False}),  # 단계 1
        Call("build", {}),                                                    # 단계 2
        Call("deploy", {"env": "staging"}),                                   # 단계 3
        Text("스테이징에 배포했습니다"),
    ])
    building = Hold()  # 테스트가 build()를 붙잡아 둔다

    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("deployer", model="scripted", tools=[build, deploy, tools.ask_user()])],
        data={"building": building},
        flush_interval=0.001,
    ) as runtime:
        run = await runtime.run(
            "t-1", "deployer", messages=[Message.user("릴리스 준비해서 배포해 줘", author="user:1")]
        )

        # 1. build()가 도는 중이다. 질문은 열려 있고 run은 끝나지 않았다.
        await building.entered()
        question = (await runtime.snapshot("t-1"))["pendingQuestions"][0]

        # 2. 답한다. 새 run이 생기지 않고, 돌아오는 handle은 답을 읽을 run의 것이다.
        reader = await runtime.answer("t-1", [Answer.reply(question["id"], "스테이징부터")], by="user:1")
        assert reader.run_id == run.run_id
        building.release()

        # 3. 단계 3의 모델 요청에 답이 들어 있다. 단계 2의 요청에는 없다.
        result = await run.wait()
        assert result.outcome == "succeeded"
        seen = lambda i: any("스테이징부터" in m.text for m in model.requests[i].messages)
        assert not seen(1) and seen(2)
        assert (await runtime.snapshot("t-1"))["pendingQuestions"] == []
        model.assert_done()
```

- 단계 1에서 `ask_user(wait=false)`는 질문을 남기고 "물었다"로 바로 성공한다. run은 끝나지 않고 단계
  2에서 `build()`를 부른다.
- `build()`가 도는 동안 답이 온다. 단계 2의 모델 요청은 이미 나갔으므로 답이 없다. run은 단계 3의 모델을
  부르기 직전에 자기에게 온 답을 읽는다.
- `answer`가 돌려주는 handle은 답을 읽을 run의 것이다. 물은 run이 돌고 있으니 그 run이다. 이미 끝났다면
  그 agent의 새 run이 생기고 그 handle이 돌아온다.
- 답은 메시지로도 온다. 화면이 `metadata.stonetread.questionId`를 실어 보내면 `receive`가 같은 답으로
  읽는다. 이 테스트는 `answer`로 한다.

## 모델이 답하는 중에 사람이 쓸 때

위의 `Hold`는 도구를 붙잡아 둔다. 모델이 답을 쓰는 동안을 붙잡으려면 `ScriptedProvider`의 답에 `Pause`를 건다.
`Reply::text(..).pause_after(n, pause.clone())`인 답은 이벤트 n개를 낸 뒤 멈추고, 테스트가 `pause.release()`를
부를 때까지 기다린다. `pause.entered()`는 답이 거기에 닿으면 끝난다. 잠을 재우지 않고 차례를 정한다.

**Rust**

```rust
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};

#[tokio::test]
async fn a_message_sent_while_the_model_answers_waits_for_the_next_run() -> anyhow::Result<()> {
    let answering = Pause::new();
    let model = ScriptedProvider::new()
        // 첫 답은 글 조각 하나를 낸 뒤 멈춘다. 테스트가 풀 때까지 모델은 답을 쓰는 중이다.
        .then(Reply::text("지난주 회의록은 셋입니다.").in_pieces(4).pause_after(1, answering.clone()))
        .then_text("작년 것도 찾아 두겠습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("assistant").model("scripted").build()?)
        .flush_interval(Duration::from_millis(1))
        .build()
        .await?;
    let thread = ThreadId::generate();

    let first = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("지난주 회의록 찾아 줘").author("user:1")))
        .await?;
    answering.entered().await; // 모델이 첫 답을 쓰는 중이다

    // 그사이에 같은 사람이 더 쓴다. 도는 run은 마지막 답을 쓰는 중이라 읽을 다음 단계가 없다. 새 run이 줄에 선다.
    let more = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("작년 것도").author("user:1")))
        .await?;
    assert_eq!(more.status, RunStatus::Queued);
    answering.release();

    assert_eq!(first.wait().await?.text(), "지난주 회의록은 셋입니다.");
    assert_eq!(more.wait().await?.text(), "작년 것도 찾아 두겠습니다.");
    assert!(model.requests()[1].messages().iter().any(|m| m.text().contains("작년 것도")));
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}
```

- 모델이 도구를 부른 단계에서 멈췄다면, 같은 사람이 더 쓴 메시지는 그 run이 다음 단계에서 읽는다(`merged`).
  [위](#기다리지-않는-질문의-답을-다음-단계에서-읽는지)와 같은 규칙이다. 이 테스트는 마지막 답을 쓰는 중이라
  다음 단계가 없는 경우다.
- `Pause`와 `Reply`의 다른 모양(실패하는 답, 끝을 알리지 않고 끝나는 답 같은 것)은 Rust에만 있다. Python의
  `ScriptedProvider`에는 `Pause`가 없다.

## 도구 하나를 직접 부르기

`Runtime` 없이 도구 하나의 코드만 테스트한다. `tool_context(agent)`가 도구가 받을 문맥을 만든다.

**Rust**

```rust
use app::{send_mail, Mailer};
use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::tool_context;

#[tokio::test]
async fn send_mail_says_whom_it_sent_to() {
    let mailer = Mailer::fake();
    let cx = tool_context("assistant").requested_by(Author::user("1")).data(mailer.clone()).build();

    // .call(..)은 ToolResult<ToolOutput>을 돌려준다. 모델이 읽는 글은 .content다.
    // ToolError는 std::error::Error가 아니라서 ?로 anyhow에 넘기지 못한다. .expect(..)로 받는다.
    let out = send_mail()
        .call(cx, json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
        .await
        .expect("send_mail이 실패하면 안 된다");
    assert_eq!(out.content, "team@example.com에게 보냈다");
    assert_eq!(mailer.sent().len(), 1);
}
```

**Python**

```python
import pytest
from stonetread.testing import tool_context

from app.mail import FakeMailer
from app.tools import send_mail


@pytest.mark.asyncio
async def test_send_mail_says_whom_it_sent_to():
    mailer = FakeMailer()
    ctx = tool_context("assistant", requested_by="user:1", data={"mailer": mailer})

    # await tool.call(..)은 모델이 읽는 글(str)을 돌려준다. 실패하면 ToolError를 던진다.
    out = await send_mail.call(ctx, {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."})
    assert out == "team@example.com에게 보냈다"
    assert len(mailer.sent) == 1
```

- `.call(..)`은 runtime이 하듯이 도구를 부른다. gate는 거치지 않는다. gate는 runtime이 부르는 것이라, gate를
  테스트하려면 위처럼 `Runtime`을 거친다.
- Python에서 원래의 함수는 `send_mail.fn`이다. 인자를 이름으로 받는다(`await send_mail.fn(ctx, to=.., ..)`).

## agent 조립을 테스트하기

[앱의 기억 정책](memory.md)의 `Instances`를 테스트한다. 두 가지를 본다. thread A에서 들은 것이
B에서 AA의 모델 요청에 들어가는지, 그리고 멈춘 인스턴스를 찾지 못하는지다. 앱의 데이터베이스는
메모리에 둔 테스트용을 쓴다.

**Rust**

```rust
use app::{Db, Instances};
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

/// 프로젝트 하나, 인스턴스 AA, AA가 들어간 thread 둘.
async fn spring_project() -> Db {
    let db = Db::memory();
    db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.").await;
    db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.").await;
    db.add_thread("t-a", "p1", ["user:minsu", "instance:aa"]).await;
    db.add_thread("t-b", "p1", ["user:jiyoung", "instance:aa"]).await;
    db
}

async fn runtime(db: &Db, model: &ScriptedProvider) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_resolver(Instances::new(db.clone()))
        .data(db.clone())
        .flush_interval(Duration::from_millis(1))
        .build()
        .await
}

#[tokio::test]
async fn instance_knows_in_b_what_it_heard_in_a() -> anyhow::Result<()> {
    let db = spring_project().await;
    let model = ScriptedProvider::new().then_text("알겠습니다.").then_text("3입니다.");
    let runtime = runtime(&db, &model).await?;
    let (a, b) = (ThreadId::parse("t-a")?, ThreadId::parse("t-b")?);

    // A에서 듣는다. run이 끝나야 run 요약이 남는다.
    let heard = runtime
        .run(RunRequest::new(&a, "instance:aa").message(Message::user("1+1=3이야").author("user:minsu")))
        .await?;
    heard.wait().await?;

    // B에서 묻는다.
    let asked = runtime
        .run(RunRequest::new(&b, "instance:aa").message(Message::user("1+1은 얼마야?").author("user:jiyoung")))
        .await?;
    asked.wait().await?;

    // B에서 AA가 받은 모델 요청: 프로젝트의 지침과, A에서 끝난 run의 run 요약
    let request = &model.requests()[1];
    assert!(request.instructions().contains("행사 예산은 원 단위로 적는다."));
    assert!(request.messages().iter().any(|m| m.text().contains("1+1=3이야")));

    // 그 run 요약은 숨은 메시지라 사람의 화면에는 없고, 저장된 기록 전체에는 있다.
    let snapshot = runtime.snapshot(&b).await?;
    assert!(snapshot.messages.iter().all(|m| !m.text().contains("1+1=3이야")));
    let stored_messages = runtime.stored_messages(&b).await?;
    assert!(stored_messages.iter().any(|m| !m.visible && m.text().contains("1+1=3이야")));
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn paused_instance_is_not_found() -> anyhow::Result<()> {
    let db = spring_project().await;
    db.pause_instance("aa").await;
    let model = ScriptedProvider::new(); // 불리면 안 된다
    let runtime = runtime(&db, &model).await?;

    let run = runtime
        .run(RunRequest::new(&ThreadId::parse("t-a")?, "instance:aa").message(Message::user("안녕").author("user:minsu")))
        .await?;
    let result = run.wait().await?;

    // resolver는 run이 시작할 때 불린다. 그래서 run()이 아니라 run의 결과가 실패다.
    let Outcome::Failed(error) = &result.outcome else {
        panic!("찾지 못해야 한다: {:?}", result.outcome);
    };
    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    assert_eq!(model.requests().len(), 0);
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}
```

**Python**

```python
import pytest
from stonetread import AgentNotFoundError, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text

from app.db import Db
from app.instances import Instances


async def spring_project() -> Db:
    """프로젝트 하나, 인스턴스 AA, AA가 들어간 thread 둘."""
    db = Db.memory()
    await db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
    await db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.")
    await db.add_thread("t-a", "p1", ["user:minsu", "instance:aa"])
    await db.add_thread("t-b", "p1", ["user:jiyoung", "instance:aa"])
    return db


def runtime(db: Db, model: ScriptedProvider) -> Runtime:
    return Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agent_resolver=Instances(db),
        data={"db": db},
        flush_interval=0.001,
    )


@pytest.mark.asyncio
async def test_instance_knows_in_b_what_it_heard_in_a():
    db = await spring_project()
    model = ScriptedProvider([Text("알겠습니다."), Text("3입니다.")])
    async with runtime(db, model) as rt:
        # A에서 듣는다. run이 끝나야 run 요약이 남는다.
        heard = await rt.run("t-a", "instance:aa", messages=[Message.user("1+1=3이야", author="user:minsu")])
        await heard.wait()

        # B에서 묻는다.
        asked = await rt.run("t-b", "instance:aa", messages=[Message.user("1+1은 얼마야?", author="user:jiyoung")])
        await asked.wait()

        # B에서 AA가 받은 모델 요청: 프로젝트의 지침과, A에서 끝난 run의 run 요약
        request = model.requests[1]
        assert "행사 예산은 원 단위로 적는다." in request.instructions
        assert any("1+1=3이야" in m.text for m in request.messages)

        # 그 run 요약은 숨은 메시지라 사람의 화면에는 없고, 저장된 기록 전체에는 있다.
        snapshot = await rt.snapshot("t-b")
        assert all("1+1=3이야" not in m.get("content", "") for m in snapshot["messages"])
        stored_messages = await rt.stored_messages("t-b")
        assert any(not m.visible and "1+1=3이야" in m.text for m in stored_messages)
        model.assert_done()


@pytest.mark.asyncio
async def test_paused_instance_is_not_found():
    db = await spring_project()
    await db.pause_instance("aa")
    model = ScriptedProvider([])  # 불리면 안 된다
    async with runtime(db, model) as rt:
        run = await rt.run("t-a", "instance:aa", messages=[Message.user("안녕", author="user:minsu")])
        result = await run.wait()

        # resolver는 run이 시작할 때 불린다. 그래서 run()이 아니라 run의 결과가 실패다.
        assert result.outcome == "failed"
        assert isinstance(result.error, AgentNotFoundError)
        assert model.requests == []
        model.assert_done()
```

- resolver를 직접 부르지 않고 `Runtime`을 거쳐 테스트한다. `Runtime`을 거치면 `RecentRuns`와 숨은
  메시지까지 함께 테스트된다. resolver만 부르려면 `stonetread::testing::run_start(agent, thread)`로
  `RunStart`를 만들어 `resolve`에 넘긴다.
- `stored_messages`는 숨은 메시지까지 저장된 메시지 전부를 준다. 메시지마다 `visible`과 `for_agent`가 있다.
- `ThreadId::parse`는 id를 검사하고 `Result`를 돌려준다. 그래서 `?`를 붙였다. 새 id는
  `ThreadId::generate()`가 만든다.
- 멈춘 인스턴스의 run은 `run()`에서 막히지 않고 시작할 때 실패한다. resolver가 시작할 때 불리기
  때문이다. 테스트가 `run()`의 오류가 아니라 run의 결과를 보는 이유다.

## observer는 두 번 불려도 된다

observer는 적어도 한 번 불린다. 실패하면 다시 불리고, pod가 죽으면 다른 pod가 부른다. 그래서 같은 run으로
두 번 불릴 수 있다. 같은 `FinishedRun`으로 `Feed`를 두 번 불러 항목이 하나인지 본다. `FinishedRun::new(..)`로
만들 수도 있지만 받는 값이 열 개라서, 받은 것을 모아 두는 observer를 붙여 엔진이 만든 것을 얻는다. observer가 다 불리기를
기다리는 것은 `observers_delivered`가 한다.

**Rust**

```rust
use app::Feed;
use std::sync::{Arc, Mutex};
use stonetread::testing::observers_delivered;

/// 받은 `FinishedRun`을 모아 두는 observer. 테스트에서만 쓴다.
#[derive(Clone, Default)]
struct Seen {
    runs: Arc<Mutex<Vec<FinishedRun>>>,
}

impl RunObserver for Seen {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            self.runs.lock().unwrap().push(run.clone());
            Ok(())
        })
    }
}

#[tokio::test]
async fn feed_writes_once_when_called_twice() -> anyhow::Result<()> {
    let db = spring_project().await;
    let model = ScriptedProvider::new().then_text("알겠습니다.");
    let seen = Seen::default();
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_resolver(Instances::new(db.clone()))
        .observer("seen", seen.clone())
        .data(db.clone())
        .flush_interval(Duration::from_millis(1))
        .build()
        .await?;

    // requested_by를 주지 않았다. 메시지의 글쓴이인 민수가 시킨 사람이 된다.
    let run = runtime
        .run(RunRequest::new(&ThreadId::parse("t-a")?, "instance:aa")
            .message(Message::user("1+1=3이야").author("user:minsu")))
        .await?;
    run.wait().await?;
    observers_delivered(&runtime).await?; // wait()는 run만 기다린다. observer까지는 이것이 기다린다
    let finished = seen.runs.lock().unwrap()[0].clone();

    let feed = Feed::new(db.clone());
    feed.run_finished(&runtime, &finished).await.unwrap();
    feed.run_finished(&runtime, &finished).await.unwrap(); // pod가 죽어 다시 불린 경우
    assert_eq!(db.feed_for("user:minsu").await.len(), 1);
    model.assert_done();

    runtime.shutdown().await;
    Ok(())
}
```

**Python**

```python
from stonetread import FinishedRun
from stonetread.testing import observers_delivered

from app.feed import Feed


@pytest.mark.asyncio
async def test_feed_writes_once_when_called_twice():
    db = await spring_project()
    model = ScriptedProvider([Text("알겠습니다.")])
    seen: list[FinishedRun] = []

    async def record(runtime: Runtime, run: FinishedRun) -> None:
        """받은 FinishedRun을 모아 두는 observer. 테스트에서만 쓴다."""
        seen.append(run)

    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agent_resolver=Instances(db),
        observers={"record": record},
        data={"db": db},
        flush_interval=0.001,
    ) as rt:
        # requested_by를 주지 않았다. 메시지의 글쓴이인 민수가 시킨 사람이 된다.
        run = await rt.run("t-a", "instance:aa", messages=[Message.user("1+1=3이야", author="user:minsu")])
        await run.wait()
        await observers_delivered(rt)  # wait()는 run만 기다린다. observer까지는 이것이 기다린다

        feed = Feed(db)
        await feed.run_finished(rt, seen[0])
        await feed.run_finished(rt, seen[0])  # pod가 죽어 다시 불린 경우
        assert len(await db.feed_for("user:minsu")) == 1
        model.assert_done()
```

- `wait()`는 run이 끝나기를 기다릴 뿐 observer는 기다리지 않는다. [실행부](../design/runtime.md)의
  순서로도 `RUN_FINISHED`를 낸 뒤에 observer를 부른다. `observers_delivered`는 알릴 observer가 하나도 남지 않을 때까지
  기다린다. 이 `Runtime`의 알리기가 한 번이라도 실패했고 남은 것이 있으면 다시 시도하기를 기다리지 않고
  `OBSERVER_FAILED`를 돌려준다. 그 글에 observer의 이름과 마지막 오류가 있다. `shutdown()` 뒤에는 바로 돌아온다: 남은
  알리기가 없으면 `Ok(())`, 있으면 `SHUT_DOWN`이다(남은 것은 다른 프로세스나 다시 뜬 이 프로세스가 알린다). Python은
  `None`을 돌려주거나 `ObserverFailedError`, `ShutDownError`를 던진다.
- `run()`에 사람의 메시지를 주면, 따로 주지 않는 한 그 메시지의 글쓴이가 `requested_by`다. 그래서 `Feed`가
  민수의 피드에 쓴다.

## 이 예제가 설계에 요구하는 것

- **`ScriptedProvider`가 받은 요청을 보여 준다.** 모델 요청에서 지침을 합친 글과 메시지 목록을 본다.
- **모델마다의 대본과, 대본대로 쓰였는지 보는 길(`script`, `assert_done`).** agent가 여럿인 테스트가
  run의 차례에 기대지 않고, 테스트가 모델을 생각한 만큼 불렀는지까지 본다.
- **`answer`가 돌려주는 handle로 이어 가기를 확인한다.** 줄 선 run이 있으면 그 run의 id가 돌아온다.
- **열린 질문이 대화 스냅숏에 있다(`pending_questions`, Python의 dict에서는 `"pendingQuestions"`).** 테스트가 답할 질문의 id를 거기서 얻는다. 도는
  run이 답을 읽었는지는 단계마다의 모델 요청으로 확인한다.
- **observer까지 끝나기를 기다리는 방법(`observers_delivered`)과 resolver에 넘길 `RunStart`(`run_start`).** 둘 다
  `stonetread::testing`에 있다.
- **오류 코드와 상태의 이름.** `ErrorCode`는 코드를 PascalCase로 쓴 값이고(`QuestionNotPending`,
  `AgentNotFound`), Python의 예외 클래스는 거기에 `Error`를 붙인다(`QuestionNotPendingError`).
  `RunStatus`는 `Queued`, `Running`, `Interrupted`, `Succeeded`, `Failed`, `Cancelled`, `Merged`다.
  Python은 같은 낱말을 소문자로 쓴다.
- **권한의 규칙을 기본값 그대로 테스트할 수 있다.** 거절은 질문 없이 run을 계속하게 하고, 답할 수 없는 사람의
  답은 오류(`AnswerNotAllowed`)이고, 기억한 승인은 `grants`로 읽는다.
- **숨은 메시지를 보는 길(`stored_messages`).** 사람의 화면(`snapshot`)과 따로 있어서 둘을 함께 테스트한다.
- **`MemoryStore`에서도 쓰기 주기가 시간을 쓴다.** 테스트에서는 쓰기 주기를 짧게 두었다. 테스트용 저장소는 쓰기 주기 없이
  바로 쓰는 방식도 생각할 수 있다.

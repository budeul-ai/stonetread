# 도구와 승인

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

도구를 정의하고, 사람의 승인이 필요한 도구에서 run을 멈췄다가 이어 간다.

도구는 모델이 부르는 함수다. 세 가지가 있다.

| 종류 | 어디서 도는가 | 예 |
| --- | --- | --- |
| 서버 도구 | StoneTread를 돌리는 서버 | 검색, 문서 읽기 |
| 승인이 필요한 도구 | 서버. 사람이 승인한 뒤에 | 메일 보내기, 결제 |
| 클라이언트 도구 | 사용자의 화면 | 페이지 열기. [클라이언트 도구](client-tools.md)에서 다룬다 |

밖의 MCP 서버에 붙는 toolset 도구와, 스킬을 읽는 들어 있는 도구 `read_skill`은 [스킬과 toolset](skills-and-toolsets.md)에서 다룬다.

## 도구 정의

**Rust**

```rust
use std::time::Duration;
use stonetread::prelude::*;

/// 프로젝트 문서에서 찾는다.
#[tool(idempotent)]
pub async fn search(cx: &ToolContext, query: String, limit: Option<u32>) -> ToolResult<String> {
    let docs = cx.data::<Docs>();                // Runtime에 넣어 둔 앱의 상태
    let hits = docs.search(cx.thread_id(), &query, limit.unwrap_or(5)).await?;
    Ok(hits.join("\n"))
}

/// 메일을 보낸다.
#[tool(approval)]
pub async fn send_mail(cx: &ToolContext, to: String, subject: String, body: String) -> ToolResult<String> {
    cx.data::<Mailer>().send(cx.requested_by(), &to, &subject, &body).await?;
    Ok(format!("{to}에게 보냈다"))
}

/// 돈을 보낸다. 10만 원이 넘으면 승인을 받고, 1,000만 원이 넘으면 보내지 않는다.
#[tool(gate = transfer_gate)]
pub async fn transfer(cx: &ToolContext, to: String, amount: u64) -> ToolResult<String> {
    // 승인을 거쳐 실행되면 승인한 사람이 있다. gate가 열었으면 None이다.
    let approver = cx.approved_by();
    cx.data::<Bank>().transfer(&to, amount, approver).await?;
    Ok(format!("{amount}원을 보냈다"))
}

fn transfer_gate(args: &TransferArgs, _cx: &ToolContext) -> Gate {
    if args.amount > 10_000_000 {
        Gate::deny("한 번에 1,000만 원을 넘게 보낼 수 없다") // 묻지 않고 거절한다
    } else if args.amount > 100_000 {
        Gate::approval(format!("{}에게 {}원을 보낼까요?", args.to, args.amount))
            .expires_in(Duration::from_hours(1)) // 한 시간 안에 답이 없으면 보내지 않는다
    } else {
        Gate::Open
    }
}

/// 저장소에 push한다.
#[tool(gate = push_gate)]
pub async fn push(cx: &ToolContext, repo: String, branch: String) -> ToolResult<String> {
    cx.data::<Git>().push(&repo, &branch).await?;
    Ok(format!("{repo}에 {branch}를 push했다"))
}

fn push_gate(args: &PushArgs, _cx: &ToolContext) -> Gate {
    if args.branch == "main" {
        return Gate::deny("main에는 직접 push하지 않는다");
    }
    // 기억을 내놓는다. 저장소를 키에 넣어서, "계속"이라고 하면 같은 저장소의 push만 다시 묻지 않는다.
    Gate::approval(format!("{}에 push할까요?", args.repo)).remember(format!("github.push:{}", args.repo))
}
```

**Python**

```python
from datetime import timedelta
from typing import Any

from stonetread import Gate, ToolContext, tool


@tool(idempotent=True)
async def search(ctx: ToolContext, query: str, limit: int = 5) -> str:
    """프로젝트 문서에서 찾는다."""
    hits = await ctx.data["docs"].search(ctx.thread_id, query, limit)
    return "\n".join(hits)


@tool(approval=True)
async def send_mail(ctx: ToolContext, to: str, subject: str, body: str) -> str:
    """메일을 보낸다."""
    await ctx.data["mailer"].send(ctx.requested_by, to, subject, body)
    return f"{to}에게 보냈다"


def transfer_gate(args: dict[str, Any], ctx: ToolContext) -> Gate:
    if args["amount"] > 10_000_000:
        return Gate.deny("한 번에 1,000만 원을 넘게 보낼 수 없다")   # 묻지 않고 거절한다
    if args["amount"] > 100_000:
        return Gate.approval(f"{args['to']}에게 {args['amount']}원을 보낼까요?", expires_in=timedelta(hours=1))
    return Gate.open()


@tool(gate=transfer_gate)
async def transfer(ctx: ToolContext, to: str, amount: int) -> str:
    """돈을 보낸다. 10만 원이 넘으면 승인을 받고, 1,000만 원이 넘으면 보내지 않는다."""
    # 승인을 거쳐 실행되면 승인한 사람이 있다. gate가 열었으면 None이다.
    await ctx.data["bank"].transfer(to, amount, ctx.approved_by)
    return f"{amount}원을 보냈다"


def push_gate(args: dict[str, Any], ctx: ToolContext) -> Gate:
    if args["branch"] == "main":
        return Gate.deny("main에는 직접 push하지 않는다")
    # 기억을 내놓는다. 저장소를 키에 넣어서, "계속"이라고 하면 같은 저장소의 push만 다시 묻지 않는다.
    return Gate.approval(f"{args['repo']}에 push할까요?", remember=f"github.push:{args['repo']}")


@tool(gate=push_gate)
async def push(ctx: ToolContext, repo: str, branch: str) -> str:
    """저장소에 push한다."""
    await ctx.data["git"].push(repo, branch)
    return f"{repo}에 {branch}를 push했다"
```

- **승인이 필요한지는 코드가 정한다.** 지침이나 대화로는 끌 수 없다. Agent Navigator의 규칙 7이다.
- **gate는 열고, 묻고, 거절한다.** `Gate::deny(reason)`이면 호출은 실행되지 않고 사람에게 묻지도 않는다. 이유가
  그 호출의 결과로 모델에게 가고 run은 계속된다. 모델은 규칙에 따른 거절이니 같은 일을 다른 방법으로 하지
  말라는 말을 함께 듣는다. tool call의 상태는 `denied`다. 사람이 거절한 것은 `rejected`다.
- **기억을 내놓는 gate.** `push_gate`는 `.remember(key)`(Python `remember=`)로 묻는다. 그러면 답하는 사람이 한 번,
  이 thread에서 계속, 항상 가운데 고를 수 있다. 저장소 이름을 키에 넣어 범위를 좁혔다. 기억한 승인은 agent, 키,
  계정, 시킨 사람, thread로 맞추고, gate의 거절을 넘지 못한다. `main`으로의 push는 "항상"으로 승인한 뒤에도
  거절된다. `#[tool(approval)]`은 기억을 내놓지 않는다.
- **앱의 gate.** 도구의 gate 다음에 앱이 `Runtime`에 준 gate가 불리고, 더 엄한 쪽이 이긴다. 앱의 gate는 묻게
  하거나 거절할 수만 있다([HTTP 서버에 붙이기](server.md)).
- **`cx.approved_by()`**(Python `ctx.approved_by`)는 실행되는 호출을 승인한 사람이다. 승인으로 왔으면 답한 사람,
  기억한 승인으로 왔으면 그 승인을 준 사람이고, gate가 열었으면 없다. 시킨 사람은 `cx.requested_by()`다.
- **도구의 이름은 모델이 받을 수 있어야 한다.** `#[tool]`의 이름은 함수의 이름이다(Python은 함수의 `__name__`).
  모델이 보는 이름은 1~64자의 영문자, 숫자, `_`, `-`이고 첫 글자는 영문자나 `_`다. 모델 제공자가 받는 이름이 그렇다. 맞지 않는 이름의 도구는 agent를
  만들 때 받지 않는다(`INVALID_ARGUMENT`). toolset의 도구는 `toolset이름__도구이름` 전체가 이 규칙을 따른다.
- **기본값이 있는 인자.** Python의 `search(.., limit: int = 5)`처럼 기본값이 있는 인자는 모델이 빼도, `null`로
  보내도 그 기본값을 받는다. Rust는 `limit: Option<u32>`로 받고 본문에서 `limit.unwrap_or(5)`로 정한다.
- **`#[tool]`은 함수의 공개 범위를 그대로 둔다.** 다른 모듈이나 테스트에서 도구를 쓰려면 `pub`으로 쓴다.
  [앱 테스트하기](testing.md)가 이 넷을 앱에서 가져다 쓴다(`use app::{push, send_mail, transfer, ..}`).
- **`idempotent`** 는 "다시 실행해도 된다"는 선언이다. 아래 [결과를 모를 때](#결과를-모를-때)에 규칙이 있다.
- **만료는 묻는 코드가 정한다.** `transfer_gate`는 승인에 한 시간을 준다(`.expires_in(d)`, Python `expires_in=`에 초나 `timedelta`).
  그 안에 답이 없으면 질문과 호출이 `expired`가 되고, 모델은 승인이 만료되어 보내지 않았다는 결과를 받으며, 거절
  뒤와 같이 그 agent의 run이 이어 간다. 주지 않으면 `Runtime`의 `question_timeout`이고, 그것도 기본은 없다.
- **`ToolContext`** 에서 도구는 thread, run, agent, 시킨 사람(`requested_by`), 승인한 사람(`approved_by`), 이
  호출의 id(`tool_call_id`), 앱의 상태를 읽는다. 첫 인자로 받아도 되고 빼도 된다.
- 도구가 실패하면 그 오류가 도구의 결과로 모델에게 간다. run은 계속된다.
- **일이 일어났는지 모르는 실패는 `ToolError::unknown(..)`이다.** 요청을 보낸 뒤에 시간 한도가 지난 것처럼 도구 스스로
  결과를 모르면 그냥 오류가 아니라 이것을 돌려준다. 그 호출은 [결과를 모를 때](#결과를-모를-때)의 규칙을 따른다:
  `idempotent`면 다시 실행하고, 승인된 것이면 다시 실행할지 묻고, 그 밖에는 모델이 "결과를 모른다"를 읽는다. 준
  까닭은 모델이 읽는 글과 다시 실행할지 묻는 질문의 글 끝에 " The tool said: {reason}"으로 붙고, 호출의 `error`에 저장된다.
- **Rust의 도구가 패닉하면** 그 호출이 실패하고, 모델은 "Error: the tool failed unexpectedly, and it is not known
  whether it had any effect."를 읽는다. 무엇이 일어났는지 모르기 때문이다. run은 계속된다.
- **Python 도구가 던진 것은 모델이 읽고 저장된다.** `TypeName: message`가 그 호출의 결과가 된다. 모델이 그것을 보고
  고치기 때문이다. 그래서 비밀이나 개인 정보를 예외의 글에 넣지 않는다.
- **멈출 때(Python).** run이 멈추면 `async def` 도구에 곧바로 `CancelledError`를 넣지 않는다. `ctx.cancelled()`를 보는
  도구는 자기 결과로 깔끔하게 끝난다. 보지 않는 도구는 유예 시간 뒤에 취소되고 결과를 모르는 것(`unknown`)으로
  적힌다. 아무 `await`에서나 끊긴 코루틴은 일을 이미 했을 수 있기 때문이다. 그냥 `def` 도구는 끊을 수 없고, 멈춤은
  `ctx.is_cancelled`로만 본다.
- **도구가 도는 context(Python).** hook은 `start()`를 부른 곳의 context에서 돌고, 요청의 context에서는 돌지 않는다.
  요청마다 둔 context 변수(`contextvars`)는 도구에 닿지 않으므로, 도구가 필요한 것은 `ToolContext`(시킨 사람, thread)와
  `Runtime`의 `data`에서 얻는다. `start()`는 요청 안이 아니라 앱이 뜰 때 부른다.
- **막힐 수 있는 `def` 도구에는 시간 한도를 둔다(Python).** 그냥 `def` hook은 stonetread가 따로 두는 daemon thread
  32개의 묶음에서 돈다. event loop의 기본 executor가 아니므로, 막힌 도구가 앱의 `run_in_executor` 일을 굶기지도
  프로세스가 끝나는 것을 막지도 않는다. 32개가 모두 차면 hook이 기다리고 WARNING 하나가 남는다. 돌아오지 않는 도구는
  그 스레드를 돌아올 때까지 잡고 있다(run을 멈추면 호출은 `unknown`이 된다). 그래서 네트워크나 파일처럼 막힐 수 있는
  일에는 시간 한도를 준다(`requests.get(url, timeout=10)`).

## 결과를 모를 때

도구를 실행하던 pod가 죽으면 인계받은 pod는 그 호출이 일어났는지 모른다(`unknown`). 호출은 많아야 한 번 다시
실행되고, 그 한 번은 호출에 센다(`retries`).

| 호출 | 결과를 모를 때 |
| --- | --- |
| `search`(`idempotent`) | 누가 허용했든 스스로 한 번 다시 실행한다. 그것도 결과를 모르면 모델이 "결과를 알 수 없다"를 받는다 |
| 사람이 승인한 `transfer`, `send_mail`, 또는 기억한 승인으로 허용된 `push` | 한 번 묻는다: 결과를 알 수 없는데 다시 실행할까. 질문의 종류는 `retry`이고 기다리는 질문이다. 답할 수 있는 사람은 승인과 같다(기본은 시킨 사람, 계정의 주인이 있으면 그 주인) |
| gate가 연 `transfer`(10만 원 이하) | 모델이 "결과를 알 수 없다"를 받는다. 묻지 않는다 |

- **`retry` 질문에 답하기.** 승인과 같다. `Answer::approve(&ask.id)`(Python `Answer.approve(ask.id)`)면 저장된 인자로
  한 번 다시 실행하고, `Answer::reject(&ask.id)`면 다시 실행하지 않는다. 거절하면 호출은 `unknown`에 남고 모델은
  결과를 모르며 다시 실행하지 않았다는 것을 받는다.
질문의 종류는 `PendingQuestion.kind`로 가른다(Rust `QuestionKind::Retry`, Python `"retry"`).

**Rust**

```rust
let snapshot = runtime.snapshot(&thread).await?;
for q in snapshot.pending_questions.iter().filter(|q| q.kind == QuestionKind::Retry) {
    // 은행을 보고 이미 나갔으면 다시 보내지 않는다.
    runtime.answer(&thread, [Answer::reject(&q.id).reason("이미 보냈다")], &Author::user("1")).await?;
}
```

**Python**

```python
snapshot = await runtime.snapshot(thread)
for q in snapshot["pendingQuestions"]:  # Rust의 GET /threads/{id}와 같은 camelCase JSON의 dict
    if q["kind"] == "retry":
        # 은행을 보고 이미 나갔으면 다시 보내지 않는다.
        await runtime.answer(thread, [Answer.reject(q["id"], reason="이미 보냈다")], by="user:1")
```

- **거절의 까닭은 모델에게 간다.** 위의 거절이면 모델은 "The result of this call is unknown: it was started, but no
  result came back. A person chose not to run it again: 이미 보냈다."를 읽는다. 까닭이 없거나 빈칸뿐이면 끝이
  "… A person chose not to run it again, so it was not run again."이다. 도구가 `ToolError::unknown(..)`으로 까닭을
  주었으면 그 뒤에 " The tool said: …"가 붙는다.
- 이 질문은 기억을 내놓지 않고, 기억한 승인이 답하지 않는다. `push`를 "항상"으로 승인해 두었어도 묻는다.
- 제때 답이 없으면 승인이 만료됐을 때와 같다. 질문과 호출이 `expired`가 되고, 모델은 결과를 모르고 다시 실행할지
  아무도 답하지 않아 다시 실행하지 않았다는 것을 받으며, 그 agent의 run이 이어 간다. 다시 실행한 뒤에도 결과를
  모르면 그것이 마지막 `unknown`이고 두 번째 질문은 없다.
- 돈을 보내는 도구라면 사람은 은행을 보고 답하면 된다. 질문에는 처음 승인과 같이 도구와 저장된 인자가 실린다.

## 승인에서 멈추고 이어 가기

승인이 필요한 도구를 모델이 부르면 run은 거기서 **끝난다**. 기다리는 동안 서버에 붙잡혀 있는 것이
없다. 사람의 답은 승인에 적힌다. 그 agent의 다음 run은 답이 온 도구 호출부터 실행하고, 그다음 새
메시지를 읽는다. 이어 가기는 따로 된 run이 아니라 저장된 것의 성질이다.

**Rust**

```rust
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
```

**Python**

```python
run = await runtime.run(
    thread,
    "assistant",
    messages=[Message.user("내일 회의를 취소한다고 팀에 메일 보내 줘", author="user:1")],
)

# 1. run이 승인 질문을 남기고 끝난다.
result = await run.wait()
assert result.outcome == "interrupted"
ask = result.interrupts[0]
print(ask.message)                             # "메일을 보낸다: team@example.com ..."

# 2. 사람이 승인한다. 이어 갈 run의 handle이 돌아온다. 같은 사람이 시킨 그 agent의 줄 선 run이고,
#    없으면 승인을 물은 run의 요청을 물려받은 run이 새로 생긴다.
resumed = await runtime.answer(thread, [Answer.approve(ask.id)], by="user:1")

# 3. 그 run이 승인된 도구를 먼저 실행하고 답을 마저 쓴다.
result = await resumed.wait()
print(result.text)                             # "팀에 메일을 보냈습니다."
```

- 거절은 `Answer::reject(&ask.id).reason("오늘은 보내지 마")`이다. 도구는 실행되지 않고, 거절했다는
  사실과 이유가 도구의 결과로 모델에게 간다.
- **한 번만 답할 수 있다.** 화면 둘에서 동시에 눌러도 먼저 온 답만 받는다. 늦은 쪽은
  `QUESTION_NOT_PENDING` 오류를 받는다(Python은 `QuestionNotPendingError`).
- **누가 답할 수 있는가.** 기본 규칙으로는 승인을 물은 run을 시킨 사람(여기서는 `user:1`)이 답한다. toolset처럼
  계정의 주인이 적힌 호출이면 그 주인이다. 다른 사람이 답하면 `ANSWER_NOT_ALLOWED`(Python은
  `AnswerNotAllowedError`)이고 아무것도 저장되지 않는다. 앱은 `Runtime`의 `may_answer`로 규칙을 바꾼다.
  화면의 `resume`으로 온 답도 `receive`에서 같은 확인을 지난다.
- **기억하게 답하기.** 기억을 내놓은 질문(위의 `push`)에는 `Answer::approve(&ask.id).remember(Remember::Thread)`나
  `Remember::Always`(Python `Answer.approve(ask.id, remember="thread")`, `"always"`)로 답한다. 그러면 같은 것에
  맞는 다음 호출은 묻지 않고 실행된다. 기억을 내놓지 않은 질문(위의 `send_mail`)에 그렇게 답하면
  `REMEMBER_NOT_OFFERED`다.
- **실행 직전에 다시 본다.** 이어 가는 run은 승인된 호출을 실행하기 전에, 도구가 아직 그 agent에 붙어 있는지와
  gate 둘이 저장된 인자로 지금은 거절하지 않는지를 본다. 거절이면 실행하지 않는다. 다시 묻지는 않는다. 실행하는
  것은 모델이 다시 만든 호출이 아니고 저장된 인자 그대로다.
- 승인 질문이 열려 있는 동안 그 thread에 `run`을 불러도 오류가 아니다. 그 agent의 run은 줄에서
  기다린다. 답하면 `answer`가 승인을 물은 run과 시킨 사람이 같은 그 run의 handle을 돌려주고, 그 run이
  승인된 도구부터 실행한 뒤 그 사이에 쌓인 메시지를 읽는다. 시작할 수 있는 run 가운데 끊긴 단계를
  이어 가는 run이 먼저 돈다.
- **누구의 요청으로 이어 가는가.** 줄 선 run이 없어 새로 생기면, 그 run은 승인을 물은 run의
  요청(클라이언트 도구, 시킨 사람)을 물려받고, 자기가 이어 가는 run으로 그 run을 적는다. 이미 줄 서 있던
  run은 자기 요청을
  지키고, 클라이언트 도구가 없을 때만 승인을 물은 run의 것을 받는다. 어느 쪽이든 승인된 도구 호출은
  그 호출을 한 run을 시킨 사람(`requested_by`)의 권한으로 실행된다.
- 열린 승인은 그 agent의 run만 붙잡는다. 다른 agent의 run은 먼저 돈다. 순서가 필요하면 앱이
  `starts_after`로 "이 run은 저 run이 끝난 뒤에"를 말한다([결정 H](../design/decisions.md)).
- 화면에서는 이 과정이 AG-UI로 보인다. run이 `RUN_FINISHED`에 `outcome: interrupt`를 실어 끝나고,
  답은 다음 요청의 `resume`으로 온다. [HTTP 서버에 붙이기](server.md)의 `receive`가 그 답을
  받는다.

## 모델이 사람에게 묻기

모델이 스스로 판단할 수 없을 때 사람에게 묻는 도구 `ask_user`가 들어 있다. 모델이 부를 때 `wait`를
고른다. 답 없이는 한 걸음도 못 가면 기다리고, 가정을 두고 계속할 수 있으면 기다리지 않는다.

| `wait` | run | 답이 오는 길 | 답을 읽는 것 |
| --- | --- | --- | --- |
| `true` | 승인처럼 interrupt로 끝난다 | 다음 요청의 `resume` | 그 agent의 다음 run |
| `false` | 계속한다. 도구 호출은 "물었다"로 바로 성공하고, 화면에 질문 카드가 뜬다 | 사람의 메시지. `metadata.stonetread.questionId`에 질문의 id가 실린다 | 시킨 사람이 물은 run과 같은 그 agent의 run: 물은 run이 돌고 있으면 그 run의 다음 단계, 아니면 그 사람의 도는 run, 아니면 그 사람의 줄 선 run, 아니면 물은 run을 이어 가는 새 run |

**Rust**

```rust
let agent = Agent::builder("assistant")
    .model("qwen3.7-plus")
    .tool(stonetread::tools::ask_user())   // 모델이 wait를 고른다. .always_wait(), .never_wait()로 고정한다
    .build()?;

// 답할 때. 돌아오는 handle은 답을 읽을 run의 것이다.
runtime.answer(&thread, [Answer::reply(&ask.id, json!({"choice": "화요일"}))], &me).await?;
```

**Python**

```python
from stonetread.tools import ask_user

agent = Agent("assistant", model="qwen3.7-plus", tools=[ask_user()])   # ask_user(wait=True)로 고정한다

# 답할 때. 돌아오는 handle은 답을 읽을 run의 것이다.
await runtime.answer(thread, [Answer.reply(ask.id, {"choice": "화요일"})], by=me)
```

앱이 만든 도구도 기다리지 않고 물을 수 있다. 질문을 남기고 바로 돌아오고, run은 계속된다. 돌려받는
것은 질문의 id다.

**Rust**

```rust
/// 릴리스를 준비한다.
#[tool]
async fn plan_release(cx: &ToolContext, version: String) -> ToolResult<String> {
    let question = cx
        .post_question(Question::new("릴리스 노트를 고객에게도 보낼까요?").choices(["보낸다", "보내지 않는다"]))
        .await?;
    Ok(format!("{version} 준비를 시작했다. 질문 {}의 답은 나중에 메시지로 온다.", question.id))
}
```

**Python**

```python
@tool
async def plan_release(ctx: ToolContext, version: str) -> str:
    """릴리스를 준비한다."""
    question = await ctx.post_question("릴리스 노트를 고객에게도 보낼까요?", choices=["보낸다", "보내지 않는다"])
    return f"{version} 준비를 시작했다. 질문 {question.id}의 답은 나중에 메시지로 온다."
```

- **답하는 길은 둘이다.** 화면이 사람의 메시지에 질문의 id를 실어 보내면 `receive`가 그것을 답으로
  읽는다. 앱이 `runtime.answer`를 불러도 되고, 그러면 프레임워크가 답한 사람의 메시지를 만들어 넣는다.
  어느 쪽이든 먼저 온 답 하나만 받는다. 이미 닫힌 질문을 가리키는 메시지는 보통 메시지로 저장된다.
- **`answer`가 돌려주는 handle**은 답을 읽을 run의 것이다. 시킨 사람이 물은 run과 같은 run만 답을 읽는다: 물은
  run이 아직 돌고 있으면 그 run, 아니면 그 사람이 시킨 도는 run, 아니면 그 사람이 시킨 줄 선 run, 아니면 물은
  run을 이어 가는 새 run이다. 다른 사람이 시킨 run은 읽지 않는다([결정 I](../design/decisions.md)).
- **막는 것이 없다.** 기다리지 않는 질문은 그 agent의 다음 run을 붙잡지 않고, thread가 한가한지를 정하는
  데도 들지 않는다.
- **run이 끝난 뒤에도 열려 있다.** 답이 왔을 때 읽을 run이 없으면 그 agent의 새 run이 시작해 읽는다. 그 run은
  물은 run을 이어 가는 run이고, 그 요청(클라이언트 도구, 시킨 사람)을 물려받는다. 질문은 답이 왔을 때,
  만료됐을 때(`Question::new(..).expires_in(d)`, 주지 않으면 `question_timeout`), 그 run이나 thread를 중지했을 때
  닫힌다.
- **도구 안에서 묻는 질문의 키.** 도구가 n번째로 묻는 질문의 키는 `<tool call 키>:q<n>`이다. `plan_release`가
  다시 실행되어도 같은 순서로 물으므로 같은 질문을 두 번 만들지 않는다. 질문과 카드는 물을 때 한 트랜잭션에
  쓰고, 도구의 결과는 도구가 돌아올 때 쓴다.
- 승인은 기다리지 않는 쪽이 없다. 승인을 요청하면 run은 언제나 끝난다. 기다리지 않는 질문과 이 규칙은
  [결정 G](../design/decisions.md)에서 정했다. 자세한 것은
  [도는 run에 온 입력과 기다리지 않는 질문](../design/mid-run-input.md)에 있다.

## 이 예제가 설계에 요구하는 것

- 도구가 앱의 상태(DB 연결, 메일 발송기)에 닿을 길이 필요하다. `Runtime`에 넣어 두고
  `ToolContext`에서 꺼낸다.
- `Gate`는 도구를 실행하기 전에, 인자를 보고 판단한다. 그래서 `transfer_gate`는 인자 타입을 받는다. 판단은
  셋이다: 연다, 묻는다, 거절한다. 묻는 gate는 기억을 내놓을 수 있다.
- 승인한 사람은 도구가 읽을 수 있어야 한다(`cx.approved_by()`). 호출이 어떻게 허용됐는지는 tool call의
  `allowed_by`(`gate`, `approval`, `grant`)에, 누가 답했는지는 질문의 `answered_by`에 남는다. 화면에 나가는 결과에도
  둘이 실린다: `TOOL_CALL_RESULT`와 저장된 tool 메시지의 `metadata.stonetread.allowedBy`와 `approvedBy`(`approval`과
  `grant`일 때만. 저장소가 id만 두므로 지금은 `{"id"}`다)다. 실행하고 돌아온 호출의 결과에만 있고("Stopped: .."도),
  결과를 모른다는 문장, 거절, 만료, `ask_user`와 클라이언트 도구의 결과에는 없다. 결과의 내용은 언제나 도구가 낸
  그대로이고, 화면은 내용을 풀지 않고 이것을 읽는다. 둘은 엔진이 적는 것이라 앱이 메시지에 넣으면 `INVALID_ARGUMENT`다.
- 이어 가기는 따로 된 run이 아니다. 답은 승인에 적히고, 그 agent의 다음 run이 답이 온 도구 호출부터
  실행한다. 그 run은 같은 thread의 줄에 서고, 어느 pod에서든 시작할 수 있다. 승인된 호출은 언제나
  그 호출을 한 run을 시킨 사람의 권한으로 실행되므로, 이어 가는 run의 요청이 무엇이든 권한이 바뀌지 않는다.
- 묻는 방식이 둘이다. 기다리는 질문은 run을 끝내고, 기다리지 않는 질문은 run을 계속하게 하고 답을 다음
  단계에서 읽게 한다. 둘 다 같은 질문 테이블에 적히고 같은 `answer`로 답한다.

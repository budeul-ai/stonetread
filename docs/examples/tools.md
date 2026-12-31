# Tool & PermissionDecision

문서 검색, 메일 발송, 송금, 저장소 push를 Tool로 구현한다. 검색은 바로 실행하고, 송금 한도나 대상 브랜치에 따라 사용자에게 승인을 요청한다. 승인 대기로 끝난 run을 이어서 처리하는 코드까지 같은 예제에서 볼 수 있다.

## Tool 정의 {#도구-정의}

송금의 gate는 금액에 따라 즉시 실행, 승인, 거절을 결정한다. 전체 프로그램은 송금 한도, 메일 승인자의 신원, 저장소별 push 승인을 메모리에 기록한 호출 내역으로 검증한다.

**Rust**

```rust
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

```

[전체 코드](../../examples/handbook/src/bin/app-tool-policy.rs)

**Python**

```python
def transfer_gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
    if args["amount"] > 10_000_000:
        return PermissionDecision.deny("한 번에 1,000만 원을 넘게 보낼 수 없다")  # 묻지 않고 거절한다
    if args["amount"] > 100_000:
        return PermissionDecision.approval(
            f"{args['to']}에게 {args['amount']}원을 보낼까요?", expires_in=timedelta(hours=1)
        )
    return PermissionDecision.open()
```

[전체 코드](../../examples/handbook/python/app-tool-policy.py)

검색 도구는 이 대화에 속한 문서에서 일치하는 제목을 찾는다. 전체 코드에서 도구를 호출한 뒤 결과를 포함한 다음 모델 요청까지 확인할 수 있다.

**Rust**

```rust
/// 이 대화의 회의록 제목을 검색한다.
#[tool(name = "search", idempotent)]
async fn search_minutes(
    cx: &ToolContext,
    /// 제목에 포함할 검색어
    query: String,
    /// 최대 검색 개수
    #[arg(default = 5, min = 1, max = 100)]
    limit: usize,
) -> ToolResult<String> {
    let thread = cx
        .conversation_id()
        .ok_or_else(|| ToolError::new("대화가 필요합니다."))?;
    let titles = cx
        .data::<Documents>()
        .0
        .get(thread)
        .ok_or_else(|| ToolError::new("자료가 없습니다."))?;
    Ok(titles
        .iter()
        .filter(|title| title.contains(&query))
        .take(limit)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n"))
}
```

[전체 코드](../../examples/handbook/src/bin/app-request-queue.rs)

**Python**

```python
@tool(idempotent=True)
async def search(ctx: ToolContext, query: str, limit: int = 5) -> str:
    """이 대화의 회의록 제목을 검색한다."""
    titles = ctx.data["documents"][ctx.thread_id]
    return "\n".join([title for title in titles if query in title][:limit])
```

[전체 코드](../../examples/handbook/python/app-request-queue.py)

Rust는 `.tool(search_minutes)`로 등록하고, 모델은 두 언어 모두 `search`로 호출한다. Rust 예제는 `limit`에 1~100을 허용한다. 범위를 벗어나면 도구를 실행하기 전에 모델이 인자 오류를 받는다. [기본값과 권한 검사](../components/tools.mdx#tool-arguments)

| Tool | 실행 조건 | 모델 또는 승인 화면에 전달되는 값 |
| --- | --- | --- |
| `search` | 바로 실행. 다시 조회해도 안전하므로 멱등성을 선언했다. | 검색 결과. `limit`을 생략하면 5개까지 조회한다. |
| `send_mail` | 건별 승인 | 도구 설명과 수신자·제목·본문 |
| `transfer` | 10만 원 이하는 즉시 실행, 10만 원 초과는 1시간 안에 승인, 1,000만 원 초과는 거절 | 수취인과 금액을 넣은 질문 또는 거절 사유 |
| `push` | `main`은 거절. 다른 브랜치는 저장소별로 승인 기억을 제안한다. | `github.push:<저장소>` 키. 기억한 승인도 `main`에 대한 거절은 넘을 수 없다. |

요청자는 `requested_by`, 승인자는 `approved_by`에 있다. gate가 즉시 허용하면 승인자 값은 비어 있다. Runtime에 등록한 앱의 호출 정책은 요청자의 현재 권한을 확인해 추가로 묻거나 거절할 수 있다. [Permission 설계](../design/permissions.md)

## Skill이 활성화된 뒤에만 종료 도구 공개하기 {#local-toolset-skill}

[이슈 관리 예제](../components/tools.mdx#local-toolset)의 `Issue`를 사용한다. 상태 조회는 항상 허용하고 종료는 `triage` Skill을 읽은 뒤에만 모델에 제공해 보자. 멤버마다 공개 범위가 다르면 `into_tools()`로 꺼내 개별 등록한다. 이때 각 도구의 그룹 정보와 실행 대상은 유지된다.

```rust
use stonetread::prelude::*;

fn triage_agent(issue: Issue) -> stonetread::Result<Agent> {
    let triage = Skill::builder("triage")
        .description("이슈 처리 절차")
        .body("처리한 이슈를 닫을 때 종료 사유를 남긴다.")
        .tool_refs(["issues__close"])
        .build();

    let mut agent = Agent::builder("developer").model("scripted").skill(triage);
    for tool in issue.into_tools() {
        agent = match tool.name() {
            "issues__status" => agent.tool(tool),
            _ => agent.skill_only(tool.name()).tool(tool),
        };
    }
    agent.build()
}
```

1. 첫 요청에서는 `issues__status`와 `read_skill`을 사용할 수 있다. `issues__close`는 숨겨진다.
2. 모델이 `read_skill`을 `{"name":"triage"}`로 호출해 성공하면 다음 요청부터 `issues__close`가 보인다.
3. 모델이 `issues__close`를 호출하면 `#[tool(approval)]`에 따라 승인을 기다린다. Skill 활성화만으로 이슈를 닫을 수는 없다.

같은 멤버를 `.tool_group(...)`으로 또 등록하면 공개명이 충돌한다. 전체 그룹을 항상 공개할 때는 `.tool_group(issue.into_group())` 하나면 충분하다. [Skill의 도구 선택](../components/skills.mdx) · [공개 범위 검증 코드](../../crates/stonetread-engine/tests/loop_skills.rs)

## 기존 도구를 서비스로 옮기기 {#local-toolset-migration}

[Deskhand](../demos/deskhand.md)의 운영 Agent는 기존 지침에서 `refund_order`를 호출한다. 환불과 주문 메모 등 여섯 함수가 같은 상점에 접근하므로 `OpsTools`로 옮긴다. `flat_names = "preserve"`를 지정하면 전환 뒤에도 `refund_order`라는 이름으로 호출한다. 이 옵션을 생략하면 기본 이름은 `ops__refund_order`다.

운영 Agent는 주문 관련 메서드를 한 번에 등록한다. `run_diagnostics`는 독립 함수로 등록하고, 배송 서버를 설정한 경우에만 MCP 도구를 추가한다.

```rust
let ops = tools::OpsTools {
    shop: self.shop.clone(),
};
agent = agent
    .tool_group(ops.into_group())
    .tool(tools::run_diagnostics);
if let Some(url) = &self.config.carrier_url {
    agent = agent.toolset(self.carrier(url).await?);
}
```

1. 기존 함수가 받던 상점 데이터를 `OpsTools`의 필드로 옮기고 각 도구의 첫 인자를 `&self`로 바꾼다.
2. `impl OpsTools`에 `#[toolset(name = "ops", description = "Refunds, notes, stock reservations, reports and order exports.", flat_names = "preserve", target = shop_target)]`을 붙인다. `shop_target(&self)`는 상점의 `ToolTarget`을 반환한다.
3. `#[tool(gate = refund_gate)]`를 유지하고 `refund_gate`의 인자 타입을 `&RefundOrderArgs`에서 `&OpsToolsRefundOrderArgs`로 바꾼다.
4. 조회 함수 `lookup_order`와 `list_orders`는 `Data<ShopReader>`로 같은 상점을 읽는다. [Runtime 생성 코드](../../examples/deskhand/src/lib.rs)에서 `.data(tools::ShopReader(shop))`로 값을 등록하고 Agent에 `.tool(tools::lookup_order().with_target(self.shop.target().clone()))`처럼 같은 대상 키를 지정한다.

전환 전에 [기존 승인과 실행 대상](../components/permissions.mdx#tool-target)을 확인한다. 과거 승인에 대상 정보가 없으면 새 대상에 재사용할 수 없다.

[도구와 환불 승인 함수](../../examples/deskhand/src/tools.rs) · [역할별 Agent 구성](../../examples/deskhand/src/agents.rs) · [작은 그룹부터 시작하기](../components/tools.mdx#local-toolset)

## 결과를 모를 때

은행이 송금을 접수한 뒤 응답이 끊기거나 작업 중이던 워커가 종료되면, 서버는 외부 서비스에서 작업이 끝났는지 알 수 없다. 도구가 직접 이 상황을 감지하면 Rust는 `ToolError::unknown(..)`을 반환하고 Python은 `ToolOutcomeUnknown`을 던진다.

| 원래 호출 | 재실행 정책 |
| --- | --- |
| `search`처럼 멱등성을 선언함 | 도구와 현재 권한을 재확인하고 최대 한 번 자동 재실행한다. |
| 사용자가 승인한 `send_mail`·`transfer`, 기억한 승인으로 허용한 `push` | 재확인을 통과하면 `retry` 질문을 연다. 사용자가 승인한 경우에만 한 번 다시 실행한다. |
| gate가 즉시 허용했고 멱등성 선언이 없는 소액 `transfer` | 모델에 처리 여부를 알 수 없다는 결과를 전달한다. |

전체 코드는 승인받은 20만 원 송금의 영수증을 받지 못한 상황을 재현한다. 첫 질문에는 승인하고, 새로 열린 `retry` 질문에는 “이미 보냈다”는 사유로 거절한다. 모델의 마지막 응답은 “재송금하지 않았습니다.”다.

**Rust**

```rust
let retry = &questions[0];
assert_eq!(retry.kind, QuestionKind::Retry);
let continuation = runtime
    .answer(
        &thread,
        [Answer::reject(&retry.id).reason("이미 보냈다")],
        &me,
    )
    .await?;
println!("{}", continuation.wait().await?.text());
```

[전체 코드](../../examples/handbook/src/bin/app-retry-transfer.rs)

**Python**

```python
[retry] = (await approved.wait()).interrupts
assert retry.kind == "retry"
continuation = await runtime.answer(
    thread, [Answer.reject(retry.id, reason="이미 보냈다")], by=user
)
print((await continuation.wait()).text)
```

[전체 코드](../../examples/handbook/python/app-retry-transfer.py)

재실행 질문은 언제나 새 응답을 요구한다. 사용자가 거절하면 호출 상태는 `unknown`으로 남고 모델이 거절 사유를 읽는다. 다시 실행해도 결과를 모르면 그 호출에는 추가 기회가 없다. 질문이 만료되면 호출은 `expired`가 된다.

## 승인에서 멈추고 이어 가기

모델이 `send_mail`을 요청하면 첫 run이 질문을 남긴다. `user:1`이 답할 때 같은 사용자의 run이 줄에서 기다리고 있으면 그 핸들을 받는다. 전체 코드는 승인 전후에 기록된 메일 수와 최종 답변을 확인한다.

**Rust**

```rust
let resumed = runtime
    .answer(&thread, [Answer::approve(&asks[0].id)], &me)
    .await?;
assert_eq!(resumed.run_id, waiting.run_id);

// 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
let result = resumed.wait().await?;
assert!(matches!(result.outcome, Outcome::Succeeded));
assert_eq!(result.text(), "보냈습니다");
```

[전체 코드](../../examples/handbook/src/bin/app-approve-mail.rs)

**Python**

```python
resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
assert resumed.run_id == waiting.run_id

# 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
result = await resumed.wait()
assert result.outcome == "succeeded"
assert result.text == "보냈습니다"
assert len(mailer.sent) == 1
```

[전체 코드](../../examples/handbook/python/app-approve-mail.py)

- **이번 호출의 결정.** 거절은 `Answer::reject(&ask.id).reason(..)` 또는 `Answer.reject(ask.id, reason=...)`로 보낸다. 중복 응답은 `QUESTION_NOT_PENDING`, 권한 없는 사용자의 답은 `ANSWER_NOT_ALLOWED`다.
- **다음 호출의 승인.** `push`는 `approval(remember = "github.push:{repo}")`로 이 대화에서의 동의만 제안한다. `upto`가 `always`인 질문에만 `Remember::Always`나 `remember="always"`로 답할 수 있다. 응답 권한을 변경하려면 Runtime의 `may_answer`를 설정한다. [Permission](../components/permissions.mdx)
- **이어지는 run.** 원래 질문과 같은 Agent·요청자의 대기 run이 있으면 그 run이 처리할 수 있다. 없으면 원래 요청을 이어받는 run을 시작한다. 호출은 저장된 인자를 사용하며, 실행 직전에 Tool과 계정·호출 정책을 다시 확인한다. 대화 안의 다른 Agent는 열린 승인과 독립적으로 진행할 수 있다.
- **화면에서 답하기.** AG-UI `RUN_FINISHED`에 interrupt가 실리고 사용자의 답은 다음 요청의 `resume`으로 전달된다. [HTTP 서버에 붙이기](server.md)

## 모델이 사람에게 묻기

모델이 날짜나 선택지가 필요할 때 쓰는 내장 도구가 `ask_user`다. Agent에 도구를 등록하고, 질문 ID로 답을 보낸다. 전체 코드에서는 날짜 질문에 문자열 “화요일”로 답한다. 이어서 `plan_release`가 남긴 수신자 질문에 “보낸다”로 답하면 “고객에게도 릴리스 노트를 보냅니다.”가 출력된다.

| 모델이 선택한 `wait` | run과 응답 |
| --- | --- |
| `true` | run이 질문을 남기고 종료한다. 답이 들어오면 다음 run이 이어받는다. |
| `false` | 질문을 남긴 뒤 같은 run이 계속 실행된다. 나중에 `metadata.stonetread.questionId`가 있는 메시지 또는 `answer`로 답한다. |

**Rust**

```rust
let Outcome::Interrupted(asks) = first.outcome else {
    panic!("날짜 질문 필요")
};
let next = runtime
    .answer(&thread, [Answer::reply(&asks[0].id, json!("화요일"))], &me)
    .await?
    .wait()
    .await?;
assert_eq!(next.outcome, Outcome::Succeeded);
```

[전체 코드](../../examples/handbook/src/bin/app-release-question.rs)

**Python**

```python
[ask] = (await first.wait()).interrupts
next_run = await runtime.answer(thread, [Answer.reply(ask.id, "화요일")], by=user)
result = await next_run.wait()
assert result.outcome == "succeeded"
```

[전체 코드](../../examples/handbook/python/app-release-question.py)

앱 도구에서도 작업을 계속하면서 질문을 남길 수 있다. 아래 `plan_release`는 질문 ID를 받아 도구 결과에 넣는다. 이 단계의 run은 성공으로 끝나고, 수신자 질문은 열린 채로 남는다.

**Rust**

```rust
/// 릴리스 노트의 수신자를 묻고 준비를 계속한다.
#[tool]
async fn plan_release(cx: &ToolContext, version: String) -> ToolResult<String> {
    let question = cx
        .post_question(Question::new("고객에게도 보낼까요?").choices(["보낸다", "보내지 않는다"]))
        .await?;
    Ok(format!("{version} 준비 시작. 수신자 질문 {}", question.id))
}
```

[전체 코드](../../examples/handbook/src/bin/app-release-question.rs)

**Python**

```python
@tool
async def plan_release(ctx: ToolContext, version: str) -> str:
    """릴리스 노트의 수신자를 묻고 준비를 계속한다."""
    question = await ctx.post_question("고객에게도 보낼까요?", choices=["보낸다", "보내지 않는다"])
    return f"{version} 준비 시작. 수신자 질문 {question.id}"
```

[전체 코드](../../examples/handbook/python/app-release-question.py)

답할 때 같은 요청자의 해당 Agent run이 처리 중이면 다음 단계에서 답을 읽을 수 있다. 처리 중인 run이 없으면 대기 run 또는 새로 이어지는 run이 처리한다. 늦게 답할 수 있는 질문은 run이 성공한 뒤에도 열려 있고 응답·만료·명시적 취소로 닫힌다. [실행 중인 run에 입력하기](../design/scheduling.md)

## 실행 기록 확인 {#이-예제가-설계에-요구하는-것}

감사 화면은 도구 호출의 `allowed_by`에서 호출 정책의 즉시 허용, 사용자 승인, 저장된 Grant 중 어떤 경로로 실행됐는지 확인하고, 질문의 `answered_by`에서 응답자를 읽는다. 실행해 반환된 도구 결과에는 `metadata.stonetread.allowedBy`와 승인에 따른 `approvedBy`가 실린다. [Tool 호출과 Answer 저장 기록](../design/permissions.md#저장-기록)

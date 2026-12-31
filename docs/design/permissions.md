# Permission

Permission은 도구 실행과 질문 응답의 정책을 다룬다. 환불을 예로 들면 `gate` 콜백은 금액을 보고 바로 실행할지, 사람에게 승인·입력을 요청할지, 거절할지를 `PermissionDecision`으로 반환한다. `may_answer`는 답할 사람을 검사하고, `Answer`는 실제 응답을 담는다. 이후 호출에도 사용할 승인은 `Grant`로 기록한다. [Rust·Python 사용법](../components/permissions.mdx)

## 한눈에

| 판단 | 적용 시점 | 설정 |
| --- | --- | --- |
| 어떤 도구를 쓸 수 있는가 | Agent를 구성하고 모델 요청을 만들 때 | Agent에 등록한 도구와 Toolset, run에서 활성화한 Skill |
| 어떤 호출을 허용하는가 | 호출 인자를 받은 뒤, 실행하기 전 | Tool 또는 Toolset의 호출 정책과 Runtime의 호출 정책 |
| 위임받은 Agent가 질문할 수 있는가 | 도구에 사람의 결정이 필요할 때 | `delegated_approvals`와 `refuse_questions` |
| 누가 질문을 볼 수 있는가 | 목록 조회와 위임 카드 표시 | 기본 소유자 규칙 또는 앱의 `may_view_question` |
| 누가 어떤 질문에 답하는가 | 승인·입력·재실행 답변을 받을 때 | 기본 소유자 규칙 또는 앱의 `may_answer` |
| 이미 한 동의를 재사용하는가 | 현재 정책이 기억 가능한 승인을 요청할 때 | 정책 함수가 승인 요청에 포함한 키와 저장된 Grant |
| 누가 대화를 보고 실행을 시작·취소하는가 | HTTP 또는 앱 서비스 진입 시 | 앱의 인증과 접근 제어 |

## 설계

### Tool과 Runtime의 호출 정책 조합 {#gate는-셋이고-더-엄한-쪽이-이긴다-q1-q2}

Tool의 호출 정책은 검증한 인자와 `ToolContext`를 읽는다. Toolset의 호출 정책은 선택된 도구의 이름·힌트, 검증한 인자와 `ToolContext`를 읽는다. `ToolsetPolicy`의 이름 규칙과 사용자 gate를 동시에 지정할 수 없다. Runtime의 호출 정책은 호출 이름·인자·실행 위치·계정·요청자를 받아 앱의 역할이나 DB 상태를 확인할 수 있다. Tool의 기본값은 허용이고 Toolset 도구는 승인 요청이다.

| Tool 또는 Toolset의 결정 | 앱의 결정 | 결과 |
| --- | --- | --- |
| 허용 | 허용 | 실행 |
| 허용 | 승인 또는 입력 필요 | 앱이 만든 질문을 열고 대기 |
| 승인 또는 입력 필요 | 허용 | 도구가 요구한 질문으로 대기 |
| 승인 또는 입력 필요 | 승인 또는 입력 필요 | 두 정책의 문구를 함께 보여 주고 한 번 응답받는다. 입력이 있으면 그 값이 필요하며, 두 입력 스키마가 다르면 호출을 거절한다. 두 승인이 같은 기억 조건을 제시한 경우에만 Grant를 재사용한다. [자원 승인](#resource-grants)의 조건이 서로 다르면 실행을 거절한다. |
| 어느 한쪽에서 거절하거나 정책 확인 실패 | | 호출을 `denied`로 기록하고 모델에 사유 전달 |

Tool에 `approval`과 인자별 호출 정책을 함께 지정하면 거절, 입력, 승인, 허용 순서로 적용한다. `gate`가 Rust의 `PermissionDecision::input(..)` 또는 Python의 `PermissionDecision.input(...)`을 반환하면 사용자가 입력을 보낸다. 그 값은 Tool 본문에서 `cx.input()` 또는 `ctx.input`으로 읽는다. 클라이언트 도구, `ask_user`, `read_skill_file`에 앱의 호출 정책이 승인이나 입력을 요구하면 해당 호출은 거절된다. `read_skill`은 승인만 받는다.

Skill에 `approval`을 선언하면 처음 본문을 읽을 때 Runtime gate와 함께 확인한다. 해당 실행에서 활성화한 버전을 다시 읽을 때에도 Runtime gate는 적용된다. 승인 선언이나 Runtime gate가 있으면 그 버전이 활성화된 뒤에만 첨부를 읽을 수 있다. [활성화와 버전 확인](skills-and-toolsets.md#skill-approval)

### 선언 누락 확인

`Agent::permissions()`는 로컬 도구와 그룹, 원격 이름 규칙과 기본값, Skill 읽기 승인을 조회한다. `Custom`은 사용자 gate, `Undeclared`는 명시적인 판단이 없는 로컬 도구다. 엄격 모드는 고정 등록과 동적 구성 모두에서 누락을 검사한다. 인계받는 워커는 원래 스냅샷의 도구만 검사한다. [예제와 적용 범위](../components/agents.mdx#declared-permissions)

### 승인은 저장된 호출 하나에 붙고, 실행 직전에 다시 본다 (Q3)

승인 질문에는 도구 이름, 호출 ID, 모델이 보낸 인자 원문, 요청자가 들어간다. Rust의 `#[arg(default = …)]` 또는 Python의 `@tool(expose_defaults=True)`로 공개한 기본값을 적용하면 자동 승인 문구에 그 값도 표시한다. [기본값과 검증 순서](../components/tools.mdx#tool-arguments) `account`와 `account_owner`에는 검증된 연결 ID와 소유자, `target`에는 고정 실행 대상을 표시한다. 승인 대기가 시작되면 질문을 낸 run은 `Interrupted`로 끝난다. 답이 들어오면 이어지는 run이 저장한 인자로 호출을 실행한다. 모델이 인자를 다시 생성할 필요가 없다.

승인 후 실행하거나 결과가 불명확한 호출을 재시도할 때는 도구와 Skill 연결, 입력 스키마, 실행 대상, 현재 gate를 다시 확인한다. 외부 Toolset은 계정 이름표가 같아도 승인 질문에 저장된 소유자 ID가 바뀌거나 추가·삭제되면 호출을 차단한다. 소유자의 표시 이름만 바뀐 경우에는 이어서 실행할 수 있다. 로컬 도구는 호출 당시와 현재의 `ToolTarget`과 그룹 멤버 정보를 대조한다. 공개명이 같아도 그룹 이름·설명, 멤버명, 지연 로딩 후보 여부 중 하나가 달라지면 기존 호출을 실행하지 않는다. [실행 직전 재검사](runtime.md#실행-직전에-다시-본다)

Rust와 Python 모두 질문을 만들 때와 실행 직전에 승인 조건을 대조한다. 질문 종류, 문구, 응답 스키마, 정책이 지정한 만료 시간, 기억 키·대상·유효 기간이 달라지면 실행을 차단한다. 예를 들어 `gate`가 승인 대기 중에 즉시 허용으로 바뀌어도 기존 질문의 승인으로는 실행할 수 없다. Python의 `@tool`은 검증한 인자도 비교한다. 두 사람이 동시에 답하면 먼저 반영된 답만 유효하다.

이전 버전에서 승인 조건의 지문을 저장하지 않은 Rust 질문은 저장된 원래 질문과 현재 정책이 만들 질문의 내용 및 유효 기간이 일치해야 이어서 실행한다. 재실행 질문에 지문이 없으면 최초 승인·입력 질문을 대조한다. 기억한 승인으로 첫 실행을 허용해 원래 질문도 남지 않았으면 재시도하지 않는다. 이미 실행을 시작한 호출의 결과는 `unknown`으로 남는다.

업그레이드 중에는 워커 버전을 맞춘다. 구버전 워커는 새 Rust 질문의 지문을 검증할 수 없어 실행을 거절한다. 구버전 질문을 MySQL에서 복구할 때는 기억 기간의 밀리초 단위 저장이나 질문 유효 기간의 마이크로초 단위 저장으로 정밀도가 달라져도 보수적으로 거절할 수 있다.

기억한 승인으로 질문 없이 실행한 호출을 인계받으면 최초 문구와 검증된 인자의 지문, 질문 당시의 소유자 ID가 저장돼 있지 않다. 실행 범위와 승인 ID로 승인자를 복구한 뒤 현재 정책을 다시 검사한다. 이때 조회한 유효한 승인의 ID와 승인자가 재검사 대상과 모두 같아야 재시도한다. 정책이 즉시 허용으로 바뀌었거나 기존 승인과 연결할 수 없으면 실행하지 않는다.

### 서버가 지정한 단건 호출 {#host-invocation}

Rust의 `Runtime::invoke_tool`은 서버가 검증한 요청 한 건을 독립 실행으로 접수한다. 일반 Agent의 등록된 서버 도구와 Toolset 멤버를 사용할 수 있다. 도구만 쓰는 앱은 `Agent::builder(key).tool_only()`로 모델 공급자 없이 구성한다. 모델 호출, 대화 생성, 기억·요약 조회, 위임은 일어나지 않는다. [박물관 자료실 예제](https://github.com/budeul-ai/stonetread/tree/main/examples/museum)는 신청자와 계정 소유자가 다른 경우를 다룬다.

모델 공급자 없이 실행마다 정의를 조립할 때는 `Runtime::builder().tool_only_resolver(resolver)`를 사용한다. 이 resolver는 단건 요청에만 호출되고 `tool_only()`로 만든 Agent만 반환할 수 있다. 일반 `agent_resolver`와 모델을 쓰는 고정 Agent에는 모델 공급자가 필요하다.

```rust
use stonetread::{Answer, Author, Runtime, ToolInvocation};
use serde_json::json;

async fn submit(rt: &Runtime, applicant: Author, curator: Author) -> stonetread::Result<()> {
    let input = ToolInvocation::new(
        "request-42", "catalogue", applicant, "archive__copy",
        json!({"artifact":"folio-18", "edition":1}),
    )?.for_account("museum-1", curator.clone()).binding("policy-1");
    rt.invoke_tool(input.clone()).await?.wait().await?;
    let state = rt.tool_invocation(input.root_id(), &curator).await?;
    if let Some(question) = state.question {
        // 인증한 관리자가 이 판본을 확인하고 승인한 경우에만 실행한다.
        rt.run_handle(&state.run)
            .answer([Answer::approve(question.id)], &curator)
            .await?.wait().await?;
    }
    Ok(())
}
```

앱은 로그인한 요청자와 계정 소유자, 선택한 도구·대상·인자, 허용한 자료의 판본을 먼저 확인한다. 브라우저가 보낸 객체를 신뢰된 호출로 역직렬화하지 않는다. `for_account`의 이름표와 소유자는 등록한 Toolset과 일치해야 한다. 로컬 실행 대상은 `target(&target)`, 정책 판본은 Agent의 `definition_revision`에 대응하는 `binding`으로 고정한다. 동적 정의에서는 `RunStart::tool_invocation()`으로 원래 요청을 확인하고 현재 권한을 별도로 검사한다. 입력은 비공개 실행 기록에 보존하므로 자격과 비공개 원문 대신 불투명한 참조를 사용한다.

같은 요청자와 요청 키를 다시 제출하면 기존 루트에 연결된다. 대상·판본·인자·기한을 바꾸면 거절한다. 기존 `PermissionDecision`, `Grant`, 질문 열람·응답 검사와 실행 직전 재검사를 거친다. 소유자가 지정된 호출은 그 소유자만 결정하며, 요청자와 승인자가 정확히 일치하는 유효한 동의만 재사용한다. 자동 허용을 기억한 승인으로 바꾸지 않는다. `Remember::Thread`의 범위는 이번 독립 실행에 한정된다.

재시작 뒤에는 루트 ID와 인증된 소유자로 `tool_invocation`을 다시 읽는다. 계정이 없는 호출은 요청자만 읽는다. 단건 루트와 후속 실행은 일반 `RunHandle::messages`, `RunHandle::tool_call`, `RunHandle::tool_result`, `ToolResultRef::resolve`에서 제외한다. 서버 전용 Store, 실행 핸들, 이벤트 원문을 사용자의 조회 API로 노출하지 않는다.

단건을 접수하거나 실행 핸들을 다시 열어 `wait()`를 호출하면 실행 상태와 사용량만 확인할 수 있다. 공용 관찰자도 메시지·질문·결과 본문이나 오류 상세를 받지 않는다. `Outcome::Interrupted`의 목록은 비어 있으므로 승인 카드는 해당 사용자의 `tool_invocation`에서 읽는다. 일반 독립 실행과 하위 Agent의 메시지 조회는 그대로 사용할 수 있다.

`status`는 실행의 상태다. 실제 결과는 `call.status`, `allowed_by`, `approved_by`, `grant_id`로 구분한다. `result`에는 원래 호출과 결과 메시지를 대조한 성공 응답만 들어간다. 전송 후 도구가 panic하거나 결과가 불명확하면 `Unknown`으로 남기고 멱등 도구라도 자동 재시도하지 않는다. 취소는 `rt.run_handle(&RunRef::threadless(root)).cancel().await?`로 승인 이후 실행까지 중단한다. `expires_at`은 접수와 승인, 실행 시작의 절대 한도다. 두 저장소 모두 마이크로초 미만을 버려 기한이 늘어나지 않는다. 외부 전송과 결과 공개 시점의 권한 및 실제 반영 여부는 앱이 확인한다.

질문을 읽는 사이 다른 워커가 응답·취소를 반영하면 실행과 호출의 변경을 확인해 최대 세 번까지 다시 읽는다. 그동안 계속 바뀌면 `STORE_FAILED`를 반환한다. 이 경우 조회만 다시 시도한다. 앱에서 실행 완료를 확정하거나 외부 요청을 다시 보내지 않는다.

Memory와 MySQL은 기존 독립 실행과 응답 영수증을 원자적으로 저장한다. 사용자 정의 Store는 `request_tool_invocation`과 `tool_invocation`을 함께 구현한다. 지원하지 않으면 접수 전 거절한다. 일반 독립 실행에서는 `tool.v1.` 다음에 소문자 16진수 64개가 이어지는 루트 ID를 예약한다.

모든 워커를 새 버전으로 교체한 뒤 단건 접수를 활성화한다. 이전 버전으로 되돌리기 전에는 신규 접수를 막고, 승인 대기·실행 중·복구 대상인 단건을 모두 종료하거나 이전 워커가 접근할 수 없는 별도 저장소에 격리한다. 이전 워커는 단건의 의미를 모르므로 미결 요청을 이어받게 하면 안 된다.

### 전송 후 독립 조회로 확인하기

이미 전송한 도구 호출의 응답을 잃었다면 [원본 대조](delegated-approvals.md#retry-observation)를 사용할 수 있다. 최초 승인자의 열람권과 앱의 원본 접근 권한이 모두 필요하다. 재전송을 금지한 Toolset에서 `observe_only_on_unknown()`을 지정한 동작은 원본을 확인할 때까지 기다릴 수 있다. `is_observation_only()`인 질문에는 재실행 승인을 표시하지 않는다. 확인 결과를 남겨도 승인 답변, 기억한 동의, 재전송 권한이 생기지 않는다.

### 정책 변경으로 승인 질문 한 건 철회하기 {#withdraw-approval}

자료실에서 A와 B의 반출을 함께 요청한 뒤 A가 보존 처리 대상이 되면, 서버는 먼저 A를 허용 목록에서 제거한다. 그다음 원래 A의 승인 질문과 실행을 지정해 `RunHandle::withdraw_approval`을 호출한다. B의 질문은 그대로 남는다. [자료실 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/museum/examples/loans.rs)는 재시작 뒤 B만 반출하는 과정을 보여 준다.

~~~rust
use stonetread::{PendingQuestion, RunRef, Runtime};

async fn withdraw(
    runtime: &Runtime,
    asking: &RunRef,
    original: &PendingQuestion,
) -> stonetread::Result<bool> {
    runtime.run_handle(asking).withdraw_approval(original).await
}
~~~

앱이 정책을 변경할 권한과 해당 자원을 먼저 확인한다. 서버가 보관한 질문과 질문을 낸 실행의 `RunRef`를 사용한다. 클라이언트가 제출한 객체를 그대로 전달하거나 질문의 인자를 로그에 남기지 않는다. 위임된 Task라면 해당 Task의 `instance_id`와 질문의 `run_id`로 `RunRef::standalone_child`를 만든다. 같은 이름의 계정도 소유자가 다르면 다른 요청이다.

- `true`는 이 질문을 정책으로 닫았거나 같은 철회를 이미 처리했다는 뜻이다. 저장 직후 응답이 유실되면 같은 실행과 질문으로 다시 호출한다. 원래 도구 요청은 새로 제출하지 않는다.
- `false`는 다른 응답·중단·만료가 앞섰거나 원래 실행과 질문이 일치하지 않는 경우다. 입력·재시도 질문, 이미 시작된 도구 호출도 그대로 유지한다. 저장소 오류는 별도로 전달된다.
- 질문은 `Cancelled`, 호출은 `Denied`와 `PolicyDenied`로 기록한다. 응답자·사용자 답변·새 동의는 기록하지 않는다. 사용자가 직접 거절하면 `Rejected`와 `UserRejected`가 남는다. 이미 발급한 동의는 별도로 [철회](declarative-permissions.md#narrowing)한다.
- 다른 차단 질문이 남아 있으면 후속 실행은 계속 기다린다. 마지막 질문이 닫히면 같은 후속 실행이 재개된다. 이미 승인된 호출이 있는 경우 현재 gate와 전송 직전의 앱 권한 검사도 유지한다.

Task 워커가 질문 저장 직후 중단되면 다음 워커가 원래 미결 질문을 대조하고 허용된 범위의 승인 대기 시간을 실행 예산 계산에서 제외한다. 질문의 만료 시각과 Task 전체 기한은 그대로 유지한다. 이미 철회한 질문을 다시 제출해도 다음 업무의 시간을 조정하지 않는다.

사용자 정의 Store는 원자적으로 처리할 수 있을 때만 `withdraw_approval`을 구현한다. 기본 구현은 지원하지 않는다는 오류를 반환한다. 새 동작을 이해하지 못하는 워커는 질문 취소를 Task 중단으로 해석할 수 있다. 모든 워커를 교체한 뒤 기능을 활성화하고, 이전 버전으로 되돌리기 전에는 해당 Task의 처리를 마친다.

### 누가 답할 수 있는가 (Q4)

[위임 승인](delegated-approvals.md#security)을 켠 앱은 열람 정책과 답변 정책을 따로 검사한다. `may_view_question`으로 카드와 인자를 볼 수 있는 사람을 정한다. `may_answer`에서 추가한 응답자에게 자동으로 열람을 허용하지 않는다. 위임 카드에 답하려면 현재 열람 권한도 있어야 한다.

| 질문 | 기본 응답 권한 |
| --- | --- |
| 승인, 호출 정책이 요청한 입력, 재실행 질문(`gates_call = true`) | 계정 소유자가 있으면 그 소유자. 없으면 호출의 요청자. 둘 다 없으면 기본 규칙으로 답할 수 없다. |
| 일반 질문, 클라이언트에서 발생한 도구 결과(`gates_call = false`) | 앱이 해당 대화에 접근하도록 허용한 사용자 |

앱이 `may_answer(question, answer, by)`를 등록하면 그 함수가 응답 권한을 결정한다. 일회성 승인과 여러 대화에 적용되는 승인을 구분하려면 `answer.remember`를 확인한다. Rust는 비동기 함수를, Python은 `def` 또는 `async def` 함수를 등록할 수 있다.

`limits.hook_timeout`을 설정하면 질문에 대한 답과 클라이언트 도구 결과를 검사하는 `may_answer` 호출마다 시간 제한을 적용한다. 정책이 답을 거절하거나 검사 중 오류가 나거나 제한 시간을 넘기면 `ANSWER_NOT_ALLOWED`를 반환한다. 이때 요청에 함께 들어온 답과 메시지, 도구 결과는 모두 기록되지 않는다.

화면의 AG-UI `resume`을 처리하는 `receive`와 직접 호출하는 `answer`가 같은 확인을 거친다. 인증된 사용자가 `receive`로 보내는 클라이언트 도구 결과도 이 정책을 적용한다. 앱이 자체적으로 결과를 제출하는 `submit_tool_results`에는 사용자 인자가 없다.

질문의 만료 시간은 호출 정책의 반환값 또는 질문에 지정하는 `expires_in`으로, 공통 기본값은 Runtime의 `limits.question_timeout`으로 지정한다. 둘 다 생략하면 일반 대화의 질문에는 자동 만료 시한이 없다. 위임 질문에는 [승인 기한](delegated-approvals.md#clock)을 적용한다. 저장소는 응답을 기록하는 트랜잭션의 시각을 기준으로 승인·재실행·차단 입력 질문의 기한을 확인하므로, 만료 처리 전이라도 기한에 도달한 질문에는 답할 수 없다. 응답 기한이 지난 승인·실행 전 입력·재실행 질문과 대기 호출은 `expired`가 되고 Agent는 만료 사실을 도구 결과로 전달받는다.

### 승인을 기억한다 (Q5)

도구의 [승인 선언](declarative-permissions.md#approval)과 `gate` 콜백은 같은 `PermissionDecision`으로 평가한다. 화면에 기억 선택지를 제공하면 이번만 허용하거나 해당 범위에서 동의를 기억할 수 있다. `upto`의 기본값은 `thread`이며 `always`를 명시한 질문에만 모든 범위에서 기억하는 답을 허용한다. 범위를 넘으면 `REMEMBER_NOT_OFFERED`다. 응답자 확인을 먼저 하고, Store도 저장 직전에 같은 상한을 검사한다. 거절, 입력, 재실행 질문에는 기억을 적용할 수 없다. 제안이 없는 답에 기억을 붙이면 `REMEMBER_NOT_OFFERED`다.

| 일치 조건 | 예 |
| --- | --- |
| Agent와 키 | `notes` Agent의 `notion.write`. 저장소별로 제한하려면 `github.push:acme/site`처럼 대상도 키에 포함한다. |
| 실행 대상 | 연결 ID·소유자와 고정 실행 대상을 모두 대조한다. 각 값이 없는 경우도 일치해야 하고 비어 있는 값은 다른 대상을 허용하지 않는다. |
| 요청자 | 기본은 처음 요청한 사람. 앱이 승인 요청에 `any_requester`를 설정한 경우 여러 요청자에게 적용할 수 있다. |
| 범위 | `thread`는 [호출 경로에 따른 한 범위](delegated-approvals.md#model)다. `always`는 같은 Agent·키·실행 대상·요청자 조건에 맞는 모든 범위다. |
| 유효 기간 | `remember_expires_in`이 있으면 해당 기간까지만 유효하다. 거둔 Grant는 사용할 수 없다. |

요청자가 없는 run은 질문에 기억 선택지를 싣지 않는다. 이런 호출이 기존 Grant를 쓰려면 Grant가 모든 요청자에게 적용되어야 한다. 현재 호출 정책이 거절하면 Grant 조회로 넘어가지 않는다. 이미 열려 있는 질문은 나중에 같은 조건의 Grant가 생겨도 직접 답해야 한다.

설정 화면에서는 `grants`로 조회하고 `revoke_grant`로 철회한다. 관리자가 `grant`로 사전 승인을 등록할 때도 요청자와 실행 범위를 명시한다. 철회와 호출 시작이 경합하면 Store가 실행 직전까지 Grant의 유효성을 확인한다.

`upto`는 새 답에만 적용된다. 저장된 Grant의 매칭과 사전 승인은 유지한다. 예전 질문에 대한 답이 승인 재개 직전에 동의를 만들 수 있으므로 권한을 줄이려면 [키 교체와 미결 질문 처리](declarative-permissions.md#narrowing)를 확인한다. 두 정책이 모두 물으면 상한까지 같아야 제안을 남긴다. 기본 상한은 저장된 질문과 지문에서 생략하고 복구할 때 `thread`를 적용한다.

### 실행 중 기억한 승인 다시 확인하기 {#recheck-grant}

Rust에서 외부 요청 준비가 오래 걸리면 전송 직전과 결과를 보여 주기 직전에 `cx.recheck_grant().await`를 호출한다. 실행 중 사용한 Grant가 있으면 Runtime이 원래 조회 조건으로 Store를 다시 읽는다. 같은 행과 승인 조건이 유지돼야 한다. 철회·만료, 더 넓은 범위의 다른 승인, 동일 ID의 승인자·기한 변경, 조회 실패나 취소가 있으면 오류를 반환한다. 원래 승인 ID는 호출 기록에 남는다.

즉시 허용이나 이번만 승인으로 시작한 호출은 재사용한 Grant가 없어 통과한다. 실행 중인 도구의 호스트가 없으면 오류다. 이 검사는 새 승인을 발급하거나 앱의 계정·대상 검사를 대신하지 않는다.

저장소 조회와 외부 요청은 별개다. 전송 전 거절은 `ToolsetCallError::NotSent`로 처리한다. 이미 보냈을 수 있다면 결과를 가리고 `ToolsetCallError::Unknown`으로 종료한다. 재전송을 막아야 하는 Toolset은 `allows_unknown_retry()`에서 `false`를 반환한다. 앱은 원본 서비스에서 기존 요청의 처리 상태를 확인한다.

### 같은 대화에서 한 자원만 다시 승인 없이 사용하기 {#resource-grants}

Rust 앱이 독립 Task 사이에서 특정 문서의 미리보기만 다시 허용하려면 작업을 시작할 때와 도구 호출을 판정할 때 각각 범위를 지정한다. 대화의 일반 Grant를 공유하는 설정은 그대로 둔다.

```rust
use std::time::Duration;
use stonetread::{Ask, PermissionDecision, RememberOffer, TaskRequest};

fn preview(resource: &[u8]) -> stonetread::Result<PermissionDecision> {
    let offer = RememberOffer::for_resource("preview", resource, Duration::from_secs(300))?;
    Ok(PermissionDecision::Approval(
        Ask::new("이 문서의 현재 버전을 5분 동안 미리 볼까요?").remember(offer),
    ))
}

let request = TaskRequest::new(&thread, "desk", &owner, key, "문서 미리보기")
    .reuse_resource_grants(true);
let task = runtime.start_task(request).await?;
```

- `resource`에는 앱이 확인한 업무 ID, 연결 판본, 문서 ID와 버전 등 승인 경계를 결정하는 값을 순서가 고정된 형태로 직렬화한다. 모델이 제시한 값은 먼저 원본과 대조한다. 도구 인자가 달라도 같은 범위로 승인할 수 있는지 앱의 gate에서 판단한다.
- `action`은 공백 없는 ASCII 키다. 자원 바이트는 비어 있으면 안 되고 유효 기간은 양의 밀리초 단위다. 엔진은 실제 도구명, Toolset과 계정 소유자 ID를 추가해 불투명한 승인 키를 만든다. 자원 원문은 키에 남지 않는다. 질문의 `remember.key`는 발급된 Grant의 `key`와 일치한다. 질문을 보관하지 않은 관리 화면은 같은 `for_resource` 결과에 `bind_tool("docs__get", Some("docs"), account_owner)`를 한 번 적용해 키를 구한다. 로컬 도구에는 `bind_tool("preview", None, None)`을 사용한다. gate에서는 엔진이 바인딩하므로 원래 offer를 반환한다.
- 처음에는 `delegated_approvals(true)`가 켜진 Runtime에서 `questions_for`로 질문을 읽는다. `offer.is_resource()`이면 이번 호출만 승인하거나 `Answer::approve(&q.id).remember(Remember::Thread)`로 기억할 수 있다. 외부 계정 소유자가 있으면 그 소유자, 없으면 원래 요청자만 기억할 수 있다. `Always`와 `any_requester`는 허용하지 않는다.
- 다음 루트 Task에도 같은 옵션을 지정한다. 원래 대화, 담당 Agent, 요청자, 대상 계정, 승인자, 자원, 실제 도구, 동작과 기간이 모두 일치해야 한다. 자식 작업은 이 선택을 물려받지 않는다. 일반 대화 승인이나 `NewGrant`로 자원 승인을 대신할 수 없다. 화면에서는 `Grant::is_resource()`로 구분하고 `revoke_grant`로 철회한다.
- Tool과 Runtime이 모두 질문하면 양쪽의 자원 제안이 같아야 한다. 한쪽만 자원을 지정하거나 자원·기간이 다르면 판본을 확인할 수 없어 차단한다. 한쪽이 `Open`이면 다른 쪽의 자원 조건을 적용한다.
- 순차 도구가 앞에서 자원을 변경할 수 있어 첫 승인, 기억한 승인, 명시적 재실행 모두 실제 시작 직전에 조건을 다시 확인한다. 대기 중 판본이 바뀌거나 기억한 승인이 만료·철회되면 시작 전 호출은 거절하고 이미 실행한 호출은 결과 불명으로 남긴다. 새 요청은 현재 정책으로 판단한다.
- 결과가 불명확하면 멱등성 선언이 있어도 자동 재실행하지 않는다. 재실행 질문은 별도 결정을 받아야 하고 기억할 수 없다. 같은 외부 효과를 새 호출 ID로 다시 요청하는 경우는 앱의 중복 처리 규칙으로 보호한다.

### 어느 계정으로 하는가 (Q6)

로컬 도구는 서비스가 실제로 사용할 계정과 리소스를 고정한 설정에서 `ToolTarget`을 만든다. 예를 들어 `ToolTarget::new("issues", "org-7/repo-42/user-3")?`를 지정하면 승인 질문에 `local:v1:issues:org-7/repo-42/user-3`이 표시된다. 같은 `grant_key`를 쓰더라도 `repo-43`에는 기존 승인을 재사용할 수 없다. 실행 대상 키가 승인자를 정하지는 않는다. [실행 대상 설정과 업그레이드](../components/permissions.mdx#tool-target)

앱은 외부 계정 연결 시 얻은 토큰을 관리한다. Toolset에는 사용자가 식별할 수 있는 `account`와 승인할 `account_owner`를 등록한다. 자격 증명 콜백은 목록을 읽거나 호출을 보낼 때 그 계정의 토큰을 제공한다. 승인 뒤 이름표가 달라지면 실행을 중단하고 `TOOLSET_ACCOUNT_CHANGED`를 기록한다. [McpToolset](../components/mcp.mdx)

### 기록 (Q7)

`requested_by`는 원래 호출의 요청자다. 도구가 실행될 때 `approved_by`는 일회성으로 승인한 사람이나 재사용한 Grant를 만든 사람이다. gate가 즉시 허용한 호출에는 승인자가 없다. 승인 결과를 읽는 UI는 실제로 실행해 반환된 도구 결과의 `metadata.stonetread.allowedBy`와 `approvedBy`를 확인할 수 있다.

### 모델이 듣는 말

| 상황 | 호출 상태와 후속 행동 |
| --- | --- |
| 호출 정책의 거절 | `denied`. 모델이 정책의 거절 사유를 읽는다. |
| 사용자가 이번 실행을 거절 | `rejected`. 거절 사유가 모델에 전달된다. |
| 외부 서비스의 처리 여부를 알 수 없음 | `unknown`. 멱등성을 선언한 호출은 현재 권한이 유효하면 최대 한 번 자동 재실행한다. 그 외에 사람이나 Grant가 승인한 호출은 `retry` 질문으로 확인하고, 호출 정책이 즉시 허용한 호출은 불명확한 결과를 모델에 전달한다. |

재실행 질문에는 기존 Grant로 답할 수 없다. 사용자가 재실행을 거절하면 원래 호출 결과는 `unknown`으로 남는다. 재실행 뒤에도 결과를 모르면 다시 묻지 않는다. [Tool 재실행 예제](../examples/tools.md#결과를-모를-때)

### 실행 중인 도구가 앞선 요청 확인하기

Rust의 도구 본문은 `cx.inspect_admission("tray_light", &args).await?`로 현재 호출의 허용 근거(`allowed_by`), 사용한 Grant ID(`grant_id`), 같은 호출의 재시도 횟수(`retries`)를 읽을 수 있다. 실행기는 이번 호출을 제안한 단계까지만 대조한다. 다른 호출의 결과와 Task 전체 이력을 읽지 않는다. Toolset은 `"station__release_key"`처럼 등록된 전체 이름을 넣는다. 저장한 이름과 실행 인자 JSON이 일치해야 한다. 게이트 평가 중이거나 실행이 끝났거나 이번 호출을 검증할 수 없으면 오류를 반환한다.

앞선 실행 결과까지 필요하면 `cx.inspect_attempt("release_key", &args).await?`를 사용한다. `admission`에 같은 시작 정보가 담기고 `prior_unknown`에 앞선 호출의 확인 결과가 담긴다. 이미 종료한 단계에서 제기한 비차단 질문에 늦게 답하면 답변을 읽는 실행은 그 질문을 제기한 단계의 이력을 이어간다.

`prior_unknown`은 다른 호출 ID로 같은 요청자·Agent·도구·대상·계정 소유자·인자가 이미 `unknown`으로 기록됐는지 알려 준다. 독립 Task에서는 해당 Task의 이전 회차와 현재 회차만 조사한다. 일반 실행에서는 현재 Run과 `continues`로 이어진 선행 Run만 조사한다. 같은 대화의 별도 요청이나 같은 인스턴스의 새 Task는 제외한다. 원래 인자, 응답 본문, 계정 정보는 반환하지 않는다.

이 값은 조회 시점의 기록이다. 병행 중인 두 호출은 모두 전송될 수 있다. 앱은 현재 권한과 `recheck_grant()`를 필요한 시점에 확인하고, 동시 실행은 외부 서비스의 중복 방지 기능으로 보호한다. [자전거 대여소 예제](../../examples/handbook/src/bin/bicycle-station.rs)는 두 번째 호출이 승인돼도 앞선 전송 결과가 불명이면 열쇠 배출을 보류한다.

## 권한 판단 예시 {#네-가지-경우}

민수가 지영의 계정으로 Notion 페이지 작성을 요청했다. 현재 `gate` 콜백이 승인을 요청하면 기본 규칙상 지영이 답한다. 이어지는 호출에서 `requested_by`는 민수이고 `approved_by`는 지영이다. 그동안 계정이 바뀌었거나 앱의 호출 정책이 민수의 프로젝트 접근을 거절하면 요청을 보내지 않는다. 다른 워커가 실행을 맡아도 같은 호출과 질문을 Store에서 복구한다.

## 앱의 접근 제어 {#앱의-몫과-넣지-않는-것-q8}

로그인, 대화 조회·구독, 실행 시작·취소, Grant 관리와 외부 계정 연결의 접근 권한은 앱 진입점에서 확인한다. 응답 처리기는 인증된 사용자를 `by`에 전달한다. 취소 처리기는 대상 run에 대한 권한을 확인한 뒤 Rust의 `run.cancel().await?` 또는 Python의 `await run.cancel()`을 호출한다.

## API

대화 전체에서 질문을 찾으려면 Rust의 `Runtime::answer(&ThreadId, answers, &Author)` 또는 Python의 `await runtime.answer(thread, answers, by=user)`를 쓴다. 특정 run에서 나온 질문과 독립 실행의 질문에는 Rust의 `run.answer(answers, &user).await?` 또는 Python의 `await run.answer(answers, by=user)`가 맞는다. 반환된 핸들은 첫 번째 답을 이어서 처리할 run을 가리킨다. [Permission](../components/permissions.mdx)

## 저장 기록

`st_tool_calls`는 허용 경로(`allowed_by`), 실행 대상(`account`), 적용한 승인(`grant_id`)과 호출 상태를 기록한다. `st_questions`에는 답한 사람과 시각, 선택값이 남는다. `st_grants`에서 Grant의 생성·만료·철회 정보를 읽는다. [Store](storage.md)

수동 Rust 도구와 Toolset 도구의 인자는 호출 정책과 도구 실행 전에 JSON Schema로 검사한다. 질문의 response schema는 답을 제출할 때 검증한다. 스키마 안의 참조는 사용할 수 있고, 네트워크와 로컬 파일을 읽어야 하는 외부 참조는 거절된다. 질문의 choices는 화면에서 선택할 수 있는 제안이며, 선택값을 강제하려면 응답 스키마의 enum을 지정한다.

실행 결과가 불명확해 재승인을 받은 경우에도 입력은 최초 입력 질문에 사람이 제출한 값을 사용한다. 재실행 승인자는 재실행 질문에 답한 사람이다. 기본 승인 문구가 200자를 넘으면 마지막에 생략을 표시하고 전체 저장 인자는 해당 질문의 arguments에서 확인한다.

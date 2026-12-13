---
sidebar_label: 선언형 Permission 정책
description: 도구 실행 권한, 승인 응답자, 사용자 동의와 외부 계정을 구분하고 Rust와 Python에 같은 승인 규칙을 적용한다.
---

# 선언형 Permission 정책과 인증 책임

**1~4단계 구현됨**

이 문서는 [승인 규칙](permissions.md)과 [공개 API](../components/permissions.mdx)를 확장하는 방법을 설명한다. 구현은 [도구 선언](#phase-1) → [MCP 연결](#phase-2) → [정책 목록과 엄격 모드](#phase-3) → [Skill 승인](#phase-4) 순으로 진행한다.

## 한눈에

민수가 지영의 Notion 계정으로 회의록을 쓰려고 한다. 앱은 민수에게 그 업무를 요청할 권한이 있는지 확인한다. 지영은 자기 계정으로 이번 작업을 실행해도 되는지 답한다. 지영이 ‘이 대화에서 계속 허용’을 선택하면 다음 호출도 민수의 **현재 권한**을 확인하고, 조건이 맞으면 질문을 생략한다. 지영이 연결을 해제하면 예전 동의가 남아 있어도 그 계정으로 실행할 수 없어야 한다.

| 순서 | 결정할 사항 | 누가 무엇을 확인하나 |
| --- | --- | --- |
| 1. 요청 | 누가 어느 대화에서 요청했는가 | 앱이 세션과 대화 접근 권한을 확인하고 `requested_by`를 정한다. |
| 2. 대상 | 어느 계정과 리소스를 쓰는가 | 앱이 검증한 로컬 `ToolTarget` 또는 MCP 연결 ID를 도구에 고정한다. |
| 3. 실행 권한 | 이 호출을 허용하는가 | Tool 또는 Toolset의 판단에 Runtime `gate`를 적용한다. 어느 쪽이든 거절하면 중단한다. |
| 4. 동의 | 사람에게 다시 물어야 하는가 | 합친 결과가 기억 키를 가진 승인 요청일 때만 엔진이 저장된 동의(`Grant`)를 조회한다. |
| 5. 응답 | 누가 어떤 범위까지 허용했는가 | 앱이 응답자를 인증해 `by`를 전달한다. 엔진이 응답 권한과 제안 범위를 검사하고 Store가 답과 동의를 함께 기록한다. |
| 6. 실행 | 승인받은 호출과 지금 실행할 호출이 같은가 | 엔진이 재개 전 대상·인자·정책을 다시 확인한다. 앱이 해당 연결용 자격 증명을 제공한다. |

**선언은 기존 `PermissionDecision`으로 변환한다.** 선언 평가 코드는 Rust core에 한 번만 구현하고, 재개하거나 재시도할 때도 같은 코드로 다시 평가한다. Python은 선언값과 검증한 인자를 넘긴다. 질문 저장, 답변 처리, 재개, 동의 조회와 철회는 기존 경로를 사용한다.

| 하려는 일 | 변경 전 | 구현 후 |
| --- | --- | --- |
| 로컬 도구의 승인을 기억하기 | `gate` 함수 작성 | `#[tool(approval(remember))]` |
| 이 대화까지만 허용하기 | 앱이 `may_answer`에서 넓은 답을 거절 | 질문에 `upto`를 담고 화면과 서버가 함께 적용 |
| 저장소별로 승인받기 | 함수에서 키 조립 | `remember = "github.push.v1:{repo}"` |
| 여러 도구에 같은 기본값 쓰기 | 각 메서드에 반복 | 로컬 그룹의 `approval`, 원격 도구의 `ToolsetPolicy` |
| 사용자별 외부 계정 연결하기 | 앱마다 빌더로 변환 | `McpToolsetConfig`와 앱의 자격 증명 콜백 |
| 선언 누락 찾기 | 개별 코드 검토 | `Agent::permissions()`와 엄격 모드 |
| Skill 본문 읽기 전에 묻기 | 지원하지 않음 | `Skill::approval` |

## 결정한 값 {#decisions}

1. **기억의 기본 상한은 `thread`다.** `always`는 명시해야 한다. 저수준 `PermissionDecision::remember(key)`도 같다. 기억을 선언하지 않으면 이번 호출만 승인할 수 있다.
2. **Skill 승인은 선택 사항이다.** 이름을 쓰는 키는 `skill.{name}`이다. 새 호출에서 내용 변경 시 다시 묻게 하려면 `pin_content()`를 켠다. 이미 열린 질문은 항상 해당 버전에 묶는다.
3. **로컬 Tool은 기본 허용이다.** 운영 앱은 엄격 모드로 선언 누락을 잡을 수 있다. 원격 Toolset의 기본값은 매번 승인이다.
4. **계정 연결을 요청하는 질문과 거부 기억은 후속 설계로 남긴다.** 이번 범위에서 앱은 연결·토큰을 관리하고 프레임워크는 실행 대상의 일치를 확인한다.

## 1. 도구에 승인을 선언한다 {#approval}

### Rust와 Python에서 같은 조건 쓰기 {#tool-declaration}

앱이 제공하는 `push_branch` 함수로 저장소에 변경 사항을 올리는 예다. `repo`가 `acme/site`이면 `github.push.v1:acme/site`로 동의를 제안한다. 질문의 응답 기한은 10분이다. 사용자는 이번만 허용하거나, 이 대화 또는 모든 대화에서 최대 30일 동안 허용할 수 있다.

```rust
// 사용자 gate에서도 같은 상한과 유효기간을 명시한다.
PermissionDecision::approval("이 저장소에 변경 사항을 올릴까요?")
    .remember(format!("github.push.v1:{}", args.repo))
    .upto(Remember::Always)
    .remember_expires_in(Duration::from_hours(24 * 30))
    .expires_in(Duration::from_mins(10))
```

두 SDK에서 다음 선언은 같은 승인 조건을 만든다.

```rust
/// 저장소의 지정한 브랜치에 변경 사항을 올린다.
#[tool(approval(
    message = "이 저장소에 변경 사항을 올릴까요?",
    remember = "github.push.v1:{repo}",
    upto = "always",
    remember_expires_in = "30d",
    expires_in = "10m",
))]
async fn push(repo: String, branch: String) -> ToolResult<String> {
    push_branch(repo, branch).await
}
```

```python
@tool(approval=Approval(
    message="이 저장소에 변경 사항을 올릴까요?",
    remember="github.push.v1:{repo}",
    upto="always",
    remember_expires_in=30 * 24 * 60 * 60,
    expires_in=10 * 60,
))
def push(repo: str, branch: str) -> str:
    """저장소의 지정한 브랜치에 변경 사항을 올린다."""
    return push_branch(repo, branch)
```

| 의도 | Rust 매크로 | Python |
| --- | --- | --- |
| 허용을 명시 | `#[tool(open)]` | `@tool(open=True)` |
| 매번 묻기 | `#[tool(approval)]` | `@tool(approval=True)` |
| 공개 이름으로 기억 | `#[tool(approval(remember))]` | `@tool(approval=Approval(remember=True))` |
| 지정한 키로 기억 | `#[tool(approval(remember = "export.team"))]` | `@tool(approval=Approval(remember="export.team"))` |

옵션 `remember`, `upto`, `any_requester`, `remember_expires_in`, `expires_in`, `message`는 매크로·빌더·Python에서 같은 뜻으로 쓴다. 빌더는 `Tool::open()`과 `Tool::approval_with(Approval)`을 제공한다. 기존 `Tool::approval()`의 매번 묻는 동작을 유지한다.

```rust
let approval = Approval::new()
    .message("팀 목록을 공유할까요?")
    .remember("export.team")
    .upto(Remember::Always)
    .remember_expires_in(Duration::from_hours(24 * 30))
    .expires_in(Duration::from_mins(10));
let export = export_tool().approval_with(approval);
```

- `Approval`은 직렬화 가능한 core 값이다. 평가 결과는 `PermissionDecision::Approval(Ask)`다. 메시지를 생략한 로컬 도구는 기존 설명 첫 문단과 인자·공개 기본값으로 200자 이내의 문구를 만든다. 지정한 문구에도 기존 공개 기본값 표시 규칙을 적용한다.
- `remember(key)`와 `remember_by_name()`을 연속 호출하면 마지막 설정을 쓴다. 매크로에서 중복된 옵션, `open`과 `approval` 또는 `gate`의 동시 지정은 오류다. 빌더와 Python도 상충하는 선언을 거절한다.
- `upto`, `any_requester`, `remember_expires_in`을 선언하려면 기억 키가 필요하다. 최종 선언을 검사하므로 빌더 호출 순서는 자유롭다. 저수준 `PermissionDecision`은 기존처럼 키가 없으면 제안을 만들지 않는다.
- 매크로의 기간은 양의 정수와 `s`, `m`, `h`, `d` 중 한 단위로 쓴다. Rust 빌더는 `Duration`, Python 호출은 초 또는 `timedelta`, 저장용 JSON은 밀리초 정수를 받는다. 선언에서 0, 오버플로, 지원 범위 밖의 값과 밀리초로 정확히 나타낼 수 없는 값을 거절한다.
- 저수준 gate는 `PermissionDecision::approval("공유할까요?").remember("export.team").upto(Remember::Always)` 또는 `PermissionDecision.approval("공유할까요?", remember="export.team", upto="always")`를 반환할 수 있다. 저수준 키는 완성된 문자열로 취급한다.

### 어떤 작업이 동의를 공유하는가 {#remember-key}

| 선언 | 완성된 키 예 | 공유 범위 |
| --- | --- | --- |
| `remember("export.team")` | `export.team` | 의도적으로 이 키를 쓰는 모든 도구 |
| `remember_by_name()` | `issues__close` | 그룹 변환과 `preserve_names()`까지 적용한 최종 공개 이름 |
| `remember("github.push.v1:{repo}")` | `github.push.v1:acme/site` | 해당 저장소의 모든 브랜치 |
| `remember("github.push.v1:{repo}:{branch}")` | `github.push.v1:acme/site:main` | 해당 저장소의 해당 브랜치 |

Grant는 **Agent·키·실행 대상·요청자·실행 범위**로 찾는다. 도구명은 별도 조회 조건에 없다. 같은 대상에서 고정 키와 이름 기반 키가 겹쳐도 동의를 공유한다. 앱은 공유할 작업에만 같은 키를 부여한다. 테넌트나 외부 계정은 앱이 정한 실행 대상에 포함한다.

**템플릿 문법**

- 첫 자리표시자 앞에 고정된 작업명과 `:`를 둔다. `{repo}` 단독은 허용하지 않는다. `{name}`은 입력 스키마의 최상위 속성 하나를 가리킨다. 중첩 경로, 식, 임의의 문자열 변환은 지원하지 않는다.
- 문자열은 영문자·숫자·`.`·`_`·`/`·`-` 중 한 글자 이상이다. 정수는 `i=1`, `i=-1`처럼 십진수로, 불리언은 `b=true` 또는 `b=false`로 쓴다. 문자열 `"1"`과 정수 `1`은 다른 키를 만든다.
- 두 자리표시자 사이에는 값에 등장할 수 없는 고정 구분자를 둔다. `push:{org}:{repo}`는 가능하고 `push:{org}{repo}`, `push:{org}/{repo}`는 오류다. 완성된 키는 `check_grant_key`의 공백 없는 인쇄 가능 ASCII 1~128자 규칙을 따른다.

**검사 시점**

| 시점 | 처리 |
| --- | --- |
| 선언 | 잘못된 문법·고정 키는 거절한다. 이름 인자가 있는 Rust 매크로는 없는 인자명도 컴파일 오류로 알린다. |
| Agent 구성 | `Input<T>`, 빌더, 그룹 기본값을 상속한 멤버와 Python 도구는 공개 스키마를 확인한다. 없는 속성은 `INVALID_ARGUMENT`다. 원격 도구는 이때 문법만 검사한다. |
| 호출 | 도구 입력 검증을 먼저 마친다. 공개 기본값을 적용한 뒤에도 값이 없거나 `null`인 경우, 값 규칙 위반, 길이 초과, 원격 속성 누락이면 **기억 제안 없이 묻는다.** 잘못된 도구 입력과 gate 자체의 실패는 기존 오류로 처리한다. |

키는 질문·동의 관리 화면과 저장소에서 보인다. 원본 인자 기록과 Runtime gate의 입력을 유지하면서 다음 규칙으로 키를 만든다.

- Rust 이름 인자의 `#[arg(default = …)]`와 Python `expose_defaults=True`로 공개한 기본값을 반영한다. Python에서 비공개 기본값을 사용한 속성이 키에 필요하면 기억 제안을 뺀다.
- `Input<T>`는 임의의 Serde 변환과 기본값을 허용하며 `Serialize`를 요구하지 않는다. 원본 JSON을 변환 결과로 간주하지 않는다. 타입에서 확인한 공개값을 제공할 수 없는 경우 템플릿으로 기억을 제안하지 않는다. 이때 인자별 동의가 필요하면 `&T`를 받는 gate에서 완성된 키를 만든다.

### 로컬 그룹과 멤버의 우선순위 {#group-default}

```rust
#[toolset(name = "issues", description = "이슈 관리", target = target,
          approval(remember))]
impl Issues {
    fn target(&self) -> ToolTarget { self.target.clone() }

    /// 이슈 목록을 조회한다.
    #[tool(open)]
    async fn list(&self) -> ToolResult<String> { self.client.list().await }

    /// 이슈를 닫는다.
    #[tool]
    async fn close(&self, number: u64) -> ToolResult<String> {
        self.client.close(number).await
    }

    /// 닫힌 이슈를 다시 연다.
    #[tool(gate = reopen_gate)]
    async fn reopen(&self, number: u64) -> ToolResult<String> {
        self.client.reopen(number).await
    }
}
```

빌더에서는 `ToolGroup::approval(Approval)`을 쓴다. 멤버에 `open`, `approval`, `gate`가 모두 없을 때만 그룹 기본값을 적용한다. 위 예에서 `list`는 즉시 허용하고 `close`는 `issues__close`로 묻는다. `reopen_gate`가 `Open`을 반환하면 그룹 승인은 생략된다. 모든 멤버에 강제할 조건은 Runtime gate에 둔다.

한 도구에 `gate`와 `approval`이 함께 있으면 gate가 `Open`일 때만 해당 도구의 `approval`을 적용한다. 승인·입력·거절을 반환하면 그 결과를 쓴다. 그룹을 펼칠 때 명시한 선언과 상속 여부를 보존한다. Python의 내부 인자 검증 함수는 사용자 gate로 세지 않는다.

### 새 동의의 범위와 답 검증 {#upto}

`RememberOffer.upto`는 **해당 질문에 답하면서 새로 만들 수 있는 동의의 상한**이다.

| 질문의 제안 | 승인 화면 | 허용하는 `Answer.remember` |
| --- | --- | --- |
| 없음 | 이번만 | 생략 |
| `Thread` 기본값 | 이번만, 이 대화에서 | 생략, `thread` |
| `Always` | 이번만, 이 대화에서, 항상 | 생략, `thread`, `always` |

- `thread`는 현재 실행 범위 하나다. 독립 실행에서는 원래 독립 실행과 이를 잇는 후속 run을 가리킨다. `always`는 나머지 조건이 맞는 모든 실행 범위에 적용된다. `remember_expires_in`을 두면 ‘항상’에도 만료가 있다.
- Rust `.any_requester()`, 매크로 `any_requester`, Python `any_requester=True`는 동의를 다른 요청자까지 확대한다. 기본은 원래 요청자만이다. 화면은 적용 대상과 유효기간을 구분해 보여 준다. 요청자가 없는 run, 입력 질문, 재실행 질문에는 기억을 제안하지 않는다.
- Tool과 앱이 모두 승인을 요구하면 키·요청자 조건·동의 기간·`upto`가 모두 같을 때만 제안을 남긴다. 하나라도 다르면 이번 호출만 묻는다. 입력 질문이 섞이면 입력을 받고, 두 입력 스키마가 다르면 거절한다.
- `expires_in`은 질문의 답변 기한이다. 생략하면 Runtime `question_timeout`을 따른다. 두 정책이 물으면 각 기본값을 적용한 뒤 더 이른 기한을 쓴다. 동의의 유효기간은 답이 저장된 시각부터 센다.

**응답 처리 순서**

1. AG-UI에서 알 수 없는 `remember` 문자열은 `INVALID_ARGUMENT`다. 닫힌 질문의 답은 직접 호출에서 `QUESTION_NOT_PENDING`, `receive`에서 건너뛰기로 처리한다.
2. 열린 질문은 `may_answer` 또는 기본 응답 권한을 먼저 검사한다. 응답자가 없거나 정책이 거절·실패·시간 초과하면 `ANSWER_NOT_ALLOWED`다.
3. 값이 있는 `remember`는 기억을 제안한 승인 질문의 승인 답에만 허용한다. 상한을 넘거나 제안이 없으면 `REMEMBER_NOT_OFFERED`다. 응답 스키마도 검사한다.
4. 엔진의 `check_remember`와 Store의 `judge_answer`가 동일한 core 판단 `RememberOffer::allows(scope)`를 쓴다. Store는 잠금 안에서 질문 상태·기한과 답 조건을 다시 확인한다. 범위 위반 시 질문은 대기 중으로 남고 답·Grant·동봉 메시지·도구 결과를 모두 기록하지 않는다.

**저장과 화면 전달**

저장용 JSON과 승인 지문에서는 기본값 `thread`를 생략하고 읽을 때 복원한다. `always`는 명시한다. AG-UI interrupt의 `metadata.stonetread.remember`, 스냅샷의 `remember`와 Python `PendingQuestion.remember`에는 기본값도 명시한다. 제안이 없으면 화면에 기억 버튼을 그리지 않는다.

```json
{
  "remember": {
    "key": "github.push.v1:acme/site",
    "anyRequester": false,
    "upto": "thread",
    "expiresIn": 2592000000
  }
}
```

위 예시는 상한을 기본값으로 둔 AG-UI 제안이다. `expiresIn`은 유효기간을 설정한 경우에만 밀리초로 보낸다. 답은 기존 `{"approved":true,"remember":"thread"}` 형식을 유지한다. 서버가 저장한 질문으로 검사한다.

### 정책을 좁힐 때 {#narrowing}

**새 질문의 상한을 바꿔도 이미 저장한 Grant는 유지된다.** 앱이 `Runtime::grant`로 미리 넣은 동의도 같은 조회 규칙을 따른다. 두 정책이 함께 묻는 경우의 요청자·유효기간 추가 검사는 보존한다. `upto`는 Grant 조회 조건에 추가하지 않는다.

답과 동의는 한 트랜잭션에서 저장된다. 이어지는 run에서 승인 조건이 달라져 원래 호출을 거절해도 저장된 동의가 남는다. 예전 질문이 허용한 `always` 답이 정책 변경 뒤 도착할 수 있다.

| 대화 A에서 질문을 연 뒤 변경한 정책 | 예전 질문에 ‘항상’으로 답한 결과 | 대화 B의 같은 요청 |
| --- | --- | --- |
| `report.v1` 유지, 상한을 `thread`로 축소 | 원래 호출은 거절된다. `report.v1`에 전체 범위 동의가 남는다. | 다른 조건이 맞으면 동의로 실행한다. |
| `report.v2`로 교체, 상한을 `thread`로 축소 | 원래 호출은 거절된다. 동의는 `report.v1`에만 남는다. | 새로 묻는다. |

엔진의 `loop_grants`에서 위 두 경우를 Memory와 MySQL로 검증한다.

- **기존 동의도 끊으려면** 같은 키를 공유하는 작업의 키를 함께 교체한다. 이전 키를 재사용하지 않는다. 이름 기반 키를 쓰던 도구도 버전이 있는 고정 키로 전환할 수 있다.
- **즉시 차단하려면** Runtime gate에서 거절한다. 예전 답의 접수도 금지하려면 앱의 `may_answer`에서 원래 응답 권한을 확인하고, 질문의 키가 현재 정책에서 유효한지도 검사한다.
- **키를 유지하면서 철회하려면** 구 정책의 질문 생성과 승인 접수를 중지하고, 진행 중인 입력을 정리한 뒤 미결 질문을 종료하고 남은 동의를 ID별로 철회한다. 질문 하나는 거절 또는 만료로 닫힌다. `cancel`은 run 전체에 영향을 주고 AG-UI의 `status: cancelled`는 질문을 열린 채 둔다. 특정 대화의 조회만으로는 전체 범위 동의를 찾을 수 없고 독립 실행에 한정한 동의는 공개 목록에 나오지 않는다. 모두 확인할 수 없으면 키를 교체한다.

## 2. 원격 도구 정책과 MCP 계정 연결 {#toolset-policy}

### 호출 인자를 받는 Toolset 정책

`Toolset::gate`에 스키마 검증을 마친 인자를 추가한다. `McpToolset`, `ScriptedToolset`, 사용자 구현과 Python의 `gate(tool, arguments, ctx)`에 함께 적용한다. 기존 두 인자 형식은 제거한다.

```rust
fn gate(&self, tool: &ToolsetTool, arguments: &Value, cx: &ToolContext)
    -> PermissionDecision;
```

앱이 데이터로 관리할 수 있는 정책은 `ToolsetPolicy`로 표현한다. 아래 정책에서 `search`와 `fetch`는 바로 실행하고, 문서 작성과 수정은 같은 프로젝트의 동의를 공유한다.

```rust
let policy = ToolsetPolicy::ask()
    .open(["search", "fetch"])
    .approval(
        ["create_page", "update_page"],
        Approval::new().remember("notion.write.v1:{project}"),
    )
    .deny(["delete_workspace"], "워크스페이스 삭제는 지원하지 않습니다");
```

| 우선순위 | 규칙 | 결과 |
| --- | --- | --- |
| 1 | `open(names)`, `approval(names, approval)`, `deny(names, reason)` | 서버가 준 원래 이름과 정확히 일치한 규칙을 적용한다. |
| 2 | `trust_read_only_hint()` | 앱이 신뢰한 서버의 유효한 목록에서 `readOnlyHint: true`인 도구만 바로 실행한다. 기본은 꺼짐이다. |
| 3 | `ask()`, `ask_with(approval)`, `closed(reason)` | 각각 매번 승인, 지정한 승인, 거절이다. |

- `closed(reason)`을 선택하면 앞선 규칙에 해당하지 않는 도구를 거절한다. 힌트 신뢰를 켜면 이름 규칙에 없는 읽기 도구도 열릴 수 있다. 정해진 이름만 허용하려면 `closed`와 이름 규칙만 쓴다.
- 서버 장애로 마지막 목록을 쓰는 경우(`stale`)에는 힌트를 건너뛴다. 엔진은 스냅샷에 `stale`을 보존하고 선언 정책을 평가할 때 도구 정보와 함께 core에 전달한다. `idempotentHint`는 자동 재시도를 허용하지 않는다. [MCP 목록과 캐시](skills-and-toolsets.md#규칙) · [MCP 도구 주석 신뢰 규칙](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
- MCP 빌더는 중복 규칙, 명시한 `tools`에 없는 규칙 이름, `policy`와 `gate`의 동시 지정을 거절한다. 빌더가 없는 `ScriptedToolset`은 `Agent::build()`에서 선언 충돌을 검사한다. `tools`를 생략하면 목록을 얻은 뒤 찾지 못한 규칙 이름을 한 번 경고한다. 목록 조회 실패를 이름 누락으로 처리하지 않는다.
- Rust `.policy(policy)`와 Python `policy=`로 지정한다. `Toolset`은 선언 조회 메서드를 제공하고 `Arc<T>`도 이를 위임한다. 엔진은 선언이 있으면 core의 공통 평가 함수를, 사용자 함수가 있으면 해당 `gate`를 호출한다. 기본 정책은 `ask()`다. 기억 키를 이름으로 만들 때는 `notion__create_page`처럼 접두사를 포함한 공개명을 쓴다. 메시지를 생략하면 기존 원격 도구의 `Run {toolset}__{tool}?` 문구를 유지한다.

### 연결 ID와 자격 증명 {#connection}

앱이 검증한 **서버·테넌트 또는 워크스페이스·외부 계정·소유자**의 조합에 불변 연결 ID를 부여한다. 사용자별 MCP 연결은 이 ID를 기존 `account`에 넣는다. 앱은 ID로 사람이 읽을 수 있는 계정명과 대상 조직을 조회해 승인 화면에 표시한다.

| 변경 | 연결 ID와 동의 처리 |
| --- | --- |
| 동일한 계정의 토큰 갱신, 표시 이름 변경 | ID를 유지한다. 현재 권한을 검사한 후 같은 동의를 쓸 수 있다. |
| 실제 서버·조직·외부 계정 또는 소유자 ID 변경 | 새 ID를 발급한다. 이전 대기 호출과 동의를 새 대상으로 옮기지 않는다. |
| 연결 해제 | 기존 ID를 비활성화한다. 앱은 추가 실행을 거절하고 자격 증명 조회도 실패시킨다. 재연결 시 새 ID를 쓴다. |

현재 Grant 조회에는 URL과 소유자 ID가 따로 들어가지 않는다. 같은 이메일을 여러 워크스페이스에서 쓰더라도 같은 연결로 취급하지 않는다. 계정이 없는 고정 공개 서버에서 동의를 기억하려면 서버 간에 키를 분리한다.

`CredentialRequest`에는 Agent·요청자·사용 목적·인증 거절 여부가 들어간다. 앱은 **설정을 읽은 연결 ID를 콜백에 고정**한다. 요청자가 여러 연결을 보유해도 목록 조회, 도구 호출, 401 이후 갱신은 모두 같은 연결을 쓴다.

```rust
// 앱의 DB 조회와 토큰 저장소를 사용한 조립 예시
let config: McpToolsetConfig = db.authorized_connection(&user, "notion").await?;
let connection_id = config.account.clone().ok_or(AppError::MissingConnection)?;
let notion = McpToolset::from_config(config)
    .credentials(move |request| {
        let tokens = tokens.clone();
        let id = connection_id.clone();
        async move { tokens.fetch(id, request).await }
    })
    .build()?;
```

연결이 필수인 앱에서 자격 증명을 얻을 수 없으면 콜백이 오류를 반환한다. 이때 `TOOLSET_UNAVAILABLE`로 처리하므로 오류 문구에 비밀을 넣지 않는다. `Ok(None)`은 인증 없이 전송해도 되는 서버에만 쓴다. HTTP 401은 같은 연결에서 한 번만 갱신한다. 갱신 후에도 인증이 거절되거나 HTTP 403이면 `TOOLSET_UNAUTHORIZED`로 처리한다. 사용자 승인으로 외부 서비스의 권한이 늘어나지 않는다. [MCP 토큰 처리](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization#token-handling)

### 앱 DB에 저장하는 설정 {#mcp-config}

`stonetread-mcp`의 `McpToolsetConfig`는 함수와 자격 증명을 제외한 빌더 설정을 담는다. `ToolsetPolicy`만 별도로 저장할 수도 있다.

```json
{
  "name": "notion",
  "url": "https://mcp.example.com/mcp",
  "account": "mcp:v1:conn_87",
  "account_owner": { "id": "user:jiyoung" },
  "tools": ["search", "fetch", "create_page", "update_page", "delete_workspace"],
  "idempotent": ["search", "fetch"],
  "policy": {
    "default": "ask",
    "open": ["search", "fetch"],
    "approval": [
      {
        "tools": ["create_page", "update_page"],
        "remember": { "key": "notion.write.v1:{project}" }
      }
    ],
    "deny": [
      { "tools": ["delete_workspace"], "reason": "워크스페이스 삭제는 지원하지 않습니다" }
    ],
    "trust_read_only_hint": false
  },
  "timeout": 30000
}
```

| 필드 | 기본값과 검사 |
| --- | --- |
| `name`, `url` | 필수. 기존 Toolset 이름 규칙과 HTTP(S) 주소 형식을 검사한다. 주소에 포함된 사용자 이름과 비밀번호는 거절한다. 앱은 허용하는 서버·네트워크·전송 방식을 제한한다. |
| `account`, `account_owner` | 기본은 둘 다 없음. 계정을 지정하면 1~255자이며 공백뿐인 값과 로컬 전용 `local:v1:` 접두사를 거절한다. 소유자 비교는 ID 기준이다. |
| `tools` | 생략하면 서버 목록 앞 64개, 빈 배열이면 0개, 지정하면 목록과의 교집합이다. |
| `idempotent` | 기본은 빈 목록이다. 앱이 결과 불명 시 재실행해도 된다고 정한 도구만 지정한다. |
| `policy` | 생략하고 gate도 없으면 매번 승인이다. 명시적으로 `ask`를 준 경우에도 `gate`를 함께 지정할 수 없다. |
| `timeout` | 기본 30,000ms. 자격 증명 조회, 연결 시작, 목록 한 페이지, 도구 호출 하나에 각각 적용한다. 0은 거절한다. |
| `headers`, `client_info` | 기본은 빈 헤더와 `["mcp-client", "0"]`이다. 금지 헤더, 설정에서 대소문자만 다른 중복 헤더와 빈 클라이언트 이름을 거절한다. |

### 설정을 검증하고 적용하는 시점 {#policy-as-data}

- `McpToolsetConfig::validate()`는 연결 없이 설정을 검사한다. `McpToolset::from_config(config)`는 빌더를 반환한다. `build()`가 같은 검사를 수행하고, 자격 증명 함수에 계정이 있는지도 확인한다. Python `McpToolset.from_config(data, credentials=f)`는 JSON으로 표현 가능한 dict를 Rust에 넘긴다.
- 선언과 설정의 알 수 없는 필드·잘못된 값은 거절한다. 이름 오타나 잘못된 정책을 기본 허용으로 바꾸지 않는다. JSON의 `default`는 `"ask"`, `{"ask_with": {"message": "실행할까요?"}}` 또는 `{"closed": "사유"}`다. `remember`는 `key` 또는 `by_name: true` 중 하나를 갖고 `upto`, `any_requester`, `expires_in`을 선택적으로 갖는다. 승인 객체의 바깥 `expires_in`은 질문 기한이다.
- 앱은 인증한 값에서 `account`와 `account_owner`를 채운다. 정책·노출 도구·힌트 신뢰·재실행 목록의 수정 권한을 따로 검사한다. 헤더 이름 검사만으로 비밀을 판별할 수 없으므로 앱은 공개 설정용 헤더만 허용한다. URL과 설정·스냅샷·로그에 토큰을 넣지 않는다.
- 연결과 목록 캐시는 기존 공유 조건을 유지한다. 여러 계정이 공개 목록을 공유해도 각 호출에 해당 연결의 정책과 자격 증명을 적용한다.

| 실행 경로 | 적용할 규칙 |
| --- | --- |
| 새 run | AgentResolver가 새 설정을 읽는다. 목록·계정·소유자 ID·목록의 `stale` 여부와 선언된 정책 지문을 `ToolsetSnapshot`에 기록한다. |
| 같은 run의 워커 인계 | 저장한 목록과 현재 구현을 연결하기 전에 계정·소유자와 선언 지문을 대조한다. 달라진 Toolset은 모델에 다시 노출하지 않고 이미 대기 중인 호출도 실행하지 않는다. 다른 Toolset은 유지한다. |
| 답변 후 새 run 또는 재시도 | 원래 호출의 도구 존재·스키마·Skill 연결·대상·현재 정책과 승인 조건을 대조한다. 다른 도구의 규칙 변경만으로 이 호출을 무효화하지 않는다. |

인계받은 호출을 재시도하려면 인계 검사와 재시도 검사를 순서대로 모두 통과해야 한다.

정책 지문은 버전, 검증한 기본·이름·힌트 규칙, `tools`와 `idempotent`, 사용자 gate 사용 여부를 정해진 순서로 직렬화한 SHA-256이다. 이름 목록은 정렬하고 `tools` 생략과 빈 배열을 구분한다. 토큰과 사용자 함수 본문은 포함하지 않는다. 함수가 참조하는 앱 권한은 실행 때 다시 확인한다.

목록을 얻을 수 없으면 `TOOLSET_UNAVAILABLE`, 도구·스키마 변경이나 인계 시 선언 지문 불일치는 `TOOLSET_TOOL_CHANGED`, 계정·소유자 변경은 `TOOLSET_ACCOUNT_CHANGED`로 처리한다. 이미 외부에 보낸 호출의 결과를 알 수 없으면 `unknown`을 유지한다.

## 3. 정책 목록과 엄격 모드 {#visibility}

### 선언한 정책 조회하기

`Agent::permissions()`와 Python `agent.permissions()`는 Agent 구성 시점의 정책을 `PermissionInfo` 목록으로 반환한다. `inherited`는 그룹 기본값의 상속 여부, `trust_read_only_hint`는 원격 기본 규칙에서 읽기 힌트를 신뢰하는지 나타낸다. 서버에 접속하거나 사용자 gate를 실행하지 않는다. 관리 화면은 여기서 찾은 후보와 동의 기록을 구분해 보여 준다.

| 필드 | 의미 |
| --- | --- |
| `name` | 모델이 보는 공개명. 원격 기본 규칙은 `notion__*`, Skill은 Skill 이름이다. |
| `source` | 로컬 Tool, 그룹, Toolset, Skill 중 하나와 소속 이름. 그룹 기본값을 상속했는지 표시한다. |
| `mode` | `Open`, `Approval`, `Deny`, `Custom`, `Undeclared` 중 하나다. |
| `remember` | 선언한 키 또는 템플릿, 상한, 대상 요청자와 유효기간. 이름 기반이면 최종 공개명을 쓴다. |

- 원격은 이름별 규칙, 힌트 신뢰 여부와 기본 규칙을 반환한다. 런타임에 발견할 원격 도구를 미리 열거하지 않는다. 선언을 제공할 수 없는 자체 Toolset과 사용자 gate는 `Custom`이다. gate와 승인을 함께 둔 경우 승인 선언은 gate가 `Open`을 반환할 때만 적용된다고 표시한다.
- `remember.matches_key(key)`는 생성 때와 같은 문법으로 **관련 후보**를 찾는다. 예를 들어 `notion.write.v1:team7`은 작성과 수정에 모두 해당한다. 어느 도구가 동의를 만들었는지 키만으로 단정하지 않는다.
- 실제 허용 여부는 현재 사용자와 호출을 기준으로 실행 때 판단한다. 설정 화면은 Agent·대상·요청자·범위와 만료·철회 상태를 표시하고 앱이 허용한 기록만 조회한다.

### 엄격 모드 {#strict}

`Runtime::builder().require_declared_permissions()` 또는 Python `Runtime(..., require_declared_permissions=True)`로 켠다. 기본은 꺼짐이다.

| 검사할 상황 | 미선언 로컬 Tool이 있을 때 |
| --- | --- |
| 고정 Agent 등록 | `Runtime::build()`가 `INVALID_ARGUMENT`로 실패한다. |
| 동적 Agent 구성 | 모델을 호출하기 전에 run이 `AGENT_SETUP_FAILED`로 끝난다. |
| 워커 인계 | 저장된 스냅샷에 속하는 도구만 검사한다. 새로 추가한 도구 때문에 이전 run을 막지 않는다. |

명시한 `open`, `approval`, 사용자 `gate`와 상속한 그룹 승인을 인정한다. Skill 전용 로컬 도구도 검사한다. 클라이언트 도구·내장 도구와 별도 정책을 갖는 원격 Toolset은 대상에서 제외한다. Runtime gate가 있더라도 누락한 로컬 선언은 `Undeclared`다.

## 4. Skill 사용 승인 {#skill-approval}

앱이 외부 Skill을 등록할 때 모델이 본문과 첨부 자료를 읽기 전에 승인을 요구할 수 있다. 이름과 설명은 모델이 읽을 Skill을 고르는 데 쓰이므로 앱이 등록 전에 검토한다.

```rust
let refund = Skill::from_dir("skills/refund-policy")?
    .approval(Approval::new().remember_by_name().upto(Remember::Always))
    .pin_content();
```

```python
refund = Skill(
    "refund-policy", "환불 기준 확인", body,
    approval=Approval(remember=True, upto="always"),
    pin_content=True,
)
```

| 진입 경로 | 승인과 노출 규칙 |
| --- | --- |
| 모델이 `read_skill` 호출 | Skill 선언과 Runtime gate를 함께 평가한다. 이름과 설명 첫 문단이 기본 질문이다. 거절하면 이유만 전달하고 본문과 첨부를 반환하지 않는다. |
| 앱이 run에서 직접 선택 | 앱이 선택 권한을 확인한 경우 첫 요청부터 사용한다. 클라이언트가 보낸 목록을 그대로 선택하지 않는다. |
| `preload` | `approval`과 함께 쓰면 `Agent::build()`가 실패한다. |
| `read_skill_file` | Skill에 승인 선언이 있거나 Runtime gate가 등록된 경우 해당 실행에서 활성화된 버전의 파일만 읽는다. 그 전에는 `read_skill`을 먼저 호출하라는 도구 오류를 준다. 파일 자체로 질문을 열지 않는다. |
| 자식 run | 부모의 활성화를 물려받지 않는다. 승인이 필요하면 유효한 Grant로만 읽을 수 있다. |

Runtime gate도 `read_skill`에 승인을 요구할 수 있다. 입력 질문은 받지 않는다. `read_skill`은 `name`만, `read_skill_file`은 `name`과 `path`만 받는다. 두 도구 모두 모든 필드를 필수로 지정하고 추가 필드를 금지해 Responses의 엄격한 도구 스키마를 지원한다. 엔진은 정책 평가 전에 인자를 검증하고 대상 Skill을 찾는다. `read_skill_file`에 Runtime gate가 추가 승인·입력을 요구하면 기존처럼 거절한다. 읽기 성공을 저장한 뒤 **다음 모델 요청부터** 전용 도구와 첨부를 열어 준다. 모델이 같은 응답에서 미리 호출한 도구는 실행하지 않는다. 활성화된 Skill도 연결 도구의 승인 조건을 바꾸지 않는다. `SKILL.md`의 머리말은 승인 정책을 설정할 수 없다.

### 승인을 어느 버전까지 적용하는가

| 구분 | 기준 |
| --- | --- |
| 새 호출에서 동의 재사용 | `remember_by_name()`의 키는 `skill.{name}`이다. `pin_content()`를 켜면 키 뒤에 `:`와 내용 SHA-256의 앞 32자리 16진수를 붙인다. 본문 또는 첨부 경로·내용이 바뀌면 새 키로 묻는다. |
| 대기 중인 승인과 활성화 | `pin_content()`와 관계없이 원래 Skill의 전체 내용 지문, 설명, 연결 도구와 실행 대상을 대조한다. 일치하지 않으면 기존 승인으로 새 내용을 반환하지 않는다. 새 호출에서 현재 정책을 평가한다. |
| 지연 로더 | 승인을 선언하면 앱이 불변 개정 ID를 Rust `.revision(id)` 또는 Python `revision=`으로 지정하고 로더가 그 버전을 읽는다. 누락하거나 `pin_content()`를 쓰면 빌드에서 거절한다. 개정별 동의를 원하면 키에도 개정 ID를 포함한다. |

지연 로더에 Runtime gate만 승인을 요구할 때도 개정 ID가 없으면 Grant를 조회하거나 질문을 열기 전에 거절한다.

`pin_content()`에는 기억 키가 필요하다. 완성된 고정 키가 128자를 넘으면 빌드에서 거절한다. Skill에는 도구 인자 템플릿을 사용하지 않는다. 지연 로더의 개정 ID는 질문을 열기 전 스냅샷에 저장하고, 첫 읽기에 성공하면 결과를 자르기 전의 전체 지문도 저장한다. 활성화된 지연 Skill을 Runtime이 다시 승인받을 때는 앞서 확인한 본문 지문도 승인 지문 계산에 넣는다. 같은 개정 ID로 다른 내용이 반환돼도 기존 답을 재사용하지 않는다.

승인 대상 Skill은 연결한 도구가 없어도 활성화 시점과 버전을 복원할 수 있어야 한다. 앱 선택은 시작 스냅샷에 기록하고, 실행 중 활성화는 결과를 저장한 run에서 성공한 읽기 호출과 결과 순번을 대조해 복원한다. 승인 질문을 만든 run과 결과를 기록한 run은 다를 수 있다. `SkillSnapshot`에 승인 선언의 유무와 조건 지문을 함께 남긴다. 인계나 답변 후 이어지는 run에서 선언이 추가·변경되거나 버전을 확인할 수 없으면 해당 활성화를 이어받지 않는다. 같은 버전의 유효한 활성화에는 Skill 자체의 질문을 반복하지 않는다. 현재 Runtime gate는 계속 검사한다. 승인 대상에 대한 이 검증은 `read_skill_file`에서도 파일 내용을 반환하기 전에 적용한다.

## 5. 책임 범위 {#responsibility}

| 경계 | 프레임워크 | 앱 |
| --- | --- | --- |
| 신원과 접근 | 식별자 형식 검사와 ID 비교 | 로그인, 세션, 테넌트 격리, 대화 조회·구독·실행·취소 권한, `requested_by`와 `by`의 진위 |
| 도구 실행 | 입력 검증, 선언 평가, 정책 조합, 실행 직전 재검사 | 역할·조직·요금제와 업무 조건을 Runtime gate에서 확인 |
| 질문 응답 | 기본 응답 권한, 제안 상한, 만료, 첫 답의 원자적 저장 | 대리 승인 규칙과 승인 화면, `may_answer`에서 필요한 응답자 검사 |
| 사용자 동의 | 생성·조회·매칭·만료·철회와 실행 기록 | 키 설계와 교체, 동의 조회·사전 등록·철회에 대한 접근 제어 |
| MCP | 설정 형식, 계정 대조, 승인 재개, 자격 증명 콜백 호출 | 서버 허용 목록, 계정 연결·해제, 소유권, 토큰 발급·저장·갱신 |
| Skill | 읽기 승인, 버전 대조와 활성화 복원 | 출처 및 설명 검토, 선택 권한, 지연 로더의 버전 보장 |

**기본 응답자**는 실행을 허용하는 질문에 계정 소유자가 있으면 그 사람, 없으면 요청자다. 둘 다 없으면 기본 규칙으로 승인할 수 없다. `may_answer`를 등록하면 **기본 규칙을 대체한다.** 조직 조건만 확인하는 콜백이 소유자 검사를 빠뜨리지 않게 한다. [기존 응답 권한](permissions.md#누가-답할-수-있는가-q4)

실행 기록의 `requested_by`는 원래 요청자이고 `approved_by`는 이번 승인자 또는 재사용한 동의의 승인자다. 즉시 허용이면 승인자는 없다. `account`는 실행 대상을 가리킨다. 앱은 승인자와 실제 실행 계정을 구분해 표시한다. `revoke_grant`의 `by`는 철회자 기록에 쓰이므로 앱이 호출 권한을 먼저 확인한다.

## 6. 구현 단계 {#phases}

네 단계는 앞 단계의 결과를 이어받는다. 현재 동작은 [Permission 설계](permissions.md), [공개 API](api.md)와 컴포넌트 문서에서 확인할 수 있다. 아래 경로는 `crates/` 기준이다.

### 1단계. Approval과 도구 선언 {#phase-1}

**상태 · 구현됨** · [동작 규칙](#approval)

| 바꿀 곳 | 작업 |
| --- | --- |
| `stonetread-core/src/gate.rs`, `tool.rs`, `tool/group.rs`, `agent.rs` | `Approval`, 키 생성·검사, `RememberOffer.upto`와 `allows`, `PermissionDecision::upto`, 명시·상속 구분과 `check_for_attempt` 평가 |
| `stonetread-core/src/store.rs`, `stonetread-store/src/rules.rs`, `stonetread-engine/src/questions.rs` | Store A4, `judge_answer`와 `check_remember`가 제안 상한을 확인 |
| `stonetread-macros/src/expand.rs`, `expand/toolset.rs`, `stonetread/src/lib.rs` | 매크로 옵션, 그룹 기본값, Rust 공개 타입과 prelude |
| `stonetread-agui/src/wire.rs`, `snapshot.rs`, `stonetread-py` | AG-UI 제안, Python `Approval`·데코레이터·저수준 API·질문 변환 |

**확인할 동작**

- `tool_macro`, `toolset_macro`, `tool_arguments`에서 잘못된 옵션과 인자 이름, 공개·비공개 기본값, 타입별 키, 불법 문자·길이 초과, 그룹 상속과 멤버 우선순위를 검증한다.
- `loop_gates`, `loop_grants`에서 같은 대화 재사용, 다른 대화 재질문, 독립 실행 격리, 요청자 없는 호출과 서로 다른 두 제안을 확인한다. `always`를 쓰는 기존 테스트와 예제에는 상한을 명시한다.
- `answers`와 Store 공통 `input`·`grants`·`standalone`에서 직접 답변과 `receive`, 범위 초과 시 전체 미기록, 허용한 `always`의 저장, 만료 및 동시 응답을 검증한다.
- `loop_recheck`와 `loop_unknown`에서 승인 대기 중 키·상한 변경과 재실행을 확인한다. [정책 축소 표](#narrowing)의 두 경우는 원래 호출, 저장된 Grant, 다음 대화까지 각각 검증한다.
- AG-UI의 최초 interrupt·재접속·스냅샷에서 동일한 선택지를 확인한다. Python `test_tool_authorization.py`와 `test_tool_decorator.py`에서 제안 상한과 비공개 기본값 처리를 검증한다. [지문 검증 기준](#invariants)을 적용한다.
- [Permission](../components/permissions.mdx), [Tool](../components/tools.mdx), [AG-UI 출력](output.md), [저장 규칙](storage.md)과 양쪽 SDK 예제를 갱신한다.

### 2단계. Toolset 정책과 MCP 연결 {#phase-2}

**상태 · 구현됨** · [동작 규칙](#toolset-policy)

| 바꿀 곳 | 작업 |
| --- | --- |
| `stonetread-core/src/toolset.rs`, `agent.rs` | 인자를 받는 gate와 `Arc` 위임, `ToolsetPolicy` 평가, `ToolsetSnapshot`의 소유자·정책 지문·목록 상태 |
| `stonetread-mcp/src/toolset.rs`, `stonetread/src/testing/toolset.rs`, `stonetread-engine/tests/support/toolset.rs` | 연결 설정과 검증, `policy` 빌더, 테스트용 구현 |
| `stonetread-engine/src/assemble.rs`, `assemble/prepare.rs`, `tools/authorization.rs`, `tools/step.rs`, `recheck.rs` | 검증된 인자 전달, 인계 시 대상 대조, 호출별 재검사 |
| `stonetread-py/src/toolset.rs`와 관련 콜백 | `gate(tool, arguments, ctx)`, `policy=`, `McpToolset.from_config` |

**확인할 동작**

- 이름·힌트·기본 규칙 순서, 멤버별 키, 중복·목록 밖 이름·gate 동시 지정 오류, 누락 경고, 오래된 목록에서 힌트 무시를 검증한다.
- 정책 및 연결 설정의 JSON 왕복, 직접 빌더와 설정에서 만든 도구의 목록·질문·호출 일치, `validate`와 `build`의 공통 오류, 계정 없는 자격 증명 함수 거절을 확인한다.
- `listing`, `failures`, `engine_failures`, `test_mcp_credentials.py`에서 같은 연결의 토큰 갱신, 다른 연결로의 동의 격리, 연결 해제, 401·403 및 Python의 동일한 검사를 확인한다.
- `loop_takeovers`, `loop_recheck`에서 새 run·인계·승인 재개를 구분한다. 계정과 소유자 변경, 정책 완화, 대기 중인 호출, 관련 없는 도구의 변경을 각각 검증한다.
- [MCP](../components/mcp.mdx)와 [Skill·Toolset 설계](skills-and-toolsets.md)에 연결 ID와 토큰 조회 예제를 반영한다.

### 3단계. 정책 목록과 엄격 모드 {#phase-3}

**상태 · 구현됨** · [동작 규칙](#visibility)

- `stonetread-core/src/agent.rs`와 `toolset.rs`에 정책 조회와 `Arc` 위임을 추가한다. `stonetread/src/builder.rs`와 `stonetread-engine/src/assemble.rs`에서 `check_tool_data`와 같은 시점에 선언 누락을 확인한다. Python도 같은 조회와 설정을 제공한다.
- 로컬·그룹·원격·사용자 gate의 분류, 공유 키의 후보 전체, 템플릿 역매칭, 고정·동적 Agent의 오류, 인계 시 스냅샷에 없는 새 도구 제외를 검증한다. [Agent](../components/agents.mdx)에 엄격 모드와 목록의 한계를 설명한다.

### 4단계. Skill 읽기 승인 {#phase-4}

**상태 · 구현됨** · [동작 규칙](#skill-approval)

- `stonetread-core/src/skill.rs`와 `agent.rs`에 승인·내용 고정·개정 ID와 목록 표시를 추가한다. 엔진의 `tools.rs`, `tools/step.rs`, `tools/authorization.rs`, `skills.rs`, `assemble.rs`, `assemble/prepare.rs`, `tools/execution.rs`와 `recheck.rs`에서 읽기 승인, 파일 접근, 활성화 복원과 버전을 확인한다. Python Skill에도 같은 설정을 제공한다.
- `loop_skills`, `loop_takeovers`, `subagents`, `test_skill_toolset.py`에서 직접 선택·미리 싣기·모델 읽기, 거절 시 내용 미반환, 다음 단계의 도구 노출, 승인 전 파일 읽기 거절, 도구 없는 Skill, 자식 실행을 검증한다.
- 다른 run의 동의 재사용, `pin_content`에 따른 재질문, 대기·인계 중 승인 선언·본문·첨부·개정 변경, Runtime gate만 요구한 승인, 동일 버전의 활성화 복원을 구분한다. [Skill](../components/skills.mdx)과 [Skill·Toolset 설계](skills-and-toolsets.md)를 갱신한다.

### 단계별 검증 {#verification}

저장소 루트의 `docs/development/testing.md`를 따른다. 변경한 공개 사용법은 `examples/handbook`의 Rust·Python 예제로 실행한다. Python 공개 API 변경 시 `_native.pyi`, `tests/parity.toml`, `tests/test_stubs.py`를 함께 수정한다.

| 범위 | 실행할 명령 |
| --- | --- |
| 모든 구현 단계 | `./scripts/check fast`, `./scripts/check engine`과 변경한 SDK 통합 테스트 |
| 승인·질문 저장·인계 | worktree별 프로젝트명과 포트를 갖는 전용 MySQL에서 `./scripts/check engine`, `./scripts/check store` |
| Python 공개 API | `./scripts/check python` |
| AG-UI 전달 | `./scripts/check agui` |
| 문서와 내부 링크 | `pnpm -C docs build` |

통과·실패·`ignored`·`SKIPPED` 수와 미실행 범위를 구분해 기록한다.

## 7. 보존할 동작 {#invariants}

- 도구 입력을 검증한 뒤 정책을 평가한다. 정책 오류·패닉·시간 초과와 명시적 거절은 실행을 차단한다. 현재 정책이 거절하면 Grant를 조회하지 않는다.
- 승인은 저장된 호출 하나에 묶인다. 호출 ID, 질문 종류·문구·응답 스키마·정책 만료·기억 조건(`upto` 포함)을 재검사한다. 승인 후 즉시 허용으로 바뀌어도 예전 승인으로 실행하지 않는다.
- Rust와 Python은 동일한 입력 조건에서 같은 질문과 기억 제안을 만든다. **최종 승인 지문은 호출 ID·검증 인자 지문·판정값이 모두 같을 때 비교한다.** 일반 Rust 도구는 인자 지문 자리에 `null`을, Python 어댑터는 검증된 인자의 해시를 넣는다. `adapter_digest_remains_compatible_with_stored_python_questions`를 유지한다.
- 기존 `st_grants` 스키마와 매칭·선택 순서를 유지한다. 현재 실행 범위에 한정한 동의를 우선하고, 같은 범위에서는 특정 요청자에 대한 동의를 우선한다. 이미 열린 질문은 새 Grant가 생겨도 직접 답해야 한다. 만료·철회한 동의는 쓸 수 없다. 실행 시작 직전 Store가 동의를 다시 확인한다. 재시도에는 원래 승인자와 현재 유효한 Grant ID도 대조한다.
- 요청자 없는 run에는 기억을 제안하지 않는다. 기존 동의는 모든 요청자에게 적용되는 경우에만 쓸 수 있다. 입력·재실행 질문에는 기억을 허용하지 않는다.
- 자식은 사람에게 질문을 열지 않는다. `delegate_task`는 자식 Agent 키·원 요청자·부모 실행 범위로 동의를 찾는다. 부모 위임 정보가 없는 팀 작업은 자체 실행 범위를 쓴다. 필요한 승인이 없으면 그 호출을 거절한다.
- 기존 [승인과 재검사](permissions.md), [실행과 인계](runtime.md), `docs/development/invariants.md`의 저장 순서를 따른다. 언어별로 별도 판정 로직이나 이전 API를 위한 별칭·변환 계층을 추가하지 않는다.

## 8. 범위 밖 {#out-of-scope}

| 후속 과제 | 현재 구현의 경계 |
| --- | --- |
| 계정 연결·재인증 질문 | 앱이 로그인·연결 화면과 토큰을 관리한다. 연결을 기다렸다가 동일 호출을 재개하는 흐름은 별도 설계한다. |
| 거부 기억 | 이번 호출의 거절만 기록한다. 이후 호출을 자동으로 거절하는 사용자 규칙은 추가하지 않는다. |
| 위험 등급과 조직 정책 저장 | 읽기·쓰기·파괴 등급, 역할·요금제·조직 정책 DB는 이번 범위에서 제공하지 않는다. |
| 동의 자동 마이그레이션 | 상한 변경으로 기존 Grant를 일괄 변환·삭제하지 않는다. [정책 축소 절차](#narrowing)를 따른다. |

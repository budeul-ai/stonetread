# 선언형 Permission 정책 (설계안)

**상태: 설계안, 미구현.** 기준 커밋은 `60ef766`이다. 지금 동작하는 규칙은 [Permission 설계](permissions.md)에 있다. 이 문서의 새 타입·메서드·매크로 옵션 이름은 제안이다. 구현하면서 이름을 바꾸면 이 문서도 함께 고친다.

## 한눈에

도구 작성자가 "이번만 / 이 대화에서 / 항상 허용"을 **선언만으로** 켤 수 있게 한다. 지금은 기억할 수 있는 승인을 내려면 gate 함수를 직접 써서 `PermissionDecision::approval(..).remember(key)`를 반환해야 한다.

엔진의 판정 규칙은 바꾸지 않는다. 선언은 모두 기존 `PermissionDecision`으로 바뀌어 같은 경로를 지난다.

| 층 | 누가 정하나 | 어디에 있나 | 바뀌는 시점 |
| --- | --- | --- | --- |
| 1. 코드 선언 | 도구 작성자 | 매크로, 빌더, `ToolsetPolicy` | 배포 |
| 2. 앱 정책 | 운영자, 관리자 | 앱 DB와 Runtime의 `gate` | 런타임 |
| 3. 사용자 동의 | 최종 사용자 | 프레임워크의 `st_grants` | 질문에 답할 때 |

1과 2 중 더 엄한 쪽이 이긴다. 그 결과가 기억 키를 제안한 승인일 때만 3을 조회한다. 이 순서는 지금과 같다. 이 설계는 1층을 선언으로 쓸 수 있게 하고, 사용자가 답으로 만들 수 있는 동의의 범위를 1층이 정하게 한다.

| 하려는 일 | 지금 | 이 설계 |
| --- | --- | --- |
| Tool에 기억 가능한 승인 | gate 함수 작성 | `#[tool(approval(remember = "export.team"))]` |
| "이 대화까지만" 제안 | 불가. `may_answer`가 "항상" 답을 뒤에서 거절 | `upto`로 선언하고 화면에도 전달 |
| 인자별 동의 | gate 함수에서 키 문자열 조립 | `remember = "github.push:{repo}"` |
| 로컬 그룹의 기본 정책 | 메서드마다 반복 | `#[toolset(.., approval(..))]` |
| MCP 도구별 정책 | 이름으로 분기하는 closure. 인자를 못 봄 | `ToolsetPolicy` 데이터. gate가 인자를 받음 |
| 사용자별 MCP 연결 | 앱이 정한 구조체를 빌더 호출로 옮김 | `McpToolsetConfig`를 저장하고 `McpToolset::from_config` |
| Agent의 정책 목록 | 볼 수 없음 | `Agent::permissions()` |
| 선언 누락 방지 | 없음 | `require_declared_permissions()` |
| Skill 사용 승인 | 불가 | `Skill`의 `approval(..)` |

## 결정한 값 {#decisions}

아래 넷은 권장안으로 적었다. 다르게 정하면 이 절과 해당 절만 고친다.

1. **기억 제안의 기본 범위는 `thread`다.** `always`는 `upto`로 명시해야 열린다. 저수준 `PermissionDecision::remember(key)`에도 같은 기본값을 적용한다.
2. **Skill 승인은 선택 기능이다.** 기본 키는 `skill.{name}`이고 내용 변경 시 재승인은 `pin_content()`로 켠다.
3. **로컬 Tool의 기본값은 허용으로 둔다.** 선언을 강제하려는 앱은 엄격 모드를 켠다.
4. **"연결 필요" 질문과 거부 기억은 이번 범위 밖이다.** [범위 밖](#out-of-scope)에 방향만 적는다.

## 1. `Approval`: 승인 정책 값 {#approval}

### 값과 빌더

`Approval`은 "이 호출은 사람이 먼저 승인한다"를 나타내는 값이다. `stonetread-core`에 두고 직렬화할 수 있게 한다. Python과 앱 DB가 같은 값을 쓴다.

```rust
// 제안 API
Approval::new()                              // 매번 묻고 기억을 제안하지 않는다
    .message("팀 업무 목록을 공유할까요?")       // 생략하면 지금의 자동 문구
    .remember("export.team")                 // 이 키로 기억을 제안한다
    .upto(Remember::Always)                  // 기본은 Remember::Thread
    .any_requester()
    .remember_expires_in(Duration::from_hours(24 * 30))
    .expires_in(Duration::from_mins(10));    // 질문이 열려 있는 시간

Approval::new().remember_by_name();             // 키는 도구의 공개 이름
```

- `remember(key)`와 `remember_by_name()`은 둘 중 하나다. 둘 다 부르면 나중 것을 쓴다.
- `message`를 생략하면 지금 `#[tool(approval)]`이 만드는 문구를 쓴다. 설명의 첫 문단과 인자 값을 200자로 자른 것이다.
- 평가 결과는 `PermissionDecision::Approval(Ask)`다. 엔진의 조합, 지문, 재검사는 그대로 적용된다.

### 기억 키 {#remember-key}

| 선언 | 키 | 동의가 묶는 범위 |
| --- | --- | --- |
| `remember("export.team")` | `export.team` | 같은 키를 쓰는 모든 도구 |
| `remember_by_name()` | 도구의 공개 이름. 예: `export_list`, `issues__close`, `notion__create_page` | 그 도구 하나 |
| `remember("github.push:{repo}")` | 호출마다 인자 값을 넣어 만든다. 예: `github.push:acme/site` | 그 인자 값 하나 |

`{name}`은 검증을 마치고 기본값을 적용한 인자의 최상위 속성이다. 인자 값은 모델이 쓰므로 아래 규칙으로 키가 서로 섞이지 않게 한다.

- 값은 문자열, 정수, 불리언만 쓴다.
- 문자열 값은 `A-Z a-z 0-9 . _ / -`로만 이루어지고 한 글자 이상이어야 한다.
- 자리표시자 둘 사이에는 값에 올 수 없는 문자가 있어야 한다. 예: `{org}:{repo}`. `{org}{repo}`와 `{org}/{repo}`는 빌드 오류다.
- 완성된 키는 `check_grant_key`를 통과해야 한다.

호출 시점에 값이 없거나 규칙에 어긋나면 **질문은 열고 기억 제안만 뺀다.** 거절하지 않는다. 한글 저장소 이름 때문에 호출이 막히면 안 되고, 매번 묻는 쪽이 더 엄한 방향이기 때문이다.

자리표시자가 입력 스키마의 최상위 속성이 아니면 빌드에서 실패한다. 이름 인자를 쓰는 `#[tool]`은 컴파일 오류, `Input<T>`와 빌더로 만든 Tool은 `Agent::build()`의 `INVALID_ARGUMENT`다. Toolset 도구는 스키마를 빌드 시점에 모르므로 호출 시점 규칙만 적용한다.

### 제안 범위 `upto` {#upto}

`RememberOffer`에 `upto: Remember`를 더한다. 기본값은 `Remember::Thread`다.

| `upto` | 화면이 보여 줄 선택 | 받아들이는 답 |
| --- | --- | --- |
| `Thread` (기본) | 이번만, 이 대화에서 | `remember` 없음, `thread` |
| `Always` | 이번만, 이 대화에서, 항상 | `remember` 없음, `thread`, `always` |

- **답 검사.** `upto`가 `Thread`인 질문에 `always`로 답하면 `REMEMBER_NOT_OFFERED`다. 지금 `check_remember`가 "제안 없는 질문"을 거르는 자리에서 함께 본다.
- **화면 전달.** AG-UI interrupt의 `metadata.stonetread.remember`와 스냅샷의 질문에 `upto`를 싣는다. 화면은 이 값으로 버튼을 정한다.
- **gate 함수.** `PermissionDecision::approval(..).remember(key).upto(Remember::Always)`로 같은 값을 낸다.
- **직렬화.** `upto`가 기본값이면 쓰지 않는다. 기존 질문의 지문과 Python 지문 호환 테스트가 그대로 통과해야 한다.
- **두 정책이 함께 물을 때.** 지금처럼 두 제안이 완전히 같아야 기억을 제안한다. `upto`가 다르면 제안하지 않는다.
- **저장된 Grant의 매칭은 바꾸지 않는다.** `upto`는 사용자가 **답으로 만들 수 있는** 동의를 제한한다. 앱이 `Runtime::grant`로 넣는 사전 승인은 지금 `any_requester`가 그렇듯 제안과 무관하게 매칭된다. 정책을 좁힌 뒤 기존 동의를 무효화하려면 키를 바꾸거나 `revoke_grant`로 거둔다.

기본값이 바뀌므로 `always`로 답하는 기존 테스트와 예제의 gate에 `.upto(Remember::Always)`를 더한다. 기준 커밋에서 `Remember::Always`는 Rust 15개 파일 26곳, Python 2곳에 있다.

### Tool에 선언하기 {#tool-declaration}

```rust
// 제안 문법
#[tool(approval)]                                         // 지금과 같다: 매번 묻고 기억 없음
#[tool(approval(remember))]                               // 키는 도구 이름, thread까지
#[tool(approval(remember = "export.team", upto = "always"))]
#[tool(approval(
    remember = "github.push:{repo}",
    any_requester,
    remember_expires_in = "30d",
    expires_in = "10m",
))]
#[tool(open)]                                             // 허용을 명시한다
```

- 옵션 이름은 기존 빌더 이름과 같다: `remember`, `upto`, `any_requester`, `remember_expires_in`, `expires_in`, `message`.
- 기간은 정수와 단위 `s`, `m`, `h`, `d`로 쓴다. 매크로가 컴파일할 때 `Duration`으로 바꾼다.
- `open`은 `approval`, `gate`와 함께 쓸 수 없다. [엄격 모드](#strict)와 그룹 기본값을 덮는 데 쓴다.
- 빌더는 `Tool::approval_with(Approval)`과 `Tool::open()`이다. 매크로는 이 둘을 부른다.

```python
# 제안 문법
@tool(approval=True)                                              # 지금과 같다
@tool(approval=Approval(remember="export.team", upto="always"))
@tool(approval=Approval(remember=True))                           # 키는 도구 이름
@tool(open=True)
```

Python의 `Approval`은 Rust 값으로 바뀌어 같은 평가 코드를 지난다. 키 템플릿 검사와 범위 판단을 Python에 다시 구현하지 않는다.

### `gate`와 함께 쓸 때

규칙은 지금과 같다. gate 함수가 `Open`을 반환한 호출에만 `approval` 선언이 적용된다. gate 함수가 스스로 승인·입력·거절을 반환하면 그 결과를 쓴다.

### 로컬 그룹의 기본값 {#group-default}

```rust
// 제안 문법
#[toolset(name = "issues", description = "이슈 관리", target = target,
          approval(remember = "issues.write"))]
impl Issues {
    #[tool(open)]
    async fn list(&self, state: String) -> ToolResult<String> { .. }   // 바로 실행

    #[tool]
    async fn close(&self, number: u64) -> ToolResult<String> { .. }    // 그룹 기본값으로 승인

    #[tool(gate = reopen_gate)]
    async fn reopen(&self, number: u64) -> ToolResult<String> { .. }   // 자기 gate만 적용
}
```

멤버가 `open`, `approval`, `gate` 중 하나라도 선언하면 그룹 기본값을 적용하지 않는다. 빌더는 `ToolGroup::approval(Approval)`이다. 그룹에서 `remember`만 쓰면 키는 멤버마다 공개 이름(`issues__close`)이다.

## 2. Toolset 정책과 MCP 연결 설정 {#toolset-policy}

### gate가 인자를 받는다

`Toolset::gate`가 검증을 마친 인자를 받도록 시그니처를 바꾼다. 그래야 MCP 도구에도 `{repo}` 같은 인자별 키를 쓸 수 있다.

```rust
// 지금
fn gate(&self, tool: &ToolsetTool, cx: &ToolContext) -> PermissionDecision;
// 제안
fn gate(&self, tool: &ToolsetTool, arguments: &Value, cx: &ToolContext) -> PermissionDecision;
```

`McpToolset`과 `ScriptedToolset`의 `.gate(f)`, Python의 `gate=` 함수도 `(tool, arguments, cx)`를 받는다. 호환 계층은 두지 않는다.

### `ToolsetPolicy`

```rust
// 지금
.gate(|tool, _cx| match tool.name() {
    "search" | "fetch" => PermissionDecision::Open,
    _ => PermissionDecision::approval(format!("Run {} in Notion?", tool.name())).remember("notion.write"),
})

// 제안 API
.policy(ToolsetPolicy::ask()
    .open(["search", "fetch"])
    .approval(["create_page", "update_page"],
              Approval::new().remember("notion.write").upto(Remember::Always))
    .deny(["delete_workspace"], "삭제는 지원하지 않습니다"))
```

| 시작 | 규칙에 없는 도구 |
| --- | --- |
| `ToolsetPolicy::ask()` | 매번 승인, 기억 없음. 지금의 기본값과 같다. |
| `ToolsetPolicy::ask_with(approval)` | 이 `Approval`로 승인 |
| `ToolsetPolicy::closed(reason)` | 거절 |

| 규칙 | 뜻 |
| --- | --- |
| `.open(names)` | 바로 실행 |
| `.approval(names, approval)` | 이 `Approval`로 승인 |
| `.deny(names, reason)` | 거절 |
| `.trust_read_only_hint()` | 서버가 `readOnlyHint: true`로 표시한 도구를 바로 실행. 서버의 표시를 믿겠다는 앱의 선택이다. |

평가 순서는 이름 규칙, 힌트 규칙, 기본 규칙이다. 이름은 Toolset 접두사가 없는 원래 이름이다.

- 한 이름이 두 규칙에 있으면 `build()`가 실패한다.
- `.tools([..])`로 노출할 도구를 골랐으면 규칙의 이름이 그 안에 있어야 한다. 아니면 `build()`가 실패한다.
- `.tools`가 없으면 서버 목록을 읽은 뒤 목록에 없는 이름을 한 번 경고로 남긴다.
- `.policy`와 `.gate`를 함께 주면 `build()`가 실패한다. 함수로만 표현되는 판단은 `.gate` 하나로 쓰거나 Runtime의 `gate`에 둔다.

평가 함수는 `stonetread-core`에 하나만 둔다. `McpToolset`, `ScriptedToolset`, Python Toolset이 모두 그 함수를 부른다.

### 앱 DB에 저장하기 {#policy-as-data}

`ToolsetPolicy`는 직렬화할 수 있다. 앱은 테넌트별 정책을 자기 DB에 두고 `AgentResolver`에서 읽어 Toolset에 넣을 수 있다. 저장된 정책을 누가 고칠 수 있는지는 앱이 정한다. 프레임워크는 읽은 값을 위 규칙으로 검사한다.

```json
{
  "default": "ask",
  "open": ["search", "fetch"],
  "approval": [
    { "tools": ["create_page", "update_page"], "remember": { "key": "notion.write", "upto": "always" } }
  ],
  "deny": [{ "tools": ["delete_workspace"], "reason": "삭제는 지원하지 않습니다" }],
  "trust_read_only_hint": false
}
```

필드 이름은 Rust 빌더와 맞춘다. 구현에서 형태가 달라지면 이 예를 고친다. 정책뿐 아니라 연결 전체를 저장하려면 아래 `McpToolsetConfig`를 쓴다.

### MCP 연결 설정 `McpToolsetConfig` {#mcp-config}

사용자가 연결한 MCP 서버 목록은 앱 DB에 있는 데이터다. 지금은 앱마다 테이블 구조를 정하고 `AgentResolver`에서 빌더 호출로 잇는다. `McpToolsetConfig`는 빌더가 받는 설정 가운데 **함수가 아닌 것 전부**를 담는 직렬화 값이다. `stonetread-mcp`에 둔다.

매크로로 만들지 않는다. MCP 도구의 이름·설명·스키마는 서버가 주므로 소스 코드에서 뽑아낼 것이 없다. 실행 중에 정해지는 연결은 데이터로 선언한다.

```rust
// 지금: 앱이 정한 구조체를 빌더 호출로 옮긴다
let row = db.mcp_connection(user, "notion").await?;
let notion = McpToolset::http(&row.name, &row.url)
    .account(&row.account)
    .account_owner(Author::new(&row.owner))
    .tools(row.tools.clone())
    .credentials(move |request| tokens.fetch(request))
    .gate(/* 저장한 규칙을 해석하는 앱 코드 */)
    .build()?;

// 제안 API
let config: McpToolsetConfig = db.mcp_connection(user, "notion").await?;
let notion = McpToolset::from_config(config)
    .credentials(move |request| tokens.fetch(request))   // 토큰과 함수는 코드에 남는다
    .build()?;
```

| 필드 | 뜻 | 생략하면 |
| --- | --- | --- |
| `name` | 모델이 보는 접두사. 도구는 `{name}__{tool}`로 보인다. | 필수 |
| `url` | 서버 주소. http 또는 https | 필수 |
| `account` | 계정 이름표. 승인 질문과 Grant에 쓰인다. | 계정 없음 |
| `account_owner` | 이 계정의 호출을 승인할 사람 | 요청자가 승인 |
| `tools` | 노출할 도구의 원래 이름 | 서버 목록의 앞 64개. 빈 목록은 0개 |
| `idempotent` | 결과를 모를 때 한 번 다시 실행해도 되는 도구 | 없음 |
| `policy` | [`ToolsetPolicy`](#toolset-policy) | `ToolsetPolicy::ask()` |
| `timeout` | 자격 증명 함수, 연결 시작, 목록 한 페이지, 호출 하나의 시간 제한 | 30초 |
| `headers` | 고정 헤더. 비밀은 넣을 수 없다. | 없음 |
| `client_info` | 서버에 알리는 클라이언트 이름과 버전 | `mcp-client`, `0` |

담지 않는 것은 둘이다.

- **토큰.** 지금처럼 `.credentials(f)`로만 준다. 프레임워크가 토큰을 저장하지 않는다는 규칙을 유지한다. `headers`에 `Authorization`이나 쿠키를 넣으면 지금의 고정 헤더 검사로 `build()`가 실패한다.
- **gate 함수.** 필요하면 `from_config` 뒤에 `.gate(f)`를 붙인다. 설정에 `policy`가 있는데 `.gate(f)`도 주면 `build()`가 실패한다.

API는 셋이다.

- `McpToolset::from_config(config)`는 빌더를 돌려준다. 검사는 `build()`가 한다. 빌더로 직접 만든 Toolset과 같은 검사를 지나고 같은 오류를 낸다.
- `McpToolsetConfig::validate()`는 연결을 만들지 않고 형식만 검사한다. 설정 화면이 저장하기 전에 부른다. 이름 규칙, 주소 형식, 금지 헤더, 0인 시간 제한, 빈 클라이언트 이름, 정책 규칙을 본다. 자격 증명 함수에 계정 이름표가 필요하다는 검사는 함수를 붙인 뒤 `build()`에서 한다.
- Python은 `McpToolset.from_config(data, credentials=f)`다. `data`는 JSON으로 바꿀 수 있는 dict이고 해석과 검사는 Rust가 한다.

같은 설정으로 만든 Toolset은 빌더로 만든 것과 같다. 연결과 목록 캐시를 공유하는 조건(주소, 고정 헤더, 계정 이름표, 자격 증명 지문)도 그대로다.

**적용 시점.** 저장한 설정을 바꾸면 다음 run부터 적용된다. run은 시작할 때 도구 목록과 계정을 스냅샷에 고정한다. 승인을 기다리던 호출은 지금처럼 계정과 도구 정의를 다시 대조하고, 계정 이름표가 바뀌었으면 `TOOLSET_ACCOUNT_CHANGED`로 막는다.

**앱이 지킬 것.** 이 값은 사용자가 입력한 내용에서 만들어질 수 있다.

- 어떤 주소를 허용할지는 앱이 정한다. 프레임워크는 http(s) 형식만 본다. 사용자가 주소를 입력하는 앱은 내부망 주소를 저장하기 전에 걸러야 한다.
- `account`와 `account_owner`는 앱이 인증한 값으로 채운다. `account_owner`가 승인할 사람을 정하므로 사용자가 보낸 값을 그대로 저장하지 않는다.
- `policy`를 누가 고칠 수 있는지 앱이 정한다.

```json
{
  "name": "notion",
  "url": "https://mcp.example.com/mcp",
  "account": "jiyoung@example.com",
  "account_owner": { "id": "user:jiyoung" },
  "tools": ["search", "fetch", "create_page"],
  "idempotent": ["search", "fetch"],
  "policy": {
    "default": "ask",
    "open": ["search", "fetch"],
    "approval": [{ "tools": ["create_page"], "remember": { "key": "notion.write" } }]
  },
  "timeout": 30000
}
```

기간은 기존 값들처럼 밀리초 정수로 쓴다. 구현에서 형태가 달라지면 이 예를 고친다.

## 3. 정책 목록과 엄격 모드 {#visibility}

### `Agent::permissions()`

Agent에 선언된 정책을 목록으로 돌려준다. 설정 화면이 "항상 허용한 항목"을 키 문자열 대신 도구 이름으로 보여 주고, 테스트가 정책 누락을 잡는 데 쓴다.

| 필드 | 값 |
| --- | --- |
| `name` | 모델이 보는 공개 이름. Toolset의 기본 규칙은 `notion__*` |
| `source` | Tool, 그룹 이름, Toolset 이름, Skill 이름 |
| `mode` | `Open`, `Approval`, `Deny`, `Custom`, `Undeclared` |
| `remember` | 키 또는 키 템플릿, `upto`, `any_requester`, 유효 기간 |

- `Custom`은 gate 함수가 판단하는 도구다. 결과를 미리 알 수 없다.
- `Undeclared`는 아무 선언이 없는 로컬 Tool이다. 실행할 때는 허용으로 동작한다.
- `remember`에는 `Grant.key`가 이 항목에서 나온 키인지 확인하는 메서드를 둔다. 템플릿 키(`github.push:{repo}`)도 맞춰 볼 수 있어야 한다.
- 원격 Toolset의 실제 도구 목록은 run을 시작할 때 정해진다. 여기서는 선언된 규칙만 돌려준다.

### 엄격 모드 {#strict}

`Runtime::builder().require_declared_permissions()`를 켜면 `Undeclared` 도구가 있는 Agent를 실행하지 않는다.

- 고정 등록한 Agent는 `Runtime::build()`가 실패한다.
- `AgentResolver`가 돌려준 Agent는 run이 `AGENT_SETUP_FAILED`로 끝난다. Tool의 데이터 요구 사항을 확인하는 자리(`check_tool_data`)와 같은 시점이다.
- 선언으로 인정하는 것은 `open`, `approval`, `gate`다.
- Toolset은 기본값이 승인이므로 대상이 아니다. 클라이언트 도구와 내장 도구도 대상이 아니다.

## 4. Skill 사용 승인 {#skill-approval}

Skill은 모델이 읽는 지침이다. 사용자가 추가했거나 외부에서 가져온 Skill은 읽히기 전에 사람이 확인할 수 있어야 한다.

```rust
// 제안 API
Skill::from_dir("skills/refund-policy")?
    .approval(Approval::new().remember_by_name().upto(Remember::Always));
```

| 활성화 경로 | 질문 |
| --- | --- |
| 모델이 `read_skill`을 호출 | 연다 |
| 앱이 run 요청에서 Skill을 선택 | 열지 않는다. 앱이 고른 것이다. |
| `preload` | `approval`과 함께 쓰면 `Agent::build()`가 실패한다. |

- **질문.** 기본 문구는 Skill 이름과 설명의 첫 문단이다. `remember_by_name()`의 키는 `skill.{name}`이다.
- **내용 고정.** `pin_content()`를 켜면 키 뒤에 내용 지문의 앞부분을 붙인다. 내용이 바뀌면 기억한 동의가 맞지 않아 다시 묻는다. 본문을 미리 아는 Skill에만 쓸 수 있고, 지연 로더 Skill에 쓰면 `Agent::build()`가 실패한다. 지연 로더 Skill은 앱이 키에 개정 번호를 넣는다.
- **엔진.** `read_skill`이 질문을 열 수 있는 호출 종류가 된다. Skill 자체의 `approval`과 Runtime의 `gate` 둘 다 물을 수 있다. 지금은 Runtime의 `gate`가 `read_skill`에 승인을 요구하면 호출이 거절된다.
- **`read_skill_file`.** 승인이 붙은 Skill의 파일은 그 run에서 Skill이 활성화된 뒤에만 읽는다. 아니면 "`read_skill`로 먼저 읽어라"는 도구 오류를 준다. `read_skill_file` 자체는 질문을 열지 않는다.
- **활성화 기록.** 승인이 붙은 Skill은 연결한 도구가 없어도 활성화를 run 스냅샷에 남긴다. 인계 뒤에 같은 Skill을 다시 묻지 않기 위해서다. 지금은 도구가 연결된 Skill만 활성화를 남기는지 `assemble.rs`에서 확인하고 맞춘다.
- **자식 run.** 지금 규칙을 그대로 따른다. 자식은 질문을 열 수 없고 기억한 동의가 있으면 읽는다.
- **Skill이 여는 도구.** 각 도구의 정책을 그대로 따른다. Skill 승인이 도구 승인을 대신하지 않는다.
- **`SKILL.md`의 머리말.** `allowed-tools` 같은 값은 지금처럼 권한을 바꾸지 못한다. 패키지 파일은 승인을 켜거나 끌 수 없고, 코드에서 `approval`을 붙여야 한다.

## 5. 책임 범위 {#responsibility}

| 프레임워크 | 앱 |
| --- | --- |
| 결정 값과 조합 규칙. 정책 확인이 실패하면 거절 | 로그인, `by`와 `requested_by` 값의 진위 |
| 질문 저장·대기·재개·만료, 답 검증 | 역할·조직·요금제 정책. Runtime의 `gate`와 앱 DB |
| 사용자 동의의 저장·매칭·철회·만료 | 누가 승인할 수 있는가. `may_answer` |
| 승인과 호출의 결합, 인계·재시도 재검사 | 동의 관리 화면의 접근 제어. `revoke_grant`는 호출자를 확인하지 않는다. |
| 계정과 실행 대상의 변경 감지, 호출 기록 | 외부 계정 연결과 토큰 저장·갱신 |
| 선언형 정책 값, 매크로, 정책 목록, 엄격 모드 | 등록할 MCP 서버와 Skill 출처, 동의 키 설계, 승인 화면 |
| `ToolsetPolicy`의 형식과 검사 | 저장한 `ToolsetPolicy`를 누가 고칠 수 있는가 |
| `McpToolsetConfig`의 형식과 검사 | 허용할 서버 주소, `account`와 `account_owner` 값의 출처 |

기준은 하나다. 프레임워크는 사람을 식별자 문자열로만 안다. 역할과 조직을 모르므로 그에 따른 판단과 관리자 정책의 저장은 앱이 맡는다.

## 6. 구현 단계 {#phases}

단계 하나가 PR 하나다. 2~4단계는 1단계의 `Approval`에 의존한다. 구현한 단계의 내용은 [Permission 설계](permissions.md)와 공개 문서로 옮기고 이 문서에서는 "구현됨"으로 표시한다.

### 1단계: `Approval`, `upto`, Tool 선언

| 바꿀 곳 | 내용 |
| --- | --- |
| `crates/stonetread-core/src/gate.rs` | `Approval`, 키 템플릿, `RememberOffer.upto`, `PermissionDecision::upto` |
| `crates/stonetread-core/src/tool.rs`, `tool/group.rs` | `Tool::approval_with`, `Tool::open`, `ToolGroup::approval`. `check_for_attempt`가 `Approval`을 평가 |
| `crates/stonetread-engine/src/questions.rs` | `check_remember`가 `upto`를 확인 |
| `crates/stonetread-agui/src/wire.rs`, `snapshot.rs` | `remember.upto` 전달 |
| `crates/stonetread-macros/src/expand.rs`, `expand/toolset.rs` | `approval(..)`, `open`, 그룹 기본값 |
| `crates/stonetread-py` | `Approval`, `@tool(approval=Approval(..), open=True)`, `PermissionDecision.approval(.., upto=)`, `_native.pyi`, `parity.toml` |

확인할 동작:

- `approval(remember)` Tool에 `thread`로 답하면 같은 대화의 다음 호출이 질문 없이 실행되고 다른 대화에서는 다시 묻는다.
- `upto`가 기본값인 질문에 `always`로 답하면 `REMEMBER_NOT_OFFERED`이고 아무것도 저장되지 않는다. `upto = "always"`면 받아들인다.
- 키 템플릿: 인자 값이 다르면 다시 묻는다. 규칙에 어긋난 값은 기억 제안 없이 묻는다. 없는 인자 이름은 빌드에서 실패한다.
- 승인 대기 중에 선언의 `upto`나 키를 바꾸면 기존 승인으로 실행하지 않는다.
- 그룹 기본값과 멤버의 `open`·`gate` 우선순위.
- AG-UI interrupt와 스냅샷에 `upto`가 실린다.
- Rust와 Python이 같은 질문과 같은 지문을 만든다.

### 2단계: Toolset 정책과 MCP 연결 설정

| 바꿀 곳 | 내용 |
| --- | --- |
| `crates/stonetread-core/src/toolset.rs` | `Toolset::gate`에 인자 추가, `ToolsetPolicy`와 평가 함수 |
| `crates/stonetread-engine/src/tools/authorization.rs` | gate 호출에 검증한 인자 전달 |
| `crates/stonetread-mcp/src/toolset.rs` | `.policy(..)`, `build()` 검사, `McpToolsetConfig`, `McpToolset::from_config`, `McpToolsetConfig::validate` |
| `crates/stonetread/src/testing/toolset.rs`, `crates/stonetread-engine/tests/support/toolset.rs` | 시그니처, `.policy(..)` |
| `crates/stonetread-py/src/toolset.rs`와 Python 공개 API | `gate=(tool, arguments, ctx)`, `policy=`, `McpToolset.from_config` |

확인할 동작:

- `ToolsetPolicy`: 규칙별 결과, 평가 순서, `build()` 검사 셋(이름 중복, `.tools` 밖의 이름, `.gate`와 함께 지정), 목록에 없는 이름의 경고, JSON 왕복.
- 인자별 키로 기억한 MCP 호출. 계정이 바뀐 뒤에는 기억한 동의가 맞지 않는 기존 동작.
- `McpToolsetConfig`: JSON 왕복. 같은 내용을 빌더로 만든 Toolset과 `from_config`로 만든 Toolset이 같은 도구 목록·질문·호출을 낸다.
- `validate()`와 `build()`가 잘못된 이름, 주소, 금지 헤더, 0인 시간 제한, 정책 규칙 위반에 같은 오류를 낸다.
- 설정에 `policy`가 있는데 `.gate(f)`를 붙이면 실패한다. 계정 이름표 없이 `.credentials(f)`를 붙이면 실패한다.
- 설정을 바꾼 뒤 시작한 run에 새 설정이 적용되고, 승인을 기다리던 호출은 계정이 바뀌었으면 `TOOLSET_ACCOUNT_CHANGED`로 막힌다.
- Python의 `from_config`가 같은 검사와 같은 오류를 낸다.

### 3단계: 정책 목록과 엄격 모드

| 바꿀 곳 | 내용 |
| --- | --- |
| `crates/stonetread-core/src/agent.rs` | `Agent::permissions()` |
| `crates/stonetread/src/builder.rs`, `crates/stonetread-engine/src/assemble.rs` | `require_declared_permissions()`와 실행 준비 시 확인 |
| `crates/stonetread-py` | 같은 조회와 설정 |

확인할 동작: Tool·그룹·Toolset·Skill 항목의 `mode`와 `remember`, 템플릿 키와 `Grant.key` 맞추기, 고정 Agent의 빌드 실패, `AgentResolver` Agent의 `AGENT_SETUP_FAILED`, 인계받은 run은 스냅샷에 없던 새 도구 때문에 막히지 않는다.

### 4단계: Skill 사용 승인

| 바꿀 곳 | 내용 |
| --- | --- |
| `crates/stonetread-core/src/skill.rs`, `agent.rs` | `Skill::approval`, `pin_content`, 빌드 검사 |
| `crates/stonetread-engine/src/tools/authorization.rs`, `assemble.rs`, `tools/execution.rs`, `recheck.rs` | `read_skill`의 질문, 활성화 기록, `read_skill_file` 조건, 재검사 |
| `crates/stonetread-py` | `Skill(.., approval=)` |

확인할 동작: 모델이 읽을 때만 묻는다. 승인 뒤 본문을 읽고 연결한 도구가 다음 요청부터 보인다. 거절하면 모델이 사유를 읽고 도구는 보이지 않는다. 기억한 동의로 다른 run이 질문 없이 읽는다. `pin_content`에서 내용이 바뀌면 다시 묻는다. 승인 전 `read_skill_file`은 도구 오류다. 승인 대기 중 인계받은 워커가 같은 질문을 이어 간다. 자식 run은 묻지 않는다.

### 검증

단계마다 `docs/development/testing.md`의 범위별 명령을 실행한다. 승인과 질문 저장을 바꾸므로 엔진 테스트는 전용 MySQL로도 실행한다. Python 공개 API를 바꾼 단계는 `./scripts/check python`, AG-UI 전달을 바꾼 1단계는 `./scripts/check agui`를 함께 실행한다.

## 7. 보존할 동작 {#invariants}

- 정책이 실패하거나 패닉하거나 시간을 넘기면 호출을 거절한다.
- Tool·Toolset의 정책과 Runtime의 `gate` 중 더 엄한 쪽이 이긴다.
- 승인은 저장된 호출 하나에 묶인다. 질문 종류, 문구, 응답 스키마, 만료, 기억 조건 중 하나라도 달라지면 기존 승인으로 실행하지 않는다. `upto`도 기억 조건에 든다.
- Grant는 Agent, 키, 실행 대상, 요청자, 범위가 맞아야 쓰인다. 현재 정책이 거절하면 조회하지 않는다. `st_grants` 스키마는 바꾸지 않는다.
- 요청자가 없는 run에는 기억을 제안하지 않는다. 입력과 재실행 질문에도 제안하지 않는다.
- 자식 run은 질문을 열지 않는다.
- 선언은 Rust에서 한 번 평가한다. Python은 그 결과를 쓴다.
- `docs/development/invariants.md`의 승인·인계 항목.

## 8. 범위 밖 {#out-of-scope}

- **"연결 필요" 질문.** 지금 MCP 인증 실패(401 재요청 뒤 실패, 403)는 `TOOLSET_UNAUTHORIZED` 도구 오류로 모델에 전달된다. 자격 증명 콜백이 "연결 필요"를 알리면 엔진이 차단 질문을 열고 답 뒤에 호출을 다시 보내는 방식을 따로 설계한다. 계정 연결 화면과 토큰 저장은 앱이 맡는다.
- **거부 기억.** "다시 묻지 않고 거절"을 Grant처럼 저장하는 기능이다. 필요한지부터 정한다.
- **위험 등급 선언.** 로컬 Tool에 읽기·쓰기·파괴 같은 등급을 선언하고 Runtime의 `gate`가 이름 대신 등급으로 판단하게 하는 방안이다. `Agent::permissions()`가 자리 잡은 뒤에 검토한다.
- **조직·역할 정책의 저장.** 앱의 몫이다. [책임 범위](#responsibility)를 따른다.

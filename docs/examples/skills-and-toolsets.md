# Skill & McpToolset

회의록 작성 지침을 디스크에서 읽는 방법, 프로젝트 설정으로 기본 지침을 덮어쓰는 방법, 연결한 계정의 도구 호출을 승인하는 방법을 실행한다.

| 전체 프로그램 | 확인할 수 있는 값 |
| --- | --- |
| 디스크 패키지 | `meeting-notes/SKILL.md`와 `references/format.md`가 도구를 통해 모델에 전달됨 |
| Skill 선택 | 기본 양식과 같은 이름의 프로젝트 양식을 선택하고, 공통 지침을 첫 모델 요청에 포함 |
| 계정 설정 | `notes` Agent에 등록할 Notion과 GitHub Toolset 구성 |
| 승인 테스트 | 민수의 승인은 거절되고, 계정 소유자 지영이 승인하면 대역의 `create_page`가 한 번 호출됨 |

실제 MCP 통신을 확인하는 배송 서버 예제도 있다. [McpToolset](../components/mcp.mdx)

## 디스크에 설치한 Skill {#디스크의-스킬}

패키지 예제가 직접 만드는 파일은 두 개다.

```text
meeting-notes/
  SKILL.md
  references/
    format.md
```

`SKILL.md`는 모델에게 양식 파일을 알려 준다.

```markdown
---
name: meeting-notes
description: 회의록 작성 방법
---
회의록에 references/format.md 양식을 사용한다.
```

`references/format.md`에는 “결정 사항”과 “담당자와 기한” 두 제목이 들어 있다.

다음 예제는 임시 디렉터리에 패키지를 만들고, 모델이 `read_skill`과 `read_skill_file`을 차례로 호출해 양식까지 읽는지 확인한다.

**Rust**

```rust
let skills = load_skills_from_dir(directory.path())?;
let agent = Agent::builder("office")
    .model("scripted")
    .skills(skills)
    .build()?;
```

[전체 코드](../../examples/handbook/src/bin/packaged-skill.rs)

**Python**

```python
skills = load_skills_from_dir(directory)
agent = Agent("office", model="scripted", skills=skills)
```

[전체 코드](../../examples/handbook/python/packaged-skill.py)

패키지 이름과 디렉터리 이름은 같아야 한다. `read_skill`은 본문과 파일 목록을, `read_skill_file`은 모델이 지정한 텍스트 파일의 내용을 돌려준다. 심볼릭 링크는 첨부 파일에서 제외한다.

## Agent에 Skill 등록하기 {#agent에-스킬을-붙이기}

기본 Skill과 노트봇의 Skill 이름이 겹치면 이 앱은 인스턴스 버전을 선택한다. `house-rules`는 마지막에 추가해 모든 run의 지침에 포함한다. 아래 코드는 앱이 기본 버전, 인스턴스 버전, 공통 지침 순서로 이름을 확정하고 Agent에 등록하는 부분이다.

**Rust**

```rust
let mut skills = BTreeMap::new();
for skill in [base, local, rules] {
    skills.insert(skill.name().to_owned(), skill);
}
let agent = Agent::builder("notes")
    .model("scripted")
    .skills(skills.into_values())
    .build()?;
```

[전체 코드](../../examples/handbook/src/bin/app-skill-selection.rs)

**Python**

```python
base = Skill("meeting-notes", "기본 회의록", "기본 양식을 쓴다.")
local = Skill("meeting-notes", "프로젝트 회의록", load=meeting_body)
rules = Skill("house-rules", "공통 지침", "연락처는 적지 않는다.", preload=True)
skills = {s.name: s for s in (base, local, rules)}
agent = Agent("notes", model="scripted", skills=list(skills.values()))
```

[전체 코드](../../examples/handbook/python/app-skill-selection.py)

지연 로더는 이름·설명을 등록할 때와 본문을 실제로 읽을 때를 분리한다. 전체 코드에서는 인스턴스 버전의 지연 로더가 회의록 작성 절차를 반환한다. 운영 앱에서는 이 콜백이 DB에서 본문을 읽을 수 있다. 앱에서 이름이 겹치는 버전을 먼저 정해야 Agent 구성에 성공한다.

## 모델이 Skill을 읽을 때 {#run-하나가-스킬을-읽는-모습}

패키지 예제가 받는 모델 요청을 차례로 비교할 수 있다.

| 모델 요청 | 대본이 하는 일 | 이때 모델이 읽을 수 있는 값 |
| --- | --- | --- |
| 첫 번째 | `read_skill({"name":"meeting-notes"})` 호출 | 사용할 Skill의 이름과 설명 |
| 두 번째 | `read_skill_file`에 `name="meeting-notes"`, `path="references/format.md"` 전달 | 방금 읽은 본문과 첨부 파일 목록 |
| 세 번째 | “회의록 양식을 읽었습니다.”로 응답 | 파일에 기록된 `## 담당자와 기한` |

`read_skill` 결과의 지문은 실제로 읽은 내용을 식별한다. 시작 지문을 알고 있었고 내용이 달라졌으면 `changed_since_start`가 표시된다. 지연 로더에서는 시작 지문이 없을 수 있다.

## 요청에서 Skill 지정하기 {#사람이-스킬을-고를-때}

사용자가 `/meeting-notes 오늘 회의를 정리해 줘`라고 쓰면 앱이 첫 단어를 Skill 이름으로 해석한다. 선택된 본문을 해당 run의 첫 모델 요청에 포함시킨다.

**Rust**

```rust
let text = "/meeting-notes 오늘 회의를 정리해 줘";
let mut request = RunRequest::new("notes-chat", "notes").message(Message::user(text));
if let Some(name) = text
    .split_whitespace()
    .next()
    .and_then(|word| word.strip_prefix('/'))
{
    request = request.skill(name);
}
let result = runtime.run(request).await?.wait().await?;
```

[전체 코드](../../examples/handbook/src/bin/app-skill-selection.rs)

**Python**

```python
text = "/meeting-notes 오늘 회의를 정리해 줘"
first = text.split(maxsplit=1)[0]
selected = [first[1:]] if first.startswith("/") else []
run = await runtime.run(
    "notes-chat", "notes", messages=[Message.user(text)], skills=selected
)
result = await run.wait()
```

[전체 코드](../../examples/handbook/python/app-skill-selection.py)

슬래시 명령 해석은 앱이 구현한 규칙이다. 입력한 메시지는 대화에 그대로 남는다. 선택한 이름이 해당 Agent에 없으면 run을 시작할 때 `SKILL_NOT_FOUND`로 실패한다. 수신과 응답 run 등록을 함께 확정해야 하는 HTTP 처리기는 `respond`를 사용할 수 있다. [HTTP 서버에 붙이기](server.md)

## McpToolset {#toolset}

지영이 연결한 Notion 계정에서 `search`·`fetch`는 바로 실행하고 `create_page`에는 승인을 받는다. 코드의 서버 URL과 도구 이름은 앱이 연결할 MCP 2026-07-28 서버에 맞춰 지정한다. 이 예제의 URL은 설정 형식을 보여 주기 위한 값이다.

**Rust**

```rust
let notion = McpToolset::http("notion", notion_url)
    .account("jiyoung@example.com")
    .account_owner(Author::user("jiyoung"))
    .credentials(|_| async { Ok(std::env::var("NOTION_TOKEN").ok()) })
    .tools(["search", "fetch", "create_page"])
    .idempotent(["search", "fetch"])
    .gate(|tool, _args, _| match tool.name() {
        "search" | "fetch" => PermissionDecision::Open,
        "create_page" => PermissionDecision::approval("지영의 Notion에 페이지를 만들까요?")
            .remember("notion.write"),
        _ => PermissionDecision::deny("허용하지 않은 도구입니다."),
    })
    .build()?;
```

[전체 코드](../../examples/handbook/src/bin/app-mcp-accounts.rs)

**Python**

```python
notion = McpToolset(
    "notion",
    os.getenv("NOTION_MCP_URL", "https://notion.example/mcp"),
    account="jiyoung@example.com",
    account_owner="user:jiyoung",
    credentials=lambda request: os.getenv("NOTION_TOKEN"),
    tools=["search", "fetch", "create_page"],
    idempotent=["search", "fetch"],
    gate=notion_gate,
)
```

[전체 코드](../../examples/handbook/python/app-mcp-accounts.py)

전체 코드는 두 Toolset을 Agent에 등록해 설정을 검증한다. 토큰은 실제 요청 시 환경 변수에서 읽는다. `account`는 연결 계정의 이름표이고 `account_owner`는 기본 승인자다. `idempotent`에는 결과를 모를 때 다시 조회해도 되는 두 읽기 도구를 등록한다. 실제 MCP 통신은 마지막 절의 로컬 서버 예제에서 실행한다.

### GitHub용 고정 요청 헤더 {#github-고정-요청-헤더}

아래 설정은 고정 헤더로 읽기 전용 도구 묶음을 선택하는 방식을 보여 준다. 호출하려는 서버가 지정한 MCP 버전과 헤더를 지원해야 한다. 토큰은 `credentials` 콜백이 제공한다.

**Rust**

```rust
let github = McpToolset::http("github", "https://api.githubcopilot.com/mcp/")
    .account("jiyoung")
    .account_owner(Author::user("jiyoung"))
    .credentials(|_| async { Ok(std::env::var("GITHUB_TOKEN").ok()) })
    .header("X-MCP-Toolsets", "repos,issues")
    .header("X-MCP-Readonly", "true")
    .tools(["get_file_contents", "issue_read"])
    .gate(|_, _, _| PermissionDecision::Open)
    .build()?;
```

[전체 코드](../../examples/handbook/src/bin/app-mcp-accounts.rs)

**Python**

```python
github = McpToolset(
    "github",
    "https://api.githubcopilot.com/mcp/",
    account="jiyoung",
    account_owner="user:jiyoung",
    credentials=lambda request: os.getenv("GITHUB_TOKEN"),
    headers={"X-MCP-Toolsets": "repos,issues", "X-MCP-Readonly": "true"},
    tools=["get_file_contents", "issue_read"],
    gate=lambda tool, _arguments, ctx: PermissionDecision.open(),
)
```

[전체 코드](../../examples/handbook/python/app-mcp-accounts.py)

### 목록 캐시와 호출 한도 {#알아-둘-것}

- 목록의 모든 페이지에 `ttlMs`와 `cacheScope`가 있어야 한다. 가장 짧은 TTL을 적용하며 0이면 다음 조회에서 서버를 다시 읽는다.
- 유효한 공개 목록은 URL·고정 헤더·클라이언트 정보·도구 선택이 같은 요청끼리 공유할 수 있다. 비공개 목록과 무응답 시 대체할 마지막 목록을 쓸 때는 계정과 토큰 지문도 같아야 한다. 인증 거절에는 마지막 목록을 쓰지 않는다.
- 기본 시간 제한은 30초다. 토큰 제공, 연결 시작, 목록 한 페이지, 호출 결과를 기다리는 시간에 각각 적용된다. [목록·크기·실패 분류](../design/skills-and-toolsets.md#규칙)

## 누가 승인하는가

다음 프로그램은 지영의 Notion 계정을 `ScriptedToolset`으로 재현한다. 민수가 요청하고 지영이 한 번 승인한다. 질문에는 요청자 민수, 계정 소유자 지영, 실행할 `notion__create_page`와 인자가 함께 담긴다. 전체 코드에서는 두 사용자의 ID로 각각 `answer`를 호출해 권한을 확인한다.

**Rust**

```rust
let refused = runtime
    .answer(
        &thread,
        [Answer::approve(&asks[0].id)],
        &Author::user("minsu"),
    )
    .await;
assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
assert_eq!(notion.calls().len(), 0);
```

[전체 코드](../../examples/handbook/src/bin/app-toolset-approval.rs)

**Python**

```python
with TestCase().assertRaises(AnswerNotAllowedError):
    await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:minsu")
assert notion.calls == []

# 3. 계정의 주인(지영)이 승인하면 이어 가는 run이 toolset을 부르고 답한다.
resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:jiyoung")
result = await resumed.wait()
assert result.text == "페이지를 만들었습니다"
assert len(notion.calls) == 1
```

[전체 코드](../../examples/handbook/python/app-toolset-approval.py)

- 민수가 승인하면 `ANSWER_NOT_ALLOWED`다. 질문은 열려 있고 `notion.calls`는 비어 있다. HTTP 앱에서는 이 오류를 403으로 매핑할 수 있다.
- 위의 HTTP Toolset 구성처럼 gate가 기억을 제안할 때 지영이 ‘이 대화에서 계속’을 선택하면 `notion.write` 키의 Grant가 답과 함께 저장된다. 현재 gate가 허용하는 범위 안에서 같은 Agent·계정·요청자·대화의 후속 호출에 적용된다.
- 실행 전에 계정이 바뀌면 `TOOLSET_ACCOUNT_CHANGED`, 도구가 사라지거나 입력 스키마가 달라지면 `TOOLSET_TOOL_CHANGED`가 된다. 성공한 호출에서 요청자는 민수, 승인자는 지영이다. [Permission 설계](../design/permissions.md#누가-답할-수-있는가-q4)

## 결과를 모를 때

수신한 `isError`는 서버가 알려 준 결과다. 반면 `create_page`를 전송한 뒤 타임아웃이 발생하면 페이지가 이미 생겼을 수 있다. 현재 권한과 정의가 유효하면 StoneTread는 계정 소유자에게 `retry` 질문을 한 번 연다. 지영은 실제 페이지 생성 여부를 확인한 뒤 재실행을 승인하거나 거절할 수 있다. 지난번에 저장한 Grant로 이 질문을 대신 답할 수 없다.

멱등성 목록에 있는 `search`는 같은 조건에서 최대 한 번 자동 재실행할 수 있다. 실행해도 결과를 모르면 모델에 불명확한 결과를 전달한다. [도구 재실행 규칙](tools.md#결과를-모를-때)

## 테스트

`ScriptedToolset`에 도구 목록과 결과를 등록하고 `MemoryStore`와 `ScriptedProvider`로 앱을 실행한다. 첫 테스트는 승인 전 호출 횟수가 0이고 소유자가 승인한 뒤 1이 되는지 확인한다. 둘째 테스트는 첫 모델 요청에 Skill 이름이, 읽은 후 다음 요청에 본문이 들어가는지 확인한다.

**Rust**

```rust
let requests = provider.requests();
assert!(requests[0].instructions().contains("meeting-notes"));
assert!(!requests[0].instructions().contains("다음 회의 셋으로"));
assert!(
    requests[1]
        .messages()
        .iter()
        .any(|m| m.text().contains("다음 회의 셋으로"))
);
provider.assert_done();
```

[전체 코드](../../examples/handbook/src/bin/app-toolset-approval.rs)

**Python**

```python
first, second = provider.requests[0], provider.requests[1]
assert "meeting-notes" in first.instructions
assert "다음 회의 셋으로" not in first.instructions
assert any("다음 회의 셋으로" in m.text for m in second.messages)
provider.assert_done()
```

[전체 코드](../../examples/handbook/python/app-toolset-approval.py)

## 실제 서버로 확인하기 {#이-예제가-정한-것}

외부 MCP 호출의 계정, HTTP 요청, 조회와 쓰기 도구의 승인 흐름은 저장소에 포함된 배송 서버로 확인할 수 있다. [McpToolset](../components/mcp.mdx) · [Deskhand 데모](../demos/deskhand.md)

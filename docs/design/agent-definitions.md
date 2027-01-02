---
sidebar_label: Agent 정의
description: Agent를 YAML 파일이나 DB에 저장하고 실행할 때 불러온다. 프레임워크와 앱이 맡는 일, 공개 API, 구현 순서와 완료 조건을 정한다.
---

# YAML과 DB로 Agent 정의하기

[로컬에서 실행하기](#try-it) · [구현 범위](#phases) · [ag-ui alpha.4와 A2UI](ag-ui-a2ui-upgrade.md)

## 한눈에 {#summary}

앱은 실행할 구현을 `AgentCatalog`에 등록하고, 편집한 `AgentSpec`과 판본은 `AgentStore`에 저장한다. 워커는 실행을 준비할 때 정의를 읽는다. 등록된 도구나 Skill을 다시 조합할 때는 새 정의만 발행하면 된다.

```yaml title="agents/devops.yaml"
key: devops
name: Operations
description: 인프라 운영 및 장애 대응을 담당한다.
model: { provider: office, name: example-model }
instructions: { file: prompts/devops.md }
skills: [infra-runbook]
tools:
  - { use: restart_service, approval: true }
toolsets: [github, grafana]
metadata: { role: DevOps }
```

```rust
let catalog = AgentCatalog::builder()
    .tool(restart_service)                       // 코드로 만든 도구
    .skills(load_skills_from_dir("skills")?)
    .toolset(grafana)                            // 모두가 같은 연결을 쓰는 MCP 서버
    .toolset_provider("github", connect_github)  // 요청한 사람마다 다른 연결을 쓰는 MCP 서버
    .build()?;

let runtime = Runtime::builder()
    .store(store)
    .model_provider(office)
    .catalog(catalog)
    .agent_source(AgentDir::open("agents")?)
    .build()
    .await?;

runtime.run(RunRequest::new(&thread, "devops").message(message)).await?;
```

| 이름 | 하는 일 |
| --- | --- |
| [`AgentSpec`](#spec) | Agent 하나를 설명하는 데이터. YAML과 JSON으로 읽는다. |
| [`AgentCatalog`](#catalog) | 정의에서 이름으로 부를 수 있는 도구, Skill, MCP 연결, 모델의 목록. 앱이 코드로 만든다. |
| [`AgentSource`](#source) | 키로 정의를 찾는 곳. 파일 폴더, DB, 앱의 테이블이 될 수 있다. |
| [`AgentLayer`](#layer) | 실행할 때 앱이 덧붙이는 내용. 프로젝트 지침이나 담당자별 설정에 쓴다. |

**앱이 실행 가능한 구현을 등록한다.** Rust 도구는 미리 빌드하고 Python 도구는 앱에서 등록한다. Skill 본문과 MCP 목록은 데이터로 읽을 수 있다. 인증과 계정 선택은 앱이 담당한다.

**대화는 Agent에 속하지 않는다.** 실행을 요청할 때 대화 ID와 Agent 키를 함께 넘긴다. 한 대화에서 여러 Agent를 부를 수 있고, 정의를 새로 만들었다고 대화를 따로 준비하지 않아도 된다.

## 로컬에서 실행하기 {#try-it}

저장소 루트에서 실행한다. 두 언어가 같은 YAML과 지침 파일을 읽고 `service_status`를 호출한다. 외부 API 키가 필요 없다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin agents-yaml
uv run --locked --project examples/handbook python examples/handbook/python/agents-yaml.py
```

HTTP 예제는 [handbook 실행 방법](https://github.com/budeul-ai/stonetread/tree/main/examples/handbook)에서 확인할 수 있다. Rust는 `agent-definitions` 바이너리, Python은 `agent-definitions.py`다. 한 서버를 실행해 둔 채 등록, 실행, 수정, 재실행을 순서대로 확인한다.

## 책임 범위 {#responsibilities}

| 프레임워크가 하는 일 | 앱이 하는 일 |
| --- | --- |
| 정의의 형식을 정하고 읽는다. | 정의의 내용을 쓴다. |
| 정의가 부르는 이름이 `AgentCatalog`에 있는지 저장할 때와 실행할 때 검사한다. | 도구를 구현하고 `AgentCatalog`에 넣을 항목을 고른다. |
| 실행할 때 정의, 도구, 연결, 추가 지침을 합쳐 Agent를 만든다. | 프로젝트나 담당자에 따라 덧붙일 내용을 정한다. |
| 파일을 읽고 메모리와 MySQL 저장소에서 이력과 동시 수정 검사를 제공한다. | 어느 저장소를 쓸지, 앱의 테이블을 쓸지 정한다. |
| 호출마다 승인과 거절 규칙을 적용한다. | 로그인, 조직, 누가 Agent를 만들고 고치고 실행할 수 있는지 검사한다. |
| 연결 함수에 요청자와 연결 ID를 전달한다. | 요청자가 쓸 수 있는 계정을 확인하고 토큰을 보관한다. |
| 검사 결과와 필드 위치를 반환한다. | 편집 화면과 HTTP API를 제공하고 관리자 접근 권한을 정한다. |

앱은 `catalog.inventory()`로 허용된 선택 목록을 만들고 `validator.check`로 게시 전에 검사한다. `AgentStore`에서 판본과 이력을 조회하고 저장 시 판본 충돌을 확인한다.

## 결정한 값 {#decisions}

1. **승인 후 후속 Run은 최신 정의로 조립한다.** 같은 Run의 워커 인계는 저장된 모델·지침·입력 경계를 보존한다. 새 위임과 도구는 현재도 허용되는 것만 사용한다. 한도는 더 작은 값을 적용한다. 변경을 즉시 강제하려면 앱 gate 또는 취소를 이용한다.
2. **모르는 이름은 오류다.** 없는 도구를 조용히 빼고 실행하지 않는다. 도구 코드를 먼저 배포하고, 그 도구를 부르는 정의를 나중에 저장한다.
3. **정의는 권한을 좁힐 수만 있다.** 승인을 추가하거나 도구 일부만 고를 수 있다. 코드에 선언한 승인과 거절은 정의에서 풀 수 없다.
4. **정의에는 서버 주소, 토큰, 환경 변수를 쓰지 않는다.** 이런 값은 `AgentCatalog`를 만드는 코드에 둔다. 사용자가 API로 정의를 만들 때 임의의 서버로 요청을 보내게 하지 못한다.
5. **DB와 API는 JSON을 쓴다.** YAML은 파일로 작성할 때만 쓴다. 두 형식은 같은 `AgentSpec`으로 읽힌다.
6. **정적 Agent와 정의의 키는 분리한다.** 시작 시와 `validator.check`에서 중복을 검사한다. 외부 소스에 직접 쓰는 앱도 정적 키를 예약해야 한다. 정적 키는 실행 시 소스 조회보다 우선한다.
7. **정의끼리 상속하거나 템플릿으로 합치지 않는다.** 공통 내용은 Skill로 만들거나 `AgentLayer`로 덧붙인다.

## 1. 정의 형식 {#spec}

### 필드 {#fields}

| 필드 | 필수 | 값 |
| --- | --- | --- |
| `key` | O | 실행을 요청할 때 쓰는 식별자. `AgentKey` 규칙을 따른다. |
| `name` | | 화면에 보이는 이름. 없으면 `key`를 쓴다. |
| `description` | | 목록에 보일 설명. 다른 Agent가 이 Agent에게 일을 맡길 때 모델이 읽는 기본 설명이기도 하다. 1,024자 이하. |
| `model` | O | `{ provider, name }` 또는 `AgentCatalog`에 등록한 별칭. |
| `params` | | `temperature`, `top_p`, `max_tokens`, `thinking`. |
| `instructions` | O | 지침 문자열. 파일에서 읽을 때는 `{ file: 경로 }`. |
| `tools` | | 도구나 도구 그룹의 이름, 또는 `{ use, approval }`. |
| `toolsets` | | MCP 연결의 이름, 또는 `{ use, account, tools, approval }`. |
| `skills` | | Skill 이름, 또는 `{ use, preload }`. |
| `subagents` | | `{ key, description, timeout, context }`의 목록. 이름은 `Subagent` 빌더와 같다. |
| `background_agent` | | [독립 업무](#background)를 맡길 논리 이름 하나. 생략하면 기본으로 꺼진다. |
| `max_steps`, `max_tool_calls`, `tool_call_limits` | | Agent 빌더의 같은 설정. |
| `metadata` | | 앱이 쓰는 JSON 객체. 16 KB 이하. 모델에 보내지 않는다. |

```yaml
model: balanced                 # AgentCatalog에 등록한 별칭
toolsets:
  - use: github
    account: conn_8f2           # 이 정의가 항상 쓸 연결 ID
    tools: [search_issues, create_issue]
    approval: true
subagents:
  - { key: reviewer, timeout: 10m }
```

- `model`의 문자열은 별칭으로만 읽는다. `office:example-model` 형태는 받지 않는다. 콜론이 들어간 모델 이름과 구분할 수 없기 때문이다.
- `ModelParams`의 `extra`는 받지 않는다. 검사하지 않은 값이 모델 API로 그대로 전달된다.
- `context_policy`, `output_speed`, `collaboration`은 앱에서 정한다. 필요한 앱은 [직접 조립](#custom-resolver)한다.
- 모르는 필드는 거절한다. 새 필드를 추가한 뒤에는 모든 워커를 배포하고 나서 그 필드를 쓰는 정의를 저장한다. 이전 워커가 새 제한을 무시하고 실행하는 일을 막는다.

### 읽기 규칙 {#parsing}

| 규칙 | 이유 |
| --- | --- |
| 입력은 256 KB 이하다. `AgentSpec`을 JSON으로 바꾼 크기에도 같은 한도를 적용한다. | DB와 실행 기록의 크기를 예측할 수 있다. |
| YAML의 앵커와 별칭(`&a`, `*a`)을 거절한다. 값을 펼치기 전에 파서 이벤트에서 검사한다. | 280바이트짜리 YAML이 4.69 MB로 늘어나는 것을 확인했다. |
| 문서는 하나만 받는다. 중복 키를 거절한다. | 어느 값이 쓰일지 모호하지 않다. |
| `instructions.file`은 `AgentDir`만 허용한다. 정의 파일의 위치를 기준으로 읽고, 폴더 밖의 경로와 심볼릭 링크를 거절한다. | API로 받은 정의가 서버의 파일을 읽지 못한다. |

`AgentDir`는 파일 내용을 읽어 `instructions`를 문자열로 바꾼다. 그래서 `AgentCatalog`와 실행 경로는 항상 문자열 지침만 다룬다.

오류는 위치와 함께 돌려준다.

```json
{
  "code": "INVALID_ARGUMENT",
  "issues": [
    { "path": "model.provider", "code": "UNKNOWN_PROVIDER", "message": "`officee` is not registered" },
    { "path": "tools[0]", "code": "UNKNOWN_TOOL", "message": "`restart_servce` is not in the catalog" }
  ]
}
```

형식이 틀리면 첫 번째 오류 하나만 나온다. 형식이 맞으면 이름과 한도의 오류를 모두 모아서 돌려준다.

## 2. AgentCatalog {#catalog}

`AgentCatalog`에 넣은 항목은 정의에서 이름으로 선택할 수 있다. 앱 내부에서만 쓸 도구는 넣지 않는다. 편집기에 보여 줄 항목은 앱에서 사용자별로 제한한다.

| 메서드 | 정의에서 쓰는 곳 |
| --- | --- |
| `.tool(t)`, `.tools(ts)`, `.tool_group(g)` | `tools`. 그룹은 namespace로 부른다. |
| `.toolset(t)` | `toolsets` |
| `.toolset_provider(name, f)` | `toolsets` |
| `.skill(s)`, `.skills(ss)` | `skills`. 명시적인 `SkillToolset`을 전달하면 묶인 도구도 함께 붙는다. |
| `.skill_only(name)` | 등록한 도구·그룹·공유 Toolset·공급자를 Skill 참조로 제한한다. 기본 선택은 거부한다. |
| `.model(alias, provider, name)` | `model` |
| `.background_agent(key)` | `background_agent`에서 선택할 수 있는 이름을 등록한다. |

`build()`는 이름이 겹치는 항목을 모두 찾아 오류로 돌려준다. `toolset`과 `toolset_provider`는 같은 이름 공간을 쓴다. 도구와 도구 그룹도 마찬가지다.

`catalog.inventory()`는 등록된 이름, 설명, 선언된 권한을 Rust의 `CatalogInventory<'_>`와 Python의 `CatalogInventory` 사전으로 돌려준다. Rust에서는 카탈로그에서 빌린 필드를 직접 읽고, Python에서는 `stonetread.definition`의 타입을 사용한다. 기본 선택 목록에는 `skill_only`가 거짓인 도구와 Toolset만 넣는다.

```rust
let inventory = catalog.inventory();
let names: Vec<_> = inventory.tools.iter()
    .filter(|tool| !tool.skill_only)
    .map(|tool| tool.name)
    .collect();
```

```python
from stonetread.definition import CatalogInventory

inventory: CatalogInventory = catalog.inventory()
names = [tool["name"] for tool in inventory["tools"] if not tool["skill_only"]]
```

조회 시 공급자를 호출하지 않는다. 연결 ID, 자격, Skill 본문과 파일은 포함하지 않는다. 공유 Toolset의 `policy`는 선언이 없으면 `null`로 직렬화된다. 실행 때 연결되는 Toolset은 `connector`가 참이고 직렬화한 결과에서 `policy`를 생략한다. 실행 시에는 실제 연결의 현재 권한을 다시 검사한다.

### 대화 중 독립 업무 맡기기 {#background}

[도서관 YAML](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/fixtures/library-chat.yaml)은 개관 시간에 바로 답하거나, `reader`에게 책 제목을 확인한 뒤 답하거나, `research`에 독립 검색을 맡길 수 있다. [Rust](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/library-chat.rs)와 [Python](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/python/library-chat.py) 예제가 같은 YAML을 검사하고 첫 판본을 발행한다.

```yaml
key: librarian
model: desk
instructions: Help visitors.
background_agent: research
subagents:
  - key: reader
    description: Check a title.
```

1. 편집자가 선택할 이름은 `AgentCatalog::builder().background_agent("research")` 또는 Python의 `AgentCatalog(background_agents=["research"])`로 등록한다. `inventory()`의 `background_agents`에는 이 논리 이름만 들어간다. 모르는 이름은 발행 전에 거절한다. 자기 자신에게 독립 업무를 맡길 수 있다.
2. 사용자의 현재 권한에 따라 서버가 직접 정할 때는 YAML 필드를 생략하고 `source_layer`에서 `AgentLayer::new().background_agent(lead)`를 반환한다. 서버 전용 이름은 편집 목록에 등록할 필요가 없다. 이미 선언한 이름을 다른 이름으로 바꾸면 조립에 실패한다.
3. `agent_policy`가 `AgentResources.background_agent`로 선언 및 서버 선택을 검사한다. `AgentSource`에서 조립한 대화 Agent가 독립 업무 도구를 사용하려면 호스트의 `background_task_policy`도 필요하다. [독립 작업과 Agent 간 통신](collaboration.md)에서 실제 요청자, 실행 대상과 허용 옵션을 검사하는 방법을 확인한다.
4. 요청자가 있는 일반 대화에서만 `start_task`, `list_tasks`, `steer_task`, `cancel_task`를 제공한다. 단발 실행, 동기 위임을 받은 자식, Task 내부 실행, Dispatch 단계에는 제공하지 않는다. 워커 인계 시 원래 허용한 대상이 사라지거나 바뀌면 그 대상에 대한 실행을 거절한다.

같은 정의에서 `subagents`는 동기 위임을 위한 별도 후보 목록이다. `background_agent`로 독립 업무를 지정해도 동기 위임 후보가 추가되지 않는다. 공유 YAML에는 사용자 식별자, 연결 ID, 개인 자격을 저장하지 않는다.

### Skill에서 등록된 도구를 직접 참조하기

로컬 도구, 그룹 멤버, 공유 Toolset과 동적 공급자 모두 Skill의 `tool_refs`에서 이름으로 선택할 수 있다. 같은 도구가 기본 목록에도 있으면 한 번만 노출된다. 호스트의 `skill_only`는 Catalog 등록 시 적용하며 정의 입력에서는 해제할 수 없다.

`calendar`를 동적 공급자로 등록했다면 회의실 조회 Skill은 `calendar__free`를, 예약 Skill은 `calendar__free`와 `calendar__book`을 참조할 수 있다. `AgentSpec.skills`에서 원하는 Skill을 고른다. 기본 도구가 없다면 `toolsets`에 이 공급자를 추가하지 않아도 된다.

조회는 항상 허용하고 예약은 예약 Skill을 읽은 뒤에만 제공하려면 다음처럼 기본 멤버를 명시한다.

```yaml
toolsets:
  - use: calendar
    tools: [free]
skills: [booking]
```

기본 목록과 Skill에서 함께 참조한 `calendar__free`는 처음부터 한 번만 표시된다. `calendar__book`은 Skill이 활성화된 후에만 표시되고 호출 승인은 별도로 확인한다. 이 공급자의 다른 멤버는 공개하지 않는다. `tools` 없이 공급자 전체를 동시에 선언하면 실수로 범위가 넓어지므로 검증을 거절한다. 같은 공급자의 모든 멤버에는 하나의 연결과 실행 대상, 같은 공급자 정책을 적용한다.

정의를 검사할 때는 등록과 참조 범위만 확인한다. `AgentResources.members`에 공급자별 멤버가 모이며 자격을 조회하지 않는다. 실행 준비 때는 해당 공급자를 한 번 호출해 요청자에게 허용된 연결을 받는다. 같은 멤버를 참조하는 Skill이 둘 이상 활성화돼도 모델에는 한 번 제공한다. 선택하지 않은 전용 도구를 직접 호출하면 거절한다.

Skill을 활성화하기 전에도 준비 과정에서 공급자와 원격 목록을 조회할 수 있다. 모델 노출과 원격 목록 조회 시점을 구분한다. [Task 실행 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/room-skills.rs)에서 동적 등록, Skill 선택, 실제 호출의 별도 승인을 확인한다.

### 등록을 바꿔야 할 때

기존 자원만 조합하는 역할 변경에는 `validator.check`와 `AgentStore`의 판본 갱신을 쓴다. [자료실 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/README.md#catalog-turns)는 같은 워커에서 등록된 Skill을 교체하고, 등록하지 않은 이름은 기존 판본을 바꾸기 전에 거절한다. 새 구현 이름을 등록할 때는 그 이름을 포함한 `AgentCatalog`로 다음 워커를 준비한다.

예제에서는 기존 작업을 모두 종료한 뒤 교체한다. 진행 중 작업이 있다면 기존 판본을 처리할 워커를 유지하거나 새 워커에서 그 판본도 복원할 수 있어야 한다. 승인·재개에 필요한 원래 구현을 제공할 수 없으면 새 구현으로 기존 승인을 실행하지 않는다. 이전 등록을 제거하기 전에 대기·인계 중인 작업을 확인한다. 접근 회수는 각 워커의 현재 정책에 바로 반영한다.

`toolset_provider`는 사용자마다 다른 Toolset을 제공한다. Python에서는 `AgentCatalog(toolset_providers={...})`로 등록한다. 이름을 검사할 때는 제공 함수를 호출하지 않는다. 실행을 준비하거나 승인 후 재개할 때 `ToolsetRequest`의 요청자와 실제 접근 권한을 대조한다. `inventory()`의 `toolsets[].connector`는 기존 관리 화면에서 동적 공급자를 표시하는 불리언으로 유지한다.

### 요청한 사람의 계정으로 연결하기 {#connector}

민수와 지영이 같은 `devops` Agent에게 이슈 생성을 요청했다. 민수의 요청은 민수의 GitHub 계정으로, 지영의 요청은 지영의 계정으로 실행해야 한다. 정의에는 `github`을 쓴다고만 적고, 어느 계정을 쓸지는 앱이 등록한 함수가 실행을 시작할 때 정한다.

```rust
async fn connect_github(request: ToolsetRequest) -> Result<Option<McpToolset>, ResolveError> {
    let Some(person) = request.requested_by() else {
        return Ok(None);
    };
    // 정의가 연결 ID를 지정했다면, 이 사람이 그 연결을 쓸 수 있는지도 여기서 확인한다.
    let Some(connection) = connections::find(person, request.account()).await? else {
        return Ok(None);
    };
    McpToolset::from_config(connection.config())
        .credentials(move |request| connection.token(request))
        .build()
        .map(Some)
        .map_err(Into::into)
}
```

| 함수의 결과 | 실행 |
| --- | --- |
| `Ok(Some(toolset))` | 이 연결의 도구를 붙인다. `toolset.name()`은 등록한 이름과 같아야 한다. `account()`에 검증한 연결 ID가 필요하며 정의에서 지정한 ID와 일치해야 한다. |
| `Ok(None)` | 연결이 없는 사람이다. 계정 지정을 생략했을 때만 이 도구 없이 실행한다. 명시한 계정이 없으면 실패한다. |
| `Err(error)` | 실행이 `AGENT_SETUP_FAILED`로 실패한다. |

- **`request.account()`는 확인되지 않은 값이다.** 정의를 작성한 사람이 다른 사람의 연결 ID를 적을 수 있다. 함수가 요청자와 연결의 관계를 검사해야 한다.
- 함수는 실행을 시작할 때, 승인 후 재개할 때, 다른 워커가 인계할 때 다시 호출된다. 지영이 민수의 요청을 승인해도 재개된 실행의 `requested_by`는 민수다.
- 재개하는 사이에 다른 계정으로 연결되면 기존 규칙에 따라 `TOOLSET_ACCOUNT_CHANGED`로 호출을 거절한다.

### 정의에서 좁히기 {#narrowing}

`approval: true`는 허용된 호출에 승인 단계를 더한다.

| 코드의 선언 | `approval: true`를 더한 결과 |
| --- | --- |
| 선언 없음, `open` | 매번 묻는다. |
| `approval`, 기억 범위를 정한 `Approval` | 코드의 선언을 그대로 쓴다. |
| `gate` 함수 | 함수가 거절하거나 입력을 요청하면 그대로 따른다. 허용하면 묻는다. |

`Tool::approval_with`를 그대로 호출하면 안 된다. 코드에 선언한 `Approval`을 덮어쓰고, `open`으로 선언한 도구는 `cannot combine open with gate or approval` 오류가 난다. `crates/stonetread-core/src/tool.rs`에 위 표대로 동작하는 `require_approval()`을 추가한다.

`toolsets`의 `tools`와 `approval`은 원래 Toolset을 감싸서 구현한다. 엔진이 선언형 정책이나 gate를 평가한 뒤 `Open`에만 추가 승인을 적용한다. 목록과 호출에서 고르지 않은 도구를 막고, `approval`은 위 표와 같은 규칙으로 처리한다. `account`, `account_owner`, `declared_policy`는 원래 값을 전달한다. `policy_fingerprint`에는 고른 도구와 승인 여부를 더한다. 그러면 인계하는 사이에 정의가 좁아졌을 때 기존 검사가 이를 찾아낸다.

## 3. 정의를 찾는 곳 {#source}

```rust
pub struct StoredAgent {
    pub spec: AgentSpec,
    /// 저장소가 정한 버전. 실행 기록에 남긴다.
    pub revision: String,
}

pub trait AgentSource: Send + Sync + 'static {
    /// 발행 검사와 단건 조회에 쓴다. 없으면 `None`.
    fn get<'a>(&'a self, key: &'a AgentKey)
        -> BoxFuture<'a, Result<Option<StoredAgent>, ResolveError>>;

    /// 실행할 정의와 그 정의가 직접 위임할 수 있는 후보를 함께 읽는다.
    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move { Ok(self.get(start.agent()).await?.map(Into::into)) })
    }

    /// `RuntimeBuilder::build()`가 미리 검사할 정의. DB 저장소는 빈 목록을 돌려준다.
    fn preloaded(&self) -> Vec<StoredAgent> { Vec::new() }
}
```

| 구현 | 쓰는 경우 |
| --- | --- |
| `AgentDir::open(path)` | 정의를 저장소에서 관리하고 앱과 함께 배포한다. 폴더 바로 아래의 `.yaml`, `.yml`, `.json`을 읽는다. 하나라도 틀리면 앱이 시작되지 않는다. Rust는 `dir.reload(&runtime).await?`, Python은 `await directory.reload(runtime)`으로 교체한다. 새 집합 전체의 검사에 실패하면 기존 집합을 유지한다. |
| `MysqlStore::agents()`, `MemoryStore::agents()`, `MemoryAgents` | 실행 중에 사용자가 정의를 만들고 고친다. |
| 앱의 구현 | 조직별 테이블이나 게시 절차가 이미 있다. `get` 하나로 시작할 수 있다. |

실행을 시작하거나 재개할 때 `get_for_run`을 호출한다. 기본 구현은 `get`으로 실행할 정의를 읽고, 런타임이 동적 후보를 하나씩 조회한다. `validator.check`와 `lookup_agent`는 실행용 콜백을 부르지 않는다.

#### 직접 위임 후보를 함께 읽기 {#candidate-batch}

이미 허용한 후보 목록이 있는 소스는 `get_for_run`에서 `RunDefinition { agent, candidates: Some(rows) }`를 반환한다. 해안 안내소의 [실행 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/candidate-roster.rs)는 두 후보의 설명을 제공한 뒤 실제로 선택한 담당자만 실행한다.

- `rows`에는 동적 직접 후보마다 `CandidateRef { key, revision, description }`을 하나씩 넣는다. 정적으로 등록한 Agent와 손자는 제외한다. 부모에 위임 설명이 있으면 `CandidateRef::new(key, revision)`으로 충분하다.
- 결과 순서와 관계없이 부모가 정한 순서·설명·문맥·시간 제한을 사용한다. 부모가 생략한 설명만 후보에서 가져온다. 키 누락·중복·추가, 잘못된 판본, 오류, 시간 초과가 발생하면 실행 준비를 중단한다. `candidates: None`만 기존 개별 조회를 요청한다.
- 후보 판본은 원본에서 확인한 참조다. 다음 실행의 권한이나 판본을 고정하지 않는다. 자식 실행과 재개 때 다시 `get_for_run`으로 정의를 읽고 정책과 연결을 검사한다. 고정 판본을 요구하는 앱은 호스트가 결정한 실행 키와 승인 범위를 자식 실행에서도 확인한다.
- 내장 MySQL 소스는 실행할 정의를 읽고, 후보가 있으면 키·판본·설명만 한 번에 추가로 읽는다. 메모리와 파일 소스는 한 번의 읽기에서 직접 후보 요약을 얻는다. 런타임은 다른 실행과 후보 캐시를 공유하지 않는다.

`AgentDir`의 버전은 JSON으로 바꾼 정의의 SHA-256이고, DB 저장소의 버전은 1부터 늘어나는 정수다.

### DB 저장소 {#agent-store}

```rust
pub trait AgentStore: AgentSource {
    fn create(&self, agent: CheckedAgent, by: &Author) -> …<StoredAgent>;
    fn update(&self, agent: CheckedAgent, expected: &str, by: &Author) -> …<StoredAgent>;
    fn delete(&self, key: &AgentKey, expected: &str, by: &Author) -> …<()>;
    fn list(&self, after: Option<&AgentKey>, limit: u32) -> …<Vec<StoredAgent>>;
    fn history(&self, key: &AgentKey, before: Option<&str>, limit: u32) -> …<Vec<AgentRevision>>;
    fn get_revision(&self, key: &AgentKey, revision: &str) -> …<Option<AgentRevision>>;
    fn active_revisions(&self, pins: &[(AgentKey, String)]) -> …<Vec<Option<StoredAgent>>>;
}
```

- `create`와 `update`는 [`AgentValidator::check`](#check) 또는 [`AgentValidator::check_with_candidates`](#validator)가 돌려준 `CheckedAgent`를 받는다. 반환된 `StoredAgent`에 저장한 정의와 판본이 있다.
- `expected`가 현재 버전과 다르면 `AGENT_REVISION_CONFLICT`를 돌려준다. 두 사람이 같은 정의를 고쳤을 때 나중 저장이 먼저 저장한 내용을 지우지 않는다.
- 이미 사용한 키는 삭제 후에도 `AGENT_ALREADY_EXISTS`를 돌려준다. 기억한 승인이 다른 Agent에 이전되는 일을 막는다. 파일과 앱 저장소에서도 같은 실행 키를 다른 주체에게 재할당하지 않는다. `list`와 `history`는 1~100건을 받는다. 목록은 키 오름차순, 이력은 버전 내림차순이다.
- `Store`와 별도의 트레이트로 둔다. `Store`를 직접 구현한 앱이 이 기능 때문에 코드를 고칠 필요가 없다.
- 소유자나 조직은 저장하지 않는다. 여러 조직이 쓰는 앱은 키에 조직을 포함하거나(`acme.devops`) 앱의 테이블로 `AgentSource`를 구현한다.

발행 권한이 필요한 곳에만 `AgentStore`를 직접 전달한다. 실행기에는 같은 저장소의 `Arc<dyn AgentSource>`를 전달해 정의 조회만 허용할 수 있다. 읽기 전용 소스에서 쓰기 핸들을 얻을 수 없다. [택배 접수 예제](../../examples/handbook/src/bin/parcel-archive.rs)는 두 핸들의 수명을 분리한다.

활성 상태인 여러 키의 지정 판본 본문이 필요하면 Rust의 `agents.active_revisions(&pins).await?` 또는 Python의 `await agents.active_revisions([("desk", "2"), ("guide", "1")])`를 쓴다. 각 입력 쌍에 같은 순서로 답하며, 반복한 입력도 유지한다. 키가 삭제됐거나 해당 판본이 없으면 그 자리는 `None`이다. 내장 MySQL은 한 문장에서 활성 상태와 정확한 판본을 함께 조회한다. 사용자 저장소의 기본 구현은 키별로 `get`과 필요할 때 `get_revision`을 호출하므로 여러 키가 같은 시점의 상태라는 보장은 없다.

변경 이력에서 특정 판본 하나를 읽으려면 앱이 먼저 이력 열람 권한을 확인한다. Rust에서는 `agents.get_revision(&key, "2").await?`, Python에서는 `await agents.get_revision(key, "2")`를 사용한다.

| 조회 결과 | 의미 |
|---|---|
| `AgentRevision`에 `spec`이 있다 | 그때 발행한 정의, 변경자와 변경 시각 |
| `AgentRevision`의 `spec`이 `None`이다 | 해당 판본에서 정의를 삭제했다 |
| 결과가 `None`이다 | 해당 키 또는 판본이 없다 |

메모리와 MySQL은 양의 십진수 형식의 판본을 직접 조회한다. 예를 들어 `"01"`은 입력 오류다. 사용자 저장소의 기본 구현은 `history`를 넘겨 가며 판본 문자열이 정확히 일치하는 행을 찾는다. 저장소가 단건 조회를 지원하면 `get_revision`을 재정의할 수 있다.

이전 판본을 읽어도 현재 정의와 승인 규칙은 바뀌지 않는다. 삭제 전 정의도 이력에서 열람할 수 있다. 실행에는 [정의 변경과 재검사 규칙](#changes)이 적용된다. [자료실 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/catalog-turns.rs)는 편집자가 이전 판본을 조회한 뒤 독자의 다음 작업에 새 판본이 쓰이는지 확인한다.

MySQL은 `0010_agents.sql`에 표 두 개를 추가한다. 키와 문자 집합은 `0009_agent_teams.sql`의 방식을 따른다.

| 표 | 열 |
| --- | --- |
| `st_agents` | `agent_key`(기본 키), `revision`, `spec` JSON, `updated_at`, `deleted_at` |
| `st_agent_revisions` | `agent_key`와 `revision`(기본 키), `spec` JSON(삭제는 NULL), `changed_by`, `changed_at` |

두 표는 한 트랜잭션에서 쓴다. 수정은 `UPDATE … WHERE agent_key = ? AND revision = ?`의 결과로 충돌을 판단한다.

## 4. 실행할 때 덧붙이기 {#layer}

`source_layer`는 `AgentSource`에서 읽은 정의에만 프로젝트 지침이나 최근 작업 요약을 더한다. 고정 Agent와 사용자 지정 `AgentResolver`를 함께 제어할 때는 [공통 실행 정책](#execution-policy)을 쓴다.

```rust
.source_layer(|start: RunStart, agent: StoredAgent| async move {
    let project = projects::of(start.scope()).await?;
    Ok(AgentLayer::new()
        .instruction(Instruction::new("project", project.instructions))
        .context_source(RecentRuns::in_threads(project.threads)))
})
```

```python
async def add_project(start: RunStart, agent: StoredAgent) -> AgentLayer:
    project = await projects.of(start.thread_id)
    return AgentLayer(
        instructions=[Instruction("project", project.instructions)],
        context_sources=[RecentRuns(project.threads)],
    )
```

`AgentLayer`는 지침, 도구, Toolset, Skill, `ContextSource`를 더하고 `model`과 `params`를 바꿀 수 있다. 정의에 있는 항목은 빼지 못한다. 같은 이름의 도구를 더하면 `Agent::builder`의 기존 검사가 오류를 낸다.

`AgentBuilder`를 직접 넘기지 않는 이유는 Python에 빌더가 없기 때문이다. 같은 값을 돌려주게 하면 두 언어의 동작이 같아진다.

### 담당자와 실행 기록 {#agent-instance}

같은 정의로 검토자 01과 02를 운영할 때 앱은 요청마다 허용한 담당자를 지정한다. `AgentInstanceId`는 앱이 발급한 키다. 정의나 모델이 이 값을 정하지 않는다.

```rust
let reviewer = AgentInstanceId::parse("reviewer-01")?;
let question = RunRequest::new(&thread, "reviewer")
    .agent_instance(&reviewer)
    .requested_by(&user)
    .message("어떤 자료가 더 필요하죠?");
let review = TaskRequest::new(&thread, "lead", &user, "request-2", "두 항목을 검토하세요.")
    .delegate_instance("reviewer", &reviewer);
```

- `RunRequest`와 `TaskRequest`의 `agent_instance`는 실행할 담당자, `delegate_instance`는 후보 키마다 지정한 담당자다. 위임할 수 있는 후보는 기존 규칙대로 검사한다. 부모의 담당자가 자식에게 자동으로 이어지지 않는다. 같은 정의의 두 담당자를 한 명단에 올릴 때는 각 후보에 고유한 Agent 키를 준다.
- 같은 대화의 같은 Agent 키는 첫 실행의 담당자를 유지한다. 처음에 담당자를 지정하지 않았어도 나중에 추가할 수 없다. 담당자를 바꿀 때는 접근 권한을 다시 확인하고 별도 대화를 시작한다. 공개 대화 기록은 방의 모든 참여자가 공유한다. 열람 범위가 다르면 대화도 나눈다.
- 담당자 변경으로 접수가 거절되면 오류 코드는 `INVALID_ARGUMENT`이다. Rust에서는 `error.is_instance_binding_conflict()`, Python에서는 `error.is_instance_binding_conflict`로 구분한다. 이 값은 접수 시점에 반환한 오류에만 있다. 오류 문구로 판단하지 않는다.
- 독립 업무는 같은 담당자에게 동시에 요청해도 각자 새 Task ID와 비공개 기록을 받는다. 동일한 요청 ID로 같은 입력을 다시 제출하면 앞의 업무에 연결된다. `TaskSnapshot.agent_instance`로 담당자를 확인한다. `instance_id`는 같은 팀 안에서 `followup_task`가 재사용할 기록의 주소다.
- 앱은 `RunStart::agent_instance()`와 요청자의 현재 권한, 팀과 대화 범위를 확인하고 `ContextSource`에서 허용한 자료만 돌려준다. 다른 업무의 비공개 이력은 가져오지 않는다. [두 조사 담당자 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/app-field-notes.rs)에서 세 번의 배정을 확인할 수 있다.
- 담당자를 비활성화하면 앱이 새 배정과 재개를 거절하고 필요한 작업을 중단한다. 하나의 Task를 중단해도 담당자의 다른 Task는 유지된다. 앱은 소유자나 테넌트, 접근 범위가 바뀔 때 기존 ID를 재사용하지 않는다. 모든 대화에 유효한 Grant도 해당 담당자로 한정된다.


### 한 번의 조립 안에서 자료 공유하기 {#assembly-data}

Rust에서 `AgentSource::get_for_run`은 `start.set_assembly_data(value)?`로 원 요청의 불변 자료 한 개를 전달할 수 있다. 정책과 레이어는 `start.assembly_data::<T>()`로, 동적 Toolset 공급자는 `request.start.assembly_data::<T>()`로 읽는다. 소스가 반환한 뒤에는 새 값을 쓸 수 없다.

SDK는 이 자료를 저장하지 않는다. 조립이 끝나면 보관한 `RunStart` 복사본에서도 조회 결과는 `None`이다. 동시 실행, 재시도, 승인 재개, 자식 Task는 각각 새 조립을 거친다. 자격과 허용 판정은 넣지 않는다. 연결·도구가 바뀌면 정책을 다시 검사하고 전송 직전에는 현재 권한을 확인한다.

### 사용자 지정 resolver에서 직접 조립하기 {#custom-resolver}

직접 조립해야 하는 앱은 Rust의 `catalog.assemble_for_resolver(&spec, &start).await?`로 `AgentBuilder`를 얻고, Python에서는 `await catalog.assemble_for_resolver(spec, start, layer=None)`로 Agent를 얻는다. 이 고급 경로는 도구 공급자를 호출할 수 있다. resolver는 호출 전에 앱에서 접근 권한을 확인해야 한다. 실행 엔진은 resolver가 Agent를 반환한 뒤에야 최종 자원을 검사할 수 있다.

보통은 `agent_source`를 등록하면 SDK가 연결 전 검사와 조립을 맡는다. `agent_source`와 `agent_resolver`를 동시에 등록하면 `build()`가 실패한다.

## 5. 검사와 실행 {#check}

| 시점 | 검사 |
| --- | --- |
| `AgentSpec::from_yaml`, `from_json` | 형식, 크기, 필드별 범위 |
| `catalog.check(&spec)` | 도구, Toolset, Skill, 별칭의 이름. 고른 항목의 이름 충돌 |
| `runtime.lookup_agent(key)` | 앱이 조회 권한을 확인한 뒤 저장된 정의와 버전을 읽는다. 실행 시와 같은 `limits.hook_timeout`과 키 검사를 적용한다. 키가 없으면 `None`을 돌려준다. |
| `validator.check(spec)` | 정의와 등록을 검사한 뒤 모델 제공자, 도구에 필요한 `data`, 엄격 모드의 권한 선언, 코드로 등록한 Agent와의 키 충돌, 하위 Agent의 존재를 확인한다. `CheckedAgent`를 돌려준다. |
| `RuntimeBuilder::build()` | `preloaded()`의 모든 정의를 `validator.check`와 같은 규칙으로 검사한다. 코드로 등록한 키를 `AgentSource`에서도 찾으면 실패한다. |
| 실행 시작, 재개, 인계 | 저장된 정의를 읽어 이름 검사부터 다시 한다. |

`validator.check`는 연결 함수를 부르거나 원격 MCP 서버에 접속하지 않는다. 요청자가 있어야 알 수 있는 문제는 실행할 때 드러난다.

### 공통 실행 정책 {#execution-policy}

`agent_policy(start, resources)`는 Agent를 선택한 뒤 모델과 도구를 사용하기 전에 실행 권한을 검사한다. [박물관 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/collection-access.rs)는 고정 안내원과 등록한 보관소 담당자에 같은 정책을 적용한다.

| 선택 경로 | 검사 시점 |
| --- | --- |
| 고정 Agent | 등록된 키로 선택하고 Toolset 목록을 읽거나 모델을 호출하기 전에 검사한다. |
| `AgentSource` | 정의의 자원을 먼저 검사한다. `source_layer`가 모델·도구·Skill 등을 추가하거나 바꾸면 동적 공급자를 호출하기 전에 다시 검사한다. 실제 연결이 결정되면 목록 조회 전에 변경된 자원을 검사한다. |
| 사용자 지정 `AgentResolver` | resolver가 반환한 Agent를 검사한다. resolver 안에서 이미 수행한 입출력의 권한은 앱이 확인한다. |
| Rust의 `invoke_tool` | 모델 없는 `tool_only()` Agent도 위와 같은 검사 대상이다. `resources.model`은 `None`이고 `start.tool_invocation()`에서 요청한 도구를 확인한다. |

한 번의 조립에서 같은 자원 조합은 한 번만 검사한다. 인계한 모델이 현재 모델과 다르면 두 모델 모두 검사한다. 승인 재개, 재시도, 자식 Task는 각각 새로 검사한다. `limits.hook_timeout`, 취소, 패닉 처리는 공통 실행 경계에 적용된다. 권한을 얻어도 실제 전송 때 도구별 승인, 동의와 철회 검사가 여전히 필요하다.

### 워커 없이 발행하기 {#validator}

Rust 편집기는 실행 워커와 같은 모델 제공자, Catalog, 정적 Agent, 도구 데이터와 권한 선언 규칙을 등록한다. `build_validator()`는 실행 저장소 없이 검증기를 만든다. 이미 실행 중인 앱에서는 `runtime.validator()?`로 등록을 재사용한다.

```rust
let validator = Runtime::builder()
    .catalog(catalog)
    .model_provider(provider)
    .build_validator()
    .await?;
let checked = validator.check_with_candidates(spec, direct).await?;
app.may_use(&editor, checked.resources())?;
let saved = agents.create(checked, &editor.author()).await?;
```

`direct`는 앱이 권한과 판본을 확인한 [동적 직접 후보](#candidate-batch)의 전체 목록이다. 해당 발행에서 후보별 소스 조회를 생략한다. 빈 목록도 그대로 검사하며, 누락·중복·여분 항목이 있으면 실패한다. 후보를 소스에서 개별 조회할 때는 `validator.check(spec).await?`를 쓴다. [인쇄소 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/print-catalog.rs)에서 워커 기동이나 모델 호출 없이 두 정의를 발행한다.

여러 워커가 같은 배포판을 설치할 때는 판본별로 다른 키를 정하고, 허용한 정의를 모두 검증한 뒤 묶어서 설치한다.

```rust
let installed = agents.install(vec![press, desk], &publisher).await?;
```

`AgentStore::install`은 입력 순서를 유지하고 같은 키와 내용이 이미 있으면 그 판본을 돌려준다. 중복 키, 내용이 다른 기존 판본, 폐기한 키는 저장 전에 거절한다. MySQL 구현은 기존 판본을 최대 64개씩 읽는다. 동시에 다른 워커가 먼저 만들면 저장된 본문까지 비교한다.

저장은 키마다 독립적이다. 생성 도중 취소되거나 저장소에 장애가 나면 일부 판본이 남을 수 있다. 같은 입력으로 재시도하고, 모두 성공한 뒤에만 앱의 활성 참조를 교체한다. [저장 직후 응답 유실 시험](../../crates/stonetread/tests/definition_install/lost_receipt.rs)은 같은 판본을 중복 생성하지 않는지 확인한다.

### 선언, 등록, 실행에서 본 자원 {#resources}

Rust와 Python은 `AgentResources`로 자원 요구 사항을 보여 준다. 접근 허용 여부와 실제 호출 기록은 별도로 확인한다.

| 시점 | 얻는 방법 | 의미 |
|---|---|---|
| 선언 | `spec.declared_resources()` | 사용자가 적은 도구, Skill, 모델 별칭과 하위 Agent 참조 |
| 등록 확인 | `catalog.check(&spec)?`, `checked.resources()` | 모델 별칭과 도구 그룹을 풀고 Skill의 도구도 합친 요구 사항 |
| 이번 실행 | `agent_policy(start, resources)` | 인계한 모델, 레이어와 실제 연결을 반영한 자원. 모델이 없는 실행에서 `model`은 `None`이다. |

`catalog.tool_requirements(&spec)?`는 연결을 열거나 Skill을 활성화하지 않는다. 검증을 통과한 모든 `CheckedAgent`는 출처를 보존한다. Rust의 `checked.tool_requirements()`는 `&ToolRequirements`를 곧바로 돌려주며 Python은 동일한 내용의 사전을 돌려준다. 실행 조립은 정책에 필요한 합집합만 계산한다. `resources`는 합집합이고 `defaults`와 `by_skill`은 각각의 출처를 유지한다. 두 Skill과 기본 설정에 동시에 속한 도구라면 세 곳에 모두 나타난다.

`members`에 제공자 이름이 없으면 해당 도구 묶음을 선택하지 않은 것이다. `ToolsetSelection::Selected`의 빈 집합은 도구를 하나도 고르지 않은 상태다. `ToolsetSelection::All`은 제공자가 허용한 전체 범위를 요청한다. 제한된 허용 목록을 검사할 때 `allows_only`는 전체 선택을 거절한다. 등록된 모든 멤버를 호스트가 확인할 수 있을 때만 전체 선택을 별도로 허용한다.

[자료실 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/src/bin/library-counter.rs)처럼 허용한 멤버만 검사할 수 있다.

```rust
let allowed = resources.members.get("books").is_some_and(|books| {
    books.allows_only(|member| matches!(member, "find" | "lend"))
});
```

Python은 같은 정보를 타입이 지정된 사전으로 제공한다.

```python
resources = checked.resources()
books = resources["members"].get("books")
allowed = (books is not None and books["kind"] == "selected"
           and set(books["members"]) <= {"find", "lend"})
```

#### 0.5로 전환하기

- Rust에서 이전 `AgentUses` 타입을 `AgentResources`로 바꾼다. Rust와 Python 모두 기존 `uses()`를 입력 정의에서는 `declared_resources()`, 검증 결과에서는 `resources()`로 교체한다.
- 요약 JSON의 `members` 값은 이전 `null`과 배열에서 각각 `{"kind":"all"}`, `{"kind":"selected","members":[]}` 형태로 바뀐다. 도구 묶음 이름은 `members`의 키, 확정한 연결 ID는 `connections`와 `local_connections`의 값에서 얻는다. Rust는 `toolsets()`와 `connection_ids()`를 제공한다. 따로 저장하던 요약 필드 `toolsets`와 `accounts`는 제거했다.
- YAML의 `account`는 사용자 입력이므로 `selectors`에만 나타난다. `connections`는 도구 묶음별로, `local_connections`는 로컬 도구별로 호스트가 실제로 결정한 연결만 담는다. 두 종류의 이름이 같아도 연결을 각각 확인할 수 있다. 예전 요약이 저장돼 있다면 검증된 원래 정의에서 다시 계산한다. 입력 형식과 저장한 Agent 판본, 도구 호출, 승인 및 동의의 식별 규칙은 그대로다.

### 실행 중에 정의가 바뀌면 {#changes}

| 상황 | 결과 |
| --- | --- |
| 실행 중에 정의를 고쳤다. | 이번 실행은 시작할 때의 내용으로 끝낸다. |
| 승인을 기다리는 동안 다른 부분을 고쳤다. | 승인하면 도구를 실행한다. |
| 승인을 기다리는 동안 그 도구를 뺐다. | 승인해도 실행하지 않는다. 모델에는 더 이상 쓸 수 없는 도구라고 알린다. |
| 승인을 기다리는 동안 정의를 삭제했다. | 실행하지 않는다. 재개한 실행이 `AGENT_NOT_FOUND`로 끝난다. |
| 워커가 멈춰 다른 워커가 인계했다. | 지침과 모델은 저장된 기록을 쓴다. 정의에서 빠진 도구는 실행하지 않는다. |

이미 실행 중인 Run으로 병합된 메시지는 그 Run의 설정을 쓴다. 인계 전에 접수된 자식의 결과는 회수한다. 초기 버전은 `AgentSnapshot.definition_revision`에, 재조립한 버전은 실행 시도별 디버그 로그에 남는다.

## 6. 모델 제공자 이름을 엄격하게 확인하기 {#strict-models}

`office:example-model`를 `officee:example-model`로 잘못 적으면 0.1.x에서는 오류가 나지 않는다. 첫 번째로 등록한 제공자에게 `officee:example-model`라는 모델 이름을 그대로 보낸다. 인계하는 워커에 제공자가 없을 때도 마찬가지다.

| 모델 문자열 | 0.1.x | 0.2.0 |
| --- | --- | --- |
| `office:example-model`, `office` 등록됨 | `office` | 같음 |
| `officee:example-model`, `officee` 없음 | 첫 번째 제공자 | 오류 |
| `example-model` | 첫 번째 제공자 | 같음 |
| `scripted`처럼 제공자의 이름과 같음 | 그 제공자 | 같음 |
| `qwen3:8b`처럼 모델 이름에 콜론이 있음 | 첫 번째 제공자 | 오류. `ollama:qwen3:8b`로 쓴다. |

`ModelRegistry::resolve`에 `ModelError::UnknownProvider`를 추가하고 실행은 `MODEL_FAILED`로 끝낸다. `RuntimeBuilder::build()`는 코드로 등록한 Agent의 모델도 미리 확인한다. 실행 기록에는 이미 `제공자:모델` 형태로 저장하므로 기존 기록을 바꿀 필요가 없다.

## 7. HTTP API에서 쓰기 {#http}

프레임워크는 HTTP 경로를 만들지 않는다. 앱은 로그인과 권한을 확인하고 아래 함수를 부른다.

```rust
async fn create_agent(State(app): State<App>, user: User, body: Bytes) -> Result<Json<StoredAgent>> {
    app.require_agent_editor(&user)?;
    let spec = AgentSpec::from_json(&body)?;
    let checked = app.runtime.validator()?.check(spec).await?;
    app.may_use(&user, checked.resources())?;
    Ok(Json(app.agents.create(checked, &user.author()).await?))
}
```

```python
@app.post("/agents")
async def create_agent(request: Request, user: CurrentUser) -> dict[str, Any]:
    user.require_agent_editor()
    spec = AgentSpec.from_json(await request.body())
    validator = await runtime.validator()
    checked = await validator.check(spec)
    user.require_tools(checked.resources())
    return (await agents.create(checked, by=user.id)).to_dict()


@app.post("/threads/{thread_id}/runs")
async def start_run(thread_id: str, body: NewRun, user: CurrentUser) -> dict[str, str]:
    user.require_thread(thread_id)
    user.require_agent(body.agent)
    run = await runtime.run(thread_id, body.agent, requested_by=user.id, messages=body.messages)
    return {"run_id": run.run_id}
```

앱은 게시 전에 [등록을 확인한 자원](#resources)을 검사한다. 중복 키 검사가 필요하면 이미 변환된 dict 대신 크기를 제한한 원문을 파싱한다.

인계 시 `RunStart::restored_model()`과 Python의 `start.restored_model`로 기존 모델을 확인할 수 있다. 최신 정의와 모델이 다르면 원래 실행의 모델도 권한 검사를 거친다.

실행 권한을 결정하는 Rust `agent_policy`는 허용 시 `Ok(())`, 거절 시 `Err(ResolveError)`를 돌려준다. Python에서는 `True`로 허용하고 `False`로 거절한다. SDK가 `agent_source`에서 읽은 역할을 조립하면 공급자에 연결하기 전에 검사한다. 고정 Agent와 사용자 정의 resolver의 결과는 실행 직전에 검사한다. resolver 내부의 외부 호출은 앱이 직접 인가한다. 복구한 모델, 앱이 추가한 구성, 연결 시 선택된 계정이 달라지면 실행 전 다시 검사한다. 콜백은 여러 번 호출돼도 같은 권한 판단을 할 수 있어야 한다. 최종 도구 호출은 별도로 Runtime의 `gate`를 거친다.

## 8. Python {#python}

정의의 해석, 검사, 조립은 Rust에 한 번만 구현한다. Python은 값을 넘기고 결과를 받는다.

```python
from stonetread import AgentCatalog, AgentResources, RunStart, Runtime
from stonetread.definition import AgentDir

async def authorize(start: RunStart, resources: AgentResources) -> bool:
    if start.requested_by is None:
        return False
    return await permissions.allow(start.requested_by, start.agent, resources)

catalog = AgentCatalog(
    tools=[restart_service],
    toolsets=[grafana],
    toolset_providers={"github": connect_github},
    skills=load_skills_from_dir("skills"),
    models={"balanced": ("office", "example-model")},
)
runtime = Runtime(
    store=store,
    model_providers=[office],
    catalog=catalog,
    agent_source=AgentDir("agents"),
    source_layer=add_project,
    agent_policy=authorize,
)
```

- `agent_policy`, `connect_github`과 `source_layer`는 일반 함수와 `async` 함수를 모두 받는다. 위 예제의 `permissions.allow`는 앱의 접근 정책이다.
- `agent_policy`는 고정 Agent, `agent_source`, `agent_resolver`에 공통으로 적용한다. `source_layer`는 `agent_source`로 읽은 정의에만 적용한다.
- `await catalog.assemble_for_resolver(spec, start, layer=None)`는 직접 구현한 resolver에서 쓰는 고급 API다. 이 도우미가 공급자에 연결하기 전에 호출자가 접근 권한을 확인해야 한다.
- 앱이 만드는 `AgentSource`는 `async def get(self, key: str) -> StoredAgent | None`을 구현한다. `async def get_for_run(self, start: RunStart) -> RunDefinition | None`을 추가하면 직접 후보를 함께 제공할 수 있다. 예를 들어 `RunDefinition(desk, [CandidateRef("guide", "1", "안내")])`를 반환한다.
- 검사 오류는 `AgentSpecError`로 나오고 `issues` 목록을 가진다.

## 구현 범위와 검증 기준 {#phases}

아래 기호는 작업을 나눈 단위다. SDK의 공개 경로는 위 사용 예를 따른다.

| PR | 내용 | 먼저 끝나야 하는 것 |
| --- | --- | --- |
| A1, A2, A3 | [ag-ui alpha.4와 A2UI](ag-ui-a2ui-upgrade.md) | A1은 없음. A3의 YAML 예제는 B3 |
| [B1](#phase-b1) | 모델 제공자 이름 확인 | 없음 |
| [B2](#phase-b2) | `AgentSpec`, `Catalog`, `AgentDir` | 없음 |
| [B3](#phase-b3) | Runtime 연결과 실행 경로 | B1, B2 |
| [B4](#phase-b4) | Python API | B3 |
| [B5](#phase-b5) | MySQL과 메모리 저장소 | B3 |
| [B6](#phase-b6) | 로컬 메신저 적용 | B5, A1 |

### B1. 모델 제공자 이름 확인 {#phase-b1}

| 위치 | 변경 |
| --- | --- |
| `crates/stonetread-core/src/model.rs` | `ModelError::UnknownProvider`, `ModelRegistry::resolve`의 판단과 단위 테스트 |
| `crates/stonetread/src/builder.rs` | `build()`에서 코드로 등록한 Agent와 요약 모델을 확인 |
| `crates/stonetread-py/python/stonetread/_errors.py`, `tests/parity.toml` | 오류 변환과 같은 시나리오 |

**완료 조건:** [표](#strict-models)의 다섯 경우를 Rust와 Python에서 확인한다. 제공자를 빼고 재시작한 워커가 실행을 인계하면 다른 제공자로 요청을 보내지 않고 실패한다.

### B2. 정의와 Catalog {#phase-b2}

| 위치 | 변경 |
| --- | --- |
| `crates/stonetread-core/src/skill.rs` | `yaml_to_json`을 공유한다. 별칭 거절과 크기 제한은 정의를 읽을 때만 적용하고 Skill의 동작은 바꾸지 않는다. |
| `crates/stonetread-core/src/definition/` (새 모듈) | `spec.rs`, `catalog.rs`, `mod.rs`, `narrow.rs`. 파일 읽기는 SDK의 `definition/directory.rs` |
| `crates/stonetread-core/src/tool.rs` | `require_approval()` |
| `crates/stonetread-core/src/lib.rs`, `crates/stonetread/src/lib.rs` | 공개 항목 |

정의 파싱에는 새 외부 의존성이 필요 없다. `serde_path_to_error`, `yaml-rust2`, `sha2`가 core에 이미 있다.

**완료 조건:**

- YAML과 JSON으로 쓴 같은 정의가 같은 `AgentSpec`이 된다.
- 모르는 필드, 틀린 타입, 중복 키, 별칭, 크기 초과, 폴더 밖의 파일, 심볼릭 링크를 각각 거절한다.
- 이름이 두 군데 틀리면 두 위치가 모두 나온다.
- [좁히기 표](#narrowing)의 각 경우에 실제 `PermissionDecision`을 확인한다. Toolset에도 같은 테스트를 한다.

### B3. 실행 경로 {#phase-b3}

| 위치 | 변경 |
| --- | --- |
| `crates/stonetread/src/builder.rs` | `catalog`, `agent_source`, `source_layer`. 함께 쓸 수 없는 설정과 `agent_resolver`의 두 번째 등록을 거절 |
| `crates/stonetread/src/definition.rs` | `validator.check`, `catalog` |
| `crates/stonetread/src/definition.rs` (새 파일) | `AgentSource`, `Catalog`, `AgentLayer`를 합치는 내부 `AgentResolver` |
| `crates/stonetread-core/src/agent/snapshot.rs` | `AgentSnapshot::definition_revision: Option<String>`. `serde(default)`로 기존 기록을 읽는다. |
| `crates/stonetread-engine/src/assemble/prepare.rs` | 버전과 호출 한도를 기록하고 인계 시 새 위임 대상을 제한한다. |

내부 `AgentResolver`가 만든 Agent에서 버전을 꺼낼 수 있도록 `Agent`에 공개하지 않는 필드를 둔다.

**완료 조건:**

- 실행 중인 Runtime에 정의를 추가하고 고치면 다음 실행부터 적용된다.
- [정의가 바뀌는 다섯 경우](#changes)를 모두 테스트한다. 인계는 `loop_takeovers`의 방식으로 확인한다.
- 민수의 요청을 지영이 승인해도 민수의 연결로 실행된다. 재개하는 사이 연결이 바뀌면 실행하지 않는다.
- 연결 함수가 멈추거나 패닉을 일으켜도 해당 실행만 실패한다.
- `./scripts/check engine`을 MySQL과 함께 실행한다.
- `examples/handbook`에 YAML 정의로 실행하는 예제를 추가하고 [Agent 문서](../components/agents.mdx)에 연결한다.

### B4. Python API {#phase-b4}

| 위치 | 변경 |
| --- | --- |
| `crates/stonetread-py/src/definition.rs` (새 파일) | `AgentSpec`, `Catalog`, `AgentLayer`, `AgentDir`, `CheckedAgent`, `StoredAgent` |
| `crates/stonetread-py/src/definition.rs`와 `bridge.rs` | 연결 함수, `source_layer`, `AgentSource.get`의 호출 |
| `crates/stonetread-py/src/runtime.rs`, `python/stonetread/_runtime.py` | 새 설정과 `validator.check` |
| `python/stonetread/_native.pyi`, `_errors.py`, `tests/parity.toml` | 타입, 오류, 같은 시나리오 목록 |

**완료 조건:** B2와 B3의 시나리오가 Python에도 있다. `./scripts/check python`과 free-threaded 3.14t 검사를 통과한다.

### B5. DB 저장소 {#phase-b5}

| 위치 | 변경 |
| --- | --- |
| `crates/stonetread-core/src/definition/store.rs` | `AgentStore`, `AgentRevision` |
| `crates/stonetread-core/src/error.rs` | `AGENT_ALREADY_EXISTS`, `AGENT_REVISION_CONFLICT` |
| `crates/stonetread-store/migrations/0010_agents.sql` | 표 두 개 |
| `crates/stonetread-store/src/agents.rs`, `src/mysql/agents.rs` | 구현 |
| `crates/stonetread/tests/definitions.rs` | 두 저장소가 함께 쓰는 시나리오 |

**완료 조건:** 두 저장소의 결과가 같다. 두 연결이 같은 버전을 동시에 고치면 하나만 성공한다. 0009까지 적용한 DB에서 업그레이드한다. 두 프로세스를 띄워 한쪽에서 만든 Agent를 다른 쪽에서 실행한다. Python에서도 같은 API를 쓴다.

### B6. 로컬 메신저 적용 {#phase-b6}

독립적인 메신저 예제에서 적용했다. 연구 노트는 `AgentDir`로 YAML과 지침을 읽고, 대화방은 하나의 템플릿에서 두 실행 키를 만들어 MySQL에 한 번만 게시한다. 재시작할 때 기존 게시본을 덮어쓰지 않는다. 서버가 정한 모델 별칭과 인스턴스별 지침을 사용한다. 외부 계정은 이 로컬 앱에서 연결하지 않는다. 커넥터는 SDK 테스트에서 계정 교체와 승인 재개를 검증한다.

## 0.1.x에서 전환하기 {#migration}

| 변경 | 해야 할 일 |
| --- | --- |
| `ag-ui` 버전 | 앱의 `ag-ui`를 `=1.0.0-alpha.4`로 맞춘다. |
| 등록하지 않은 제공자 이름 | 시작할 때 오류가 나면 제공자를 등록하거나 이름을 고친다. 콜론이 있는 모델 이름에는 제공자를 앞에 붙인다. |
| `AgentSnapshot` 직접 생성 | `definition_revision`과 `tool_budget`을 초기화한다. 기존 저장본은 두 필드가 없어도 읽을 수 있다. |
| `ModelError` 패턴 매칭 | 명시한 제공자가 없을 때 반환하는 `UnknownProvider`를 처리한다. |
| `Frame.event` | [Rust 전환 예](ag-ui-a2ui-upgrade.md#unknown-events-migration)를 따른다. Python은 그대로다. |
| `agent_resolver`를 두 번 등록 | 0.1.x는 마지막 것만 쓴다. 개발 버전에서는 하나만 등록한다. |

`Agent::builder`, `AgentResolver`, 기존 예제는 그대로 쓸 수 있다. 기존 앱이 YAML로 옮겨야 할 의무는 없다.

## 보존할 동작 {#preserve}

- 엔진의 입력 경계와 승인 재검사를 유지한다. 목록은 `docs/development/invariants.md`에 있다. 정의는 `Agent`를 만드는 데까지만 관여한다.
- SDK가 구현한 검사를 Python에서 다시 구현하지 않는다.
- 이미 배포한 마이그레이션을 고치지 않는다.
- 정의가 없는 앱의 실행 경로에 DB 조회를 추가하지 않는다.

## 저장한 에이전트 실행 {#saved-runs}

앱은 요청자의 대화 접근 권한과 실행할 정의를 확인한 뒤 Runtime에 실행을 요청한다. 실행 ID로 상태를 조회하거나 질문에 답할 때도 같은 권한을 검사한다. 편집 화면의 테스트 실행은 실제 대화와 권한을 분리한다.

## 이번 범위 밖 {#out-of-scope}

- 모든 대화에서 특정 Agent의 실행을 찾는 조회. `RunQuery`는 대화나 독립 작업을 지정해야 한다.

### 그 밖의 항목 {#later}

- 정의 사이의 상속과 템플릿 변수
- 실행마다 특정 버전의 정의를 고르는 기능
- 사용자가 만든 Skill을 DB에서 찾는 기능. 지금은 `source_layer`에서 `Skill::builder(..).loader(..)`로 추가한다.
- 파일 변경 감지. `AgentDir::reload`를 앱이 부른다.

# Skill, SkillToolset & Toolset

`Skill`은 모델이 읽을 업무 지침이다. `Toolset`은 모델에 제공할 도구 목록, 계정, 실행 정책을 묶는다. 회의록 작성 지침은 Skill로, 외부 문서 서비스의 조회·작성 기능은 Toolset으로 제공할 수 있다.

## SkillToolset 활성화 {#스킬을-읽은-뒤에만-도구-공개하기}

여러 Skill이 같은 도구를 쓰면 구현을 한 번 등록한다. Rust와 Python 모두 `tool_refs`로 로컬 이름이나 `calendar__next_slot` 같은 멤버 이름을 참조한다. 모델은 여러 Skill이 공유하는 도구를 한 번만 받는다.

- Catalog는 `tool`, `tool_group`, `toolset`, `toolset_provider`로 구현을 등록한다. 정의의 `tools`와 `toolsets`에 지정한 기본 도구는 해당 이름을 참조하는 Skill의 활성 상태와 관계없이 보인다.
- 호스트는 `.skill_only("calendar")`로 등록한 이름을 Skill 전용으로 제한할 수 있다. Python에서는 `skill_only=["calendar"]`로 쓴다. 일반 정의가 이 이름을 기본 도구나 기본 Toolset으로 선택하면 검증에 실패한다. 호스트가 관리하는 이 설정은 Agent YAML에 들어가지 않는다.
- 고정 Agent의 `.tool()`과 `.toolset()`은 기본으로 노출된다. Skill에서만 사용할 구현은 같은 빌더의 `skill_only`로 제한한다. Toolset에서 일부 멤버를 기본 도구로 쓰고 나머지를 Skill에서 선택하는 경우는 Catalog에서 명시적인 멤버 목록으로 정의한다.
- 한 Skill이 구현을 직접 소유할 때만 `SkillToolset`에 묶는다. Rust는 `.skill(binding)`, Python은 `skills=[binding]`으로 등록한다.

[편집국 예제](../../examples/handbook/src/bin/press-desk.rs)에서 로컬 도구, 공유 Toolset과 동적 공급자를 조합하고 발행을 승인한다.

| 활성화 경로 | 연결한 도구가 처음 보이는 시점 |
| --- | --- |
| 모델이 `read_skill`로 본문을 성공적으로 읽음 | 다음 모델 요청. 읽기와 같은 응답에서 모델이 추측해 호출한 전용 도구는 실행되지 않는다. |
| 앱이 run 요청에서 Skill을 선택 | 해당 run의 첫 요청 |
| Skill을 미리 싣도록 등록 | 이 Agent가 수행하는 run의 첫 요청 |

노출 상태는 run마다 관리한다. 승인 답변을 이어받는 run은 원래 호출의 Skill 연결과 내용 지문을 재확인한다. Skill을 읽어 도구가 보이더라도, 실행할 때는 해당 도구와 Runtime의 호출 정책을 확인한다. [Skill & SkillToolset](../components/skills.mdx)

여러 버전의 워커가 같은 저장소를 사용한다면 먼저 모든 워커를 업그레이드한 뒤 MCP 멤버를 이름으로 선택하는 스킬을 배포한다. 이전 워커는 저장된 Skill의 개별 MCP 멤버 선택을 해석하지 못하고, 인계 시 자신의 일반 Toolset으로 그 멤버를 공개할 수 있다.

## 한눈에

| 등록 대상 | Agent 구성 방법 | 모델이 받는 것 |
| --- | --- | --- |
| 일반 Skill | 코드로 본문 등록, 디렉터리 로드 또는 지연 로더 | 이름과 설명. 본문과 첨부 자료는 필요할 때 도구로 읽는다. |
| 미리 싣거나 선택한 Skill | Skill의 `preload` 또는 run의 Skill 목록 | 지침에 포함된 본문 |
| 일반 Toolset | Agent에 등록 | run 시작 시 고정한 도구의 이름·설명·입력 스키마 |
| 여러 Skill이 선택하는 도구 | 앱이 후보를 등록하고 Skill마다 이름을 선택 | 활성 Skill들이 선택한 도구의 합집합 |
| Skill에 연결한 Toolset | `SkillToolset`에 등록 | 같은 방식으로 목록을 고정하고, Skill이 활성화되면 해당 도구를 공개 |

## Skill {#스킬}

### Skill 패키지 {#스킬이란}

디스크 패키지의 `SKILL.md`에는 YAML 머리말의 `name`·`description`과 Markdown 본문이 있다. 이름은 패키지 디렉터리 이름과 같아야 한다. 소문자 ASCII 영문자·숫자·하이픈으로 최대 64자, 설명은 최대 1,024자다. 정적 본문과 설명은 공백만으로 구성할 수 없다. 본문과 첨부 텍스트 파일은 각각 256 KiB까지 허용한다.

`Skill::from_dir` 또는 `Skill.from_dir`는 패키지 하나를 읽는다. 첨부 파일은 디렉터리 안의 UTF-8 텍스트만 목록에 올리고 숨김 항목과 심볼릭 링크를 건너뛴다. `scripts/`의 텍스트는 읽을 수 있다. 파일을 실행하는 기능은 제공하지 않는다. `front_matter`는 이름과 설명 외의 메타데이터를 보존한다. `allowed-tools` 같은 값으로 도구를 등록하거나 권한을 변경할 수는 없다.

`Skill::from_document`와 `Skill.from_document`는 같은 형식의 원문과 첨부 파일 목록을 메모리에서 검증한다. 첨부 경로는 `/`로 나눈 상대 경로다. 숨김 항목, 빈 경로 조각, 역슬래시, 콜론, 제어 문자, 중복 경로, 같은 이름의 파일과 디렉터리, 최상위 `SKILL.md`의 재등록은 거부한다. 본문과 첨부 파일 하나의 상한은 각각 256 KiB다. 등록 이름이 원문과 다르면 검증한 Skill에 `with_name`을 적용한다. [산책로 안내 예제](../components/skills.mdx)

`load_skills_from_dir`는 바로 아래의 패키지 디렉터리를 이름순으로 로드한다. 숨김·링크 디렉터리와 `SKILL.md` 없는 디렉터리는 건너뛴다. 잘못 작성된 패키지가 있으면 해당 경로를 담은 오류를 반환한다.

### 본문 승인과 버전 확인 {#skill-approval}

승인 조건은 앱이 등록할 때 지정한다. `SKILL.md`의 머리말은 조건을 바꾸지 못한다. 이름과 설명은 처음부터 모델에 노출된다. 앱이 직접 선택한 Skill은 승인 질문 없이 첫 요청에 들어가므로 선택 권한을 앱에서 검사한다. 미리 싣기와 승인은 함께 등록할 수 없다.

| 시점 | 처리 |
| --- | --- |
| 첫 읽기 | 이름과 파일 경로를 먼저 검사한다. `read_skill`에서 선언과 Runtime gate의 승인 조건을 합친다. 거절하면 본문과 첨부를 반환하지 않는다. |
| 파일과 전용 도구 | 승인 선언 또는 Runtime gate가 있는 Skill은 활성화되기 전까지 첨부를 열 수 없다. `read_skill_file`로 승인을 요청할 수 없다. |
| 재개 또는 인계 | 성공한 읽기 결과를 기록한 run과 호출의 결과 순번을 대조한다. 본문·첨부, 설명, 승인 선언, 바인딩과 실행 대상이 일치하는 활성화만 복원한다. 연결된 도구가 없는 경우도 같다. |
| 다음 독립 실행 | `pin_content`가 있으면 정적 본문과 첨부 경로·내용까지 포함한 지문의 앞 32자리를 기억 키에 붙인다. 설정과 무관하게 대기 중인 승인은 원래 버전에만 쓴다. |

승인이 필요한 지연 로더는 앱이 지정한 불변 `revision`을 읽는다. 첫 승인 전에 로더를 부르지 않는다. 결과 본문을 자르기 전에 전체 지문을 저장해 재개와 인계에서 비교한다. Runtime이 같은 실행에서 재승인을 요구하면 이미 읽은 지문까지 대조한다. 개정마다 새로 묻는 앱은 기억 키에 개정 ID를 넣는다. [Rust·Python 예제](../components/skills.mdx)

### 필요할 때 읽는다

새 실행을 준비할 때 Agent에 연결한 Skill 중 하나라도 읽을 수 있는 첨부 텍스트 파일이 있으면 `read_skill_file`을 등록한다. 지연 로더는 목록을 준비할 때 실행하지 않는다. 두 읽기 도구의 이름은 첨부 유무와 무관하게 예약되며, 인계할 때는 저장한 실행의 도구 목록과 접근 조건을 다시 확인한다.

| 요청 | 모델에 제공하는 결과 |
| --- | --- |
| `read_skill({"name": "meeting-notes"})` | 본문, 첨부 파일 경로 목록, 내용 지문 |
| `read_skill_file({"name": "meeting-notes", "path": "references/format.md"})` | 목록에 있는 텍스트 파일의 내용 |
| 존재하지 않는 Skill·파일 요청 또는 지연 로더 실패 | 도구 결과에 오류를 전달하고 run을 계속한다. 같은 워커가 처리하는 run에서 두 번째로 찾지 못하면 탐색을 멈추라는 안내를 준다. |

지문은 본문과 첨부 파일에서 계산한 SHA-256이다. 정적 Skill은 Agent 스냅샷에 시작 시점 지문을 기록한다. 승인 선언과 Runtime gate가 모두 없는 Skill의 읽기 지문이 시작 지문과 다르면 `read_skill` 결과에 `changed_since_start: true`가 들어간다. 지연 로더는 실제로 본문을 읽기 전에 지문이 없을 수 있다. 선택하거나 미리 실은 본문도 run 스냅샷에 보존된다.

### Skill 등록과 선택 {#쓰는-모양}

모든 run에서 쓰는 짧은 규칙은 미리 실을 수 있다. DB에서 읽는 지연 로더에는 이름과 설명을 먼저 등록하고, 본문이 필요할 때 콜백을 실행한다. 지연 로더와 미리 싣기는 함께 지정할 수 없다. 요청에서 Agent에 없는 Skill을 선택하면 해당 run은 `SKILL_NOT_FOUND`로 실패한다. [Skill & SkillToolset](../components/skills.mdx)

### 앱에서 관리하는 Skill {#앱에서-관리하는-스킬}

`AgentResolver`에서 앱 기본 Skill과 사용자가 추가한 Skill을 합칠 수 있다. 이름이 겹치면 앱이 사용할 버전을 선택해 하나만 등록한다. Skill을 수정할 권한과 Skill의 출처도 앱이 관리한다. [회의 도우미 예제](../examples/skills-and-toolsets.md#agent에-스킬을-붙이기)

## Toolset {#toolset}

Rust 서비스의 메서드를 묶는 [`#[toolset]`](../components/tools.mdx#local-toolset)은 `.tool_group(...)`으로 등록하고 로컬에서 실행한다.
이 절의 `Toolset`은 `.toolset(...)`으로 등록하며 실행 시 외부 목록을 조회한다.
두 방식 모두 `그룹__도구` 형태의 공개명을 사용할 수 있다. Skill에서는 등록한 전체 이름을 사용한다.
[로컬 그룹에서 일부만 공개하기](../examples/tools.md#local-toolset-skill)

### Toolset의 도구와 계정 {#toolset이란}

외부 도구는 `{toolset}__{tool}`으로 노출된다. 예를 들어 `carrier__track_parcel`은 `carrier` 계정 설정으로 배송 서버의 `track_parcel`을 호출한다. Agent 스냅샷에는 이번 run이 사용할 목록과 계정 이름표가 들어간다. 앱은 토큰을 보관하고 목록 조회·실제 호출에 필요한 자격 증명을 제공한다.

### `Toolset` trait

| Rust 메서드 | 역할 |
| --- | --- |
| `name`, `account`, `account_owner`, `target` | 도구 이름에 붙일 접두사, 인증 연결 ID와 소유자, 고정 실행 대상 |
| `list_tools` | `RunStart`를 받아 `ToolsetListing` 반환 |
| `gate` | `ToolsetTool`, 검증한 인자와 `ToolContext`를 받아 호출 전 실행 조건 결정. 기본값은 승인 요청 |
| `call` | 선택된 도구와 인자, `ToolContext`로 실행하고 `ToolsetOutput` 또는 `ToolsetCallError` 반환 |

작업별 목록은 `list_tools`에 전달된 `start.team()`에서 원 대화, 루트 Task, 대상 Task와 실행 인스턴스를 구분한다. 같은 인스턴스에서 후속 Task를 실행하면 대상 Task ID가 달라진다. 일반 대화와 팀에 속하지 않은 단독 실행에서는 `None`이다. `RunStart`에는 지시나 모델 답변을 추가하지 않는다.

앱은 요청자와 현재 권한을 대조해 목록을 고르고, 호출 시에도 `ToolContext::team()`과 대상 권한을 확인한다. Python의 실행 준비 콜백에서는 `start.team`, 도구에서는 `ctx.team`을 사용한다. [열람실 예제](../../examples/handbook/src/bin/visit-request.rs)에서는 원래 열람실 업무인지 확인한 뒤 안내 문구를 추가한다.

Rust와 Python에서는 HTTP 서버 연결에 `McpToolset`, 네트워크 없는 테스트에 `ScriptedToolset`을 쓴다. [McpToolset](../components/mcp.mdx) · [Skill과 Toolset 테스트](../examples/skills-and-toolsets.md#테스트)

### 선언 정책과 워커 인계

[ToolsetPolicy와 연결 설정](declarative-permissions.md#toolset-policy)은 Rust와 Python에서 같은 검사를 거친다. `ToolsetSnapshot`은 계정·소유자 ID와 선언·선택·재시도 설정 지문을 기록한다. 목록이 오래됐는지도 남겨 실행 중 힌트 신뢰 여부가 바뀌지 않게 한다. 같은 run을 인계받을 때 대상이나 지문이 달라진 Toolset은 숨기고 대기 중인 호출도 차단한다. 답변 후 시작한 새 run은 해당 호출의 인자와 정책을 다시 검사한다.

### Toolset 호출 순서 {#도구-호출-하나가-지나가는-길}

1. Runtime이 run 시작 시 등록된 Toolset의 목록을 얻는다. 유효한 캐시를 쓸 수 있고, 원격 목록을 확보하지 못한 Toolset만 비워 둔다.
2. 모델이 호출하면 Toolset과 Runtime의 호출 정책을 적용한다. 승인이 필요하면 도구·계정·인자를 담아 질문을 기록한다. [Permission 설계](permissions.md)
3. 승인 뒤 실행 직전에 도구 정의·Skill 연결·계정·호출 정책을 확인한다. 계정 변경은 `TOOLSET_ACCOUNT_CHANGED`, 도구가 사라지거나 정의가 달라진 경우는 `TOOLSET_TOOL_CHANGED`로 처리한다.
4. 자격 증명 콜백에서 해당 계정의 토큰을 받아 원래 도구 이름으로 호출한다. 도구 결과는 모델이 읽고, 호출 기록에는 실제 계정이 남는다.

MCP는 전송 직전에 연결이 읽은 최신 목록과 실행 대상으로 확정한 도구를 대조한다. 모델에 처음 64개만 제공하더라도 읽은 모든 페이지에서 같은 이름이 한 번만 나타나야 한다. 설명은 최초 승인과 같은 UTF-8 경계에서 잘라 비교하고 입력 스키마·`x-mcp-header`·힌트도 확인한다. 승인 없이 허용되거나 Grant를 사용한 호출도 같은 검사를 거친다. 이 검사를 위해 별도의 목록 요청을 추가하지 않는다.

### 규칙

| 항목 | 동작과 한도 |
| --- | --- |
| 이름 | 전체 이름은 1~64자이고 영문자 또는 `_`로 시작한다. 뒤에는 영문자·숫자·`_`·`-`를 사용할 수 있다. Toolset 이름은 최대 61자이며 `__`를 포함하거나 `_`로 끝날 수 없다. 다른 등록 도구와 전체 이름이 겹치면 해당 run이 `TOOL_NAME_CONFLICT`로 실패한다. |
| 노출할 도구 | 앱에서 원래 이름을 지정하면 그 목록과 서버 응답의 교집합을 사용한다. 생략하면 앞의 64개, 빈 목록을 주면 0개다. |
| MCP의 중복 이름 | 전체 페이지에서 같은 이름이 여러 번 나오면 해당 이름을 실행 목록과 공유 캐시에서 모두 제외한다. 기본 64개 안의 빈자리를 다음 도구로 채우지 않는다. `observe_only_on_unknown`에 지정한 필수 도구가 빠지면 해당 Toolset의 목록 전체를 거절한다. 직접 카탈로그를 조회할 때는 중복을 오류로 보고한다. |
| 원격 정의 | 목록은 최대 100쪽·1,000개 정의·8 MiB다. 입력 스키마는 객체이고 최대 32단계·64 KiB여야 한다. 허용 범위를 벗어난 개별 도구는 제외하고, 설명은 16 KiB까지 표시한다. |
| 캐시 유효 시간 | 각 페이지의 필수 `ttlMs` 중 최솟값을 사용한다. 0이면 다음 조회에서 새로 읽는다. 필수 `ttlMs`나 `cacheScope`가 없는 페이지 또는 한도를 넘긴 목록은 실패로 처리한다. |
| 공유 범위 | 모든 페이지가 `public`이면 URL·고정 헤더·클라이언트 이름과 버전·선택한 도구가 같은 요청끼리 유효한 목록을 공유한다. 그 외에는 계정 이름표와 자격 증명 지문까지 같아야 한다. |
| 서버 무응답 | 마지막으로 확보한 목록은 같은 클라이언트와 도구 선택에 한해 최대 24시간 사용할 수 있다. 이 경우 오래된 목록으로 표시한다. 인증 거절에는 이 대체를 적용하지 않는다. |
| 캐시 보관 | 프로세스마다 유효 목록 최대 1,000개와 마지막 목록 최대 1,000개를 둔다. 10분 동안 쓰지 않은 클라이언트는 정리한다. |
| 자격 증명 | 콜백을 쓰려면 계정 이름표가 필요하다. 자격 증명 지문은 메모리에만 두고 bearer 토큰은 스냅샷에 저장하지 않는다. 계정 소유자는 `account_owner`에 지정한다. |
| 시간 제한 | 기본 30초. 자격 증명 함수 한 번, 연결 시작, 목록 한 페이지, 도구 호출 하나에 각각 적용한다. |
| 재실행 | `readOnlyHint`·`idempotentHint`는 서버가 제공한 힌트다. 자동 허용은 앱의 호출 정책이, 결과 불명 시 자동 재실행은 앱이 등록한 `idempotent` 목록이 결정한다. |

### MCP에서 쓰는 것

`McpToolset`의 기본 설정은 Streamable HTTP와 **MCP 2026-07-28**이다. 클라이언트는 `server/discover`로 지원 여부를 확인한 뒤 `tools/list`, `tools/call`을 보낸다. 세션 없이 요청하고, 목록이 여러 페이지이면 `nextCursor`를 따라간다. 고정 헤더는 계정 이외의 설정에 사용하고, bearer 인증은 `credentials` 콜백으로 제공한다.

Rust 빌더에서 `protocol_revision(ProtocolRevision::V2025_11_25)`를 지정하면 기본적으로 세션 없이 `initialize`와 `notifications/initialized`를 사용한다. 이 버전의 도구 목록은 계정 간에 공유하지 않고 매번 새로 읽는다. `ProtocolRevision::Auto`는 서버가 구형임을 확인한 경우에만 초기화하고 협상된 버전과 자격별로 목록을 구분한다. 도구를 호출한 뒤에는 버전을 바꾸거나 재전송하지 않는다. [버전·TLS 설정](../components/mcp.mdx#transport-options)

앱이 특정 작업을 위해서만 발급받는 [임시 HTTP 세션](../components/mcp.mdx#isolated-http-session)은 2025-11-25를 고정하고 `isolated_http_session(true)`를 지정할 때 지원한다. 초기화와 목록 조회, 필요한 호출, 종료까지 한 작업에 한정한다. 무인증 서버도 앱이 연결 소유자를 검증하고 `CallAccount::without_bearer` 또는 `for_account_without_bearer`를 명시해야 한다. 기존 공개 목록 조회에는 이 설정이 필요 없다.

[Agent에서 두 설정 중 하나를 사용](../components/mcp.mdx#isolated-http-session)하면 계정 소유자가 직접 요청하고 승인해야 한다. 앱이 도구 이름과 `gate`를 지정한다. 목록 조회와 각 호출은 별도 연결을 사용하며 공유·대체 목록을 쓰지 않는다. 실행 전 원격 정의와 권한을 다시 확인한다. 결과 불명 시 재전송을 금지한 Toolset은 그 제한을 비공개 실행 스냅샷에 저장한다. 워커를 교체한 뒤에도 자동 재실행과 재시도 질문이 모두 금지된다.

Rust 앱의 [연결 설정 화면](../components/mcp.mdx#discover-once)에서는 `discover_once` 또는 `discover`로 계정 소유자에게 도구 후보를 보여 준다. 매번 새 연결에서 전체 페이지를 읽는다. 이 목록은 실행 중인 Agent의 도구나 권한을 바꾸지 않는다.

### `rmcp` 위에서

기본 설정에서 서버가 호출 전에 `Mcp-Param-*` 헤더 불일치(`-32020`)를 보고하면 목록을 갱신해 한 번 재시도한다. 응답 스트림이 실행 결과 없이 끊기면 처리 여부가 불명확한 호출이다. 읽은 텍스트 결과는 모델에 제공할 때 64 KiB로 제한한다.

일반 POST의 프로토콜 메시지와 헤더는 `rmcp`가 조립한다. StoneTread는 크기를 제한한 JSON 본문과 SSE 메시지에서 중복 키를 검사한 뒤 `rmcp`에 전달한다. 모호한 오류 응답으로 헤더를 다시 협상하거나 이전 목록을 되살리지 않는다. [응답 검사와 목록 보관](../components/mcp.mdx#transport-options)

`retry_calls(false)`를 지정하면 토큰 갱신과 헤더 오류에 따른 재호출을 끈다. [소유자 단일 호출](../components/mcp.mdx#call-once)과 [기존 Toolset의 승인 규칙을 적용하는 호출](../components/mcp.mdx#call-raw)은 이 설정과 무관하게 연결과 목록을 새로 준비하고 한 번만 전송한다.

#### 실패를 가르는 법

| 상황 | 실행부가 받는 결과 |
| --- | --- |
| 연결 전에 DNS·TCP·TLS 실패. HTTP 429 또는 `Retry-After`가 있는 503으로 거절 | 요청을 보내지 못했거나 서버가 수락하지 않음 |
| HTTP 401 | 거절 사실을 콜백에 알려 새 토큰을 한 번 요청. 같은 토큰이거나 재인증도 거절되면 `TOOLSET_UNAUTHORIZED` |
| HTTP 403 | `TOOLSET_UNAUTHORIZED` |
| 서버에서 JSON-RPC 오류 또는 `isError` 결과를 수신 | 서버가 보낸 오류가 도구 결과가 된다. |
| 도구 응답에 중복 키가 있거나 키 검사 상한 초과 | `unknown`과 안내를 함께 저장한다. 자동 재실행과 재시도 질문 모두 생략한다. |
| 호출을 보낸 뒤 시간 초과·응답 단절, 처리 여부가 불명확한 5xx | `unknown`. 멱등성 선언과 기존 승인에 따라 재실행 또는 사용자 확인 여부를 정한다. |
| 성공 응답이 16 MiB를 초과 | 실행됐으나 결과가 너무 커서 읽을 수 없다는 도구 오류 |

### McpToolset 구성 예제 {#쓰는-모양-1}

배송 서버에 연결하는 예제는 조회를 바로 실행하고 수거 예약에는 소유자 승인을 요청한다. [McpToolset](../components/mcp.mdx)

## 관련 설계 {#설계의-다른-부분과-만나는-곳}

Agent 스냅샷과 실행 순서는 [Runtime](runtime.md), 호출과 질문의 저장 형식은 [Store](storage.md), 재실행 권한은 [Permission 설계](permissions.md)에서 확인할 수 있다.

## Skill 작성과 Tool 등록 권한 {#조심할-것}

Skill 본문과 서버가 제공한 설명·결과는 모델 입력에 들어간다. 앱은 Skill 작성자와 등록 가능한 서버를 정하고, 대상 계정에 허용할 도구 이름을 선택한다. 인증, 실행 권한과 재실행 여부는 앱이 구성한 코드에서 판단한다.

파일이 있는 Skill과 NUL 문자가 있는 본문은 본문·경로·내용의 길이를 각각 기록한 v2 지문을 사용한다. 이전 버전의 경계가 모호한 지문은 이어지는 실행에서 변경된 Skill로 취급하며 새 실행이 현재 내용을 확인해야 해당 도구가 활성화된다. 파일이 없고 NUL도 없는 본문의 기존 지문은 유지한다.

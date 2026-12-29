---
sidebar_label: ag-ui alpha.4와 A2UI
description: ag-ui와 ag-ui-a2ui를 1.0.0-alpha.4로 올리면서 바꿀 코드, 그대로 둘 코드, Agent가 A2UI 화면을 그리는 도구를 정한다.
---

# ag-ui alpha.4 전환과 A2UI 화면 도구

**개발 버전에 구현했다.** 0.1.0을 사용하는 앱은 아래 버전 고정과 Rust 프레임 변경을 함께 확인한다. [Agent 정의](agent-definitions.md) · [출력부](output.md)

## 한눈에 {#summary}

| PR | 내용 | 바뀌는 곳 |
| --- | --- | --- |
| [A1](#upgrade) | 의존성을 올리고 요청 해석을 새 API로 바꾼다. | 코드 한 곳, Cargo 설정, 문서 |
| [A2](#unknown-events) | 서버가 모르는 이벤트를 만나도 구독을 끊지 않는다. | `Frame` 공개 타입, Python 스트림 |
| [A3](#surface-tool) | Agent가 A2UI 화면을 그리는 `render_a2ui` 도구를 제공한다. | 새 모듈, 선택 기능 `a2ui` |

A1을 먼저 병합한다. A2와 A3은 서로 의존하지 않는다.

기준 커밋 `768f035`의 최초 실험과 현재 구현의 [검증 범위](#verified)를 구분한다.

## A1. 의존성 전환 {#upgrade}

### 의존성 선언 {#dependencies}

루트 `Cargo.toml`의 `[workspace.dependencies]`에는 아래 두 줄을 쓴다. `ag-ui-a2ui`는 선택 기능 `a2ui`를 켜야 컴파일한다.

```toml
ag-ui = { version = "=1.0.0-alpha.4", default-features = false }
ag-ui-a2ui = { version = "=1.0.0-alpha.4", features = ["ag-ui"] }
```

`crates/stonetread-agui/Cargo.toml`에는 사용하는 기능을 명시한다. `client`는 재생에 필요하다.

```toml
ag-ui = { workspace = true, features = ["server", "sse", "verify", "client"] }
```

- **`=`를 빼지 않는다.** Cargo는 정식 버전 `1.0.0`을 `1.0.0-alpha.4`보다 높은 버전으로 본다. alpha.4가 더 나중에 나온 코드지만, 범위로 선언하면 예전 `1.0.0`이 선택된다.
- **Dependabot에서 두 크레이트를 제외한다.** 같은 이유로 `1.0.0`으로 되돌리는 PR이 열릴 수 있다. `.github/dependabot.yml`의 cargo 항목에 `ignore`를 추가하고, 다음 ag-ui 버전은 사람이 올린다.
- **앱도 같은 버전을 써야 한다.** 앱의 `Cargo.toml`에 `ag-ui = "1.0.0"`이 남아 있으면 `failed to select a version for ag-ui` 오류로 빌드가 시작되지 않는다. 0.2.0 전환 안내의 첫 항목으로 적는다.
- **`http`는 SDK 테스트에만 켠다.** 서버와 SDK의 일반 의존성은 HTTP 클라이언트가 필요 없다.

별도 워크스페이스인 `examples/deskhand`, `examples/handbook`, `examples/team-interop`의 `Cargo.lock`도 갱신한다.

### 바꿀 코드 {#upgrade-code}

| 위치 | 변경 |
| --- | --- |
| `crates/stonetread-agui/src/request.rs`의 `decode` | `ag_ui::axum::extract::decode_with_warnings(body)`를 `RunAgentInput::decode(body)`로 바꾼다. 반환값은 같다. 컴파일이 깨지는 곳은 여기뿐이다. |
| 같은 파일의 문서 주석 | 이전 함수 이름을 새 이름으로 바꾼다. |
| `crates/stonetread-agui/Cargo.toml` | ag-ui의 `axum` 기능이 필요하다는 주석을 지운다. `axum` 크레이트는 `Input`과 `Sse`가 직접 쓰므로 남긴다. |
| `crates/stonetread/Cargo.toml`의 `[features]` | `axum`이 ag-ui를 통해 들어온다는 주석을 실제 의존 관계에 맞게 고친다. |

### 그대로 둘 코드 {#keep}

alpha.4에 비슷한 기능이 생겼지만 바꾸지 않는 부분이다.

| 코드 | 유지하는 이유 |
| --- | --- |
| `request.rs`의 `without_null_state` | `RunAgentInput::decode`도 `"state": null`을 거절한다. 지우면 `tests/closing.rs`의 `rv35_state_null_is_no_state`가 `/state must not be null`로 실패한다. |
| `projection.rs`의 `completed`와 `join_running` | `RunProgress::with_base`로 바꾸면 실행 도중 도착한 사용자 메시지의 순서가 달라진다. 바로 아래에 예를 적었다. |
| `projection.rs`의 `reopen` | `can_reopen_only()`는 실행 중간의 `MESSAGES_SNAPSHOT`이 열린 메시지를 지운 경우를 알려 준다. StoneTread가 저장하는 실행 이벤트에는 `MESSAGES_SNAPSHOT`이 없다. |

Agent가 답변 `a1`을 마친 뒤 사용자가 `u2`를 보냈고, Agent가 `a2`를 쓰는 중에 다른 화면이 접속했다고 하자.

| 구현 | 새로 접속한 화면의 메시지 순서 |
| --- | --- |
| 지금 코드 | `u1`, `a1`, `u2`, `a2` |
| `with_base`로 바꾼 코드 | `u1`, `u2`, `a1`, `a2` |

지금 있는 테스트는 `with_base`로 바꿔도 모두 통과한다. 나중에 순서가 바뀌면 알 수 있도록, A1에서 이 경우를 확인하는 테스트를 `crates/stonetread-agui/tests/start.rs`에 추가한다.

### 완료 조건 {#upgrade-done}

- `./scripts/check agui`와 `./scripts/check python`이 통과한다.
- 위 메시지 순서를 확인하는 테스트가 있다.
- `cargo deny --locked check`가 통과한다.
- `docs/reference/`와 `CHANGELOG.md`의 ag-ui 버전 표기가 맞다.

## A2. 모르는 이벤트 전달 {#unknown-events}

### 문제 {#unknown-events-problem}

배포 중에는 새 워커와 이전 서버가 함께 동작한다. 새 워커가 이전 서버가 모르는 종류의 이벤트를 저장하면 이전 서버의 구독은 `invalid stored event at sequence …` 오류로 끝난다. 화면이 다시 접속해도 같은 이벤트에서 다시 끊긴다.

표준 클라이언트 `@ag-ui/client 1.0.2`는 모르는 이벤트를 경고만 남기고 건너뛴 뒤 나머지 메시지를 정상적으로 받는다. 따라서 서버는 저장된 원문을 그대로 전달하면 된다.

저장 기록을 읽을 때 `EventHeader`로 종류를 분류한다. 아는 종류는 본문까지 검증한다. 구독자마다 원문을 다시 해석하는 비용은 형식화된 `event()`를 요청할 때만 든다.

### 변경 {#unknown-events-change}

`Frame`의 공개 필드 `event`를 메서드로 바꾼다.

```rust
pub struct Frame {
    pub seq: Option<u64>,
    // 저장된 원문 또는 접속할 때 만든 이벤트. 공개하지 않는다.
}

impl Frame {
    /// 전송할 JSON. 저장소의 JSON 값을 확장 필드까지 보존한다.
    pub fn text(&self) -> Cow<'_, str>;
    /// 이벤트 종류. 이 버전이 모르는 종류면 `EventKind::Unknown`.
    pub fn kind(&self) -> EventKind<'_>;
    /// 해석한 이벤트. 모르는 종류면 `Ok(None)`, 손상됐으면 `Err`.
    pub fn event(&self) -> Result<Option<Event>>;
}
```

| 위치 | 동작 |
| --- | --- |
| `subscribe.rs`의 `Delivery::frames`, `leaves_open` | 종류만 읽는다. 모르는 종류는 원문을 전달하고 커서를 옮긴다. |
| `subscribe.rs`의 `decoded` | 재접속 화면을 만들 때 모르는 종류는 경고를 남기고 건너뛴다. 아는 종류인데 내용이 손상됐으면 지금처럼 오류를 낸다. |
| `response.rs` | 요청별 응답은 실행 ID를 바꿔 보내므로 해석이 필요하다. 모르는 종류는 경고를 남기고 보내지 않는다. |
| `tail.rs`의 `Check` | 모르는 종류를 만나면 검사를 멈추고 다음 `RUN_STARTED`에서 다시 시작한다. 실패로 세지 않는다. |
| `sse.rs`의 `frame` | `text()`를 쓴다. 전송하는 바이트는 바뀌지 않는다. |
| `crates/stonetread-py/src/stream.rs` | 저장된 JSON 값에서 Python `dict`를 만든다. Python의 `frame.event`는 이름과 타입이 그대로다. |

재접속 경로를 수정할 때는 스냅샷 복원, 직접 전달, 요청별 응답에서 모두 다음 이벤트로 진행하는지 확인한다.

### 전환 예 {#unknown-events-migration}

```rust
// 0.1.x
if let Event::TextMessageContent(delta) = frame.event { /* … */ }

// 0.2.0
if let Some(Event::TextMessageContent(delta)) = frame.event()? { /* … */ }
```

### 완료 조건 {#unknown-events-done}

- 저장소에 `{"type":"FUTURE_EVENT"}`를 직접 넣고 실시간 구독, `after(n)`, `join`을 각각 확인한다. 세 경우 모두 그 뒤의 이벤트가 도착한다.
- 아는 종류의 손상된 이벤트는 지금처럼 오류로 끝난다.
- `./scripts/check agui`의 실제 JS 클라이언트 검사에 같은 사례를 추가한다.
- Rust와 Python에 같은 시나리오 테스트가 있고 `crates/stonetread-py/tests/parity.toml`에 등록돼 있다.

## A3. A2UI 화면 도구 {#surface-tool}

A2UI는 Agent가 화면을 JSON으로 설명하고 클라이언트가 그리는 프로토콜이다. 예를 들어 "장바구니 보여줘"라는 요청에 글 대신 합계와 결제 버튼이 있는 카드를 보낸다.

### 앱이 쓰는 모습 {#surface-tool-usage}

```rust
use stonetread::a2ui;

let widgets = a2ui::UiCatalog::from_json(include_str!("widgets-v1.json"))?;
let catalog = AgentCatalog::builder()
    .tool(a2ui::render_tool(widgets)?)
    .build()?;
```

```yaml
key: shop
model: { provider: office, name: example-model }
instructions: 주문과 장바구니를 안내한다.
tools: [render_a2ui]
```

Python에서는 `stonetread.a2ui.render_tool(UiCatalog.from_json(text))`가 같은 일을 한다. Agent를 코드로 만드는 앱은 이 도구를 다른 도구처럼 `.tool(..)`에 넣는다.

`UiCatalog`는 클라이언트가 그릴 수 있는 컴포넌트 목록이다. Agent 정의에 쓰는 [`AgentCatalog`](agent-definitions.md#catalog)와 구분하기 위해 `ag_ui_a2ui`의 `CatalogDocument`를 이 이름으로 감싼다.

### 호출 하나의 처리 순서 {#surface-tool-flow}

1. 모델이 `render_a2ui`를 `surfaceId`, `components`, `data`로 호출한다. 이름과 인자는 AG-UI의 A2UI 미들웨어와 같다. `render_a2ui_tool_for(version)`이 만든 명세를 쓴다.
2. 도구가 `Validator`로 컴포넌트를 검사한다. 틀리면 이유를 담은 도구 오류를 반환한다. 모델은 다음 단계에서 고쳐 다시 호출한다. 재시도 횟수는 Agent의 `max_steps`와 `tool_call_limits`를 따른다.
3. 이 대화에 이미 그린 화면을 읽는다. 같은 `surfaceId`가 있으면 갱신, 없으면 생성 작업을 만든다.
4. `SurfacePainter::settle`이 도구 결과와 `a2ui-surface` activity를 만든다.
5. 도구가 `ToolOutput::with_activity`로 결과와 화면을 함께 반환한다. 엔진이 같은 쓰기로 둘을 커밋한 뒤 다음 호출을 시작한다. 크기 제한을 넘으면 일부만 전송하지 않고 호출을 실패시킨다.

**3단계를 빼면 안 된다.** 같은 `surfaceId`를 두 번 생성하면 대화에서 화면을 다시 읽는 쪽이 `surface "cart" already exists`로 실패한다. 갱신으로 보내면 마지막 화면이 정상적으로 복원된다.

### 화면 기록 조회 {#activities}

화면 갱신에 필요한 기록은 현재 실행 범위 안에서만 읽는다.

```rust
impl ToolContext {
    /// 이 대화의 `kind` activity를 만들어진 순서로 읽는다. 이번 실행에서 바꾼 내용을 포함한다.
    pub async fn activities(&self, kind: &str) -> ToolResult<Vec<(MessageId, JsonObject)>>;
}
```

- `ToolHost`에 메서드를 추가하고 `crates/stonetread-engine/src/tool_host.rs`에서 구현한다. 저장소의 `Role::Activity` 메시지에 이번 실행이 메모리에 가진 `activities`를 덮어쓴다.
- 워커가 인계받은 실행에서도 같은 결과가 나와야 한다. 인계할 때 복원하는 activity를 그대로 사용한다.
- 한 단계에서 `render_a2ui`가 동시에 두 번 실행되면 같은 화면을 두 번 생성할 수 있다. `Tool::ordered()`로 지정한 호출은 앞선 결과가 저장된 뒤 단독 실행한다. 메모리와 인계 시에는 activity의 생성 순서를 유지한다. 메시지 ID로 정렬하면 갱신 순서가 달라질 수 있다.

### 함께 정한 값 {#surface-tool-decisions}

| 항목 | 결정 |
| --- | --- |
| 기능 이름 | `a2ui`. 기본으로 켜지 않는다. `stonetread-agui`의 `ag-ui-a2ui = { workspace = true, features = ["ag-ui"], optional = true }`를 켠다. |
| 프로토콜 버전 | `UiCatalog`가 선언한 버전을 따른다. 공개된 기본 카탈로그는 `UiCatalog::basic(version)`으로 만든다. |
| 모델에게 컴포넌트를 알리는 방법 | 도구 설명에 `UiCatalog`의 내용을 넣는다. 요청마다 함께 전송되므로 크기가 곧 비용이다. 로컬 메신저의 위젯 카탈로그는 약 4 KB, 기본 카탈로그는 약 28 KB다. `UiCatalog::keeping(["Card", "Text"])`로 쓸 컴포넌트만 남길 수 있게 하고, 64 KB를 넘으면 만들 때 거절한다. |
| 권한 선언 | `open`으로 선언한다. 화면을 그리는 동작은 외부 상태를 바꾸지 않는다. 엄격 모드에서도 별도 설정 없이 쓸 수 있다. |
| activity ID 길이 | `a2ui-surface-` 접두사를 더해 128바이트를 넘으면 도구 호출 ID 대신 그 SHA-256을 쓴다. |
| JSON Schema 전체 검사 | 이번에는 넣지 않는다. `Validator`가 놓치는 오류가 실제 앱에서 나오면 `schema-validation` 기능을 검토한다. |

### 화면에서 누른 버튼 {#surface-actions}

사용자가 A2UI 버튼을 누르면 클라이언트는 `forwardedProps.a2uiAction`에 동작을 담아 보낸다. `stonetread::a2ui::user_action(&input)`이 이를 읽고, 메시지로 바꿀지는 앱이 결정한다.

```rust
if let Some(action) = a2ui::user_action(&input) {
    let text = action.as_user_text();
    // 앱이 권한을 확인한 뒤 사용자 메시지로 접수한다.
}
```

프레임워크가 동작을 자동으로 실행하지 않는다. 승인과 질문의 답은 지금처럼 [질문 ID로 답하는 경로](../reference/a2ui-questions.md)를 쓴다. 그래야 화면의 버튼도 `may_answer` 검사를 거친다.

### 완료 조건 {#surface-tool-done}

- 잘못된 컴포넌트 이름을 보내면 모델이 오류를 읽고 다시 호출해 화면이 나온다.
- 한 실행에서 두 번, 그다음 실행에서 한 번 더 같은 화면을 그린 뒤 재접속한다. `surfaces_in`이 마지막 내용을 돌려준다.
- 화면을 그린 직후 워커가 중단돼도 인계한 워커가 같은 화면을 갱신한다.
- 같은 사례를 Python에서도 확인한다.
- [질문과 승인 그리기](../reference/a2ui-questions.md)에 이 도구와의 차이를 적는다.

## 이번 범위 밖 {#out-of-scope}

- 별도 모델 호출로 화면을 만드는 `A2uiAuthor`
- 일부 컴포넌트나 데이터만 바꾸는 별도 도구. 모델은 매번 화면 전체를 보낸다.
- A2UI 1.0의 함수 호출. `ag-ui-a2ui`의 AG-UI 어댑터가 이 메시지를 거절한다.
- 클라이언트 화면 구현. 렌더링은 앱이 맡는다.

## 검증 범위 {#verified}

개발 버전의 테스트 위치는 다음과 같다.

- `crates/stonetread-agui/tests/start.rs`는 실행 중 입력과 접속 순서를 검사한다. `tail.rs`와 `review.rs`는 알려지지 않은 종류와 손상을 구분한다. 실제 JavaScript 클라이언트는 `r17-future-event`에서 다음 메시지를 확인한다.
- `crates/stonetread/tests/a2ui.rs`는 잘못된 컴포넌트, 연속 갱신, 다음 Run에서의 갱신, 크기 초과, 워커 인계와 재접속을 확인한다. Python은 `tests/test_definitions.py`에서 렌더링과 미지 이벤트를 확인한다.
- 로컬 메신저의 연구 노트 대화에서 `/card`를 보내면 저장 건수가 표시된다. 저장 후 새로고침해도 카드가 유지된다.

아래 표는 구현 전 임시 사본에서 실행한 최초 실험이다.

| 확인한 내용 | 결과 |
| --- | --- |
| alpha.4로 올린 뒤 컴파일 | `request.rs` 한 곳만 수정하면 Python을 제외한 워크스페이스가 컴파일된다. |
| AG-UI Rust 테스트 | 모두 통과했다. MySQL 테스트 126개는 DB가 없어 건너뛰었다. |
| `./scripts/check agui` | 세 번 실행했다. 첫 실행에서 `r04-message-without-a-run`이 실패했고 뒤의 두 번은 통과했다. |
| `r04`만 반복 | 기존 코드와 alpha.4 모두 60번 실행해 실패가 없었다. 이 테스트는 관찰자가 접속하기를 기다리지 않고 메시지를 보내므로, 그 순서 때문에 실패한 것으로 추정한다. A1에서 접속을 기다리도록 고친다. |
| `render_a2ui` 도구 | 엔진을 수정하지 않고 오류 후 재시도, 실시간 전송, 재접속 복원이 동작했다. 이미 그린 화면의 조회는 전역 변수로 흉내 냈다. |

이후 실제 구현에서는 Python wheel과 MySQL, 브라우저 렌더링도 확인했다.

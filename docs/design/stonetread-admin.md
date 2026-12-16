---
sidebar_label: Agent 관리 화면
description: 선택 모듈 stonetread-admin을 Rust 또는 Python 앱에 연결하고 안전하게 정의를 편집한다.
---

# StoneTread Admin

**개발 버전에 포함된 선택 모듈** · [Agent 정의](agent-definitions.md) · [실행과 승인](permissions.md)

앱 운영자가 도구를 고르고 지침을 수정해 다음 실행에 반영하는 화면이다. 앱 개발자는 기존 서버에 경로 하나를 연결하고, 누가 어떤 정의를 보고 바꾸는지 결정한다. 설치하지 않은 앱에는 관리자 경로가 생기지 않는다.

![런타임에 등록한 모델과 도구, 스킬과 연결 범위를 선택하는 에이전트 설정 폼](./stonetread-admin.png)

위 예시는 모의 모델과 합성 데이터로 실행한 화면이다. 저장한 게시본을 테스트하는 탭은 앱에서 실행기를 연결하고 권한을 부여하면 표시된다.

## 로컬 예제

저장소 루트에서 실행하고 [로컬 관리 화면](http://127.0.0.1:8788/admin/)을 연다.

```sh
uv run --locked --project admin admin/examples/demo.py
```

**설정**에서 모델과 도구를 선택하고 **YAML / JSON**에서 같은 초안을 확인한다. 저장 후 **테스트 실행**을 열면 모의 모델이 실제로 받은 도구 이름과 지침이 표시된다. 예제는 로컬 사용자에게 편집 권한을 부여하며 종료하면 데이터가 사라진다. 합성 데이터로만 사용한다. 운영 앱은 자체 인증을 연결한다.

## 패키지와 책임

| 구성 | 책임 |
| --- | --- |
| StoneTread SDK | 정의 파싱, 참조 해석, 실행 전 검사, 현재 버전과 이력 저장, 승인 및 실행 복구 |
| `Admin` | 공통 화면, 조회·검사·저장·삭제·이력·테스트 API, 버전 충돌 처리 |
| `RunApi` | 별도 선택 라우터에서 대화 생성, 메시지 접수, 실행 조회와 답변 처리 |
| 앱 | 로그인, 조직과 저장소 연결, 작업별 권한, 게시 규칙, 감사 기록 열람권, 외부 계정과 시크릿 |
| 별도 테스트 실행기 | 앱이 명시적으로 허용한 도구와 모델만 사용해 선택한 버전을 실행 |

`admin/`은 별도 Cargo 작업 공간이자 Python 패키지다. Rust는 Axum Router, Python은 ASGI 앱으로 연결한다. 두 서버가 같은 HTML·CSS·JavaScript를 제공한다. 외부 CDN, 프런트엔드 빌드 서버와 추가 사용자 테이블은 필요 없다. 두 어댑터는 SDK의 `check_agent`로 정의를 검사한다. [소스와 설치 예제](https://github.com/budeul-ai/stonetread/tree/main/admin)는 0.2 개발 버전 기준이다.

## 연결 방법

런타임을 만들 때 `store.agents()`를 `agent_source`로 등록한다. 관리 모듈이 런타임에서 같은 정의 저장소와 카탈로그를 가져온다. 파일 소스나 앱이 구현한 조회 전용 소스는 편집을 허용하지 않는다. 앱은 세션을 확인해 작성자 ID와 작업 권한을 돌려준다. 인증 실패 시 두 언어 모두 `None`을 반환한다.

```rust
// authenticate는 앱의 세션을 검증하고 Option<Access>를 반환하는 async 함수다.
let admin = Admin::from_runtime(runtime.clone(), authenticate)?
    .protect(["support".into()]);
let app = axum::Router::new().nest("/admin", admin.router());
```

```python
# authorize는 앱의 세션을 검증하고 Access 또는 None을 반환한다.
from stonetread_admin import Admin

app.mount("/admin", Admin(runtime, authorize=authorize, protected=["support"]))
```

마운트한 앱에서 `/admin/index.html`을 연다. 운영·개발 환경과 프로젝트를 구별하려면 Rust의 `.scope_label(...)` 또는 Python의 `scope_label=...`로 표시할 이름을 전달한다. 이 값은 권한에 영향을 주지 않는다. Rust의 `Access::read(author).edit()`와 Python의 `Access(author, edit=True)`는 조회와 편집을 허용한다. 삭제와 테스트 권한은 기본값이 꺼져 있다. 읽기 전용은 Rust의 `Admin::directory` 또는 `Admin::read_only`, Python의 `Admin(..., read_only=True)`로 연결한다.

메모리와 MySQL의 내장 정의 저장소는 버전 쓰기를 지원한다. Rust의 사용자 정의 소스는 `AgentSource::writable_store()`를 구현하거나 기존 `Admin::new(runtime, store, authenticate)`로 직접 연결한다. Python에서 `source`를 생략하면 `runtime.agent_source`가 사용된다. 정의 소스가 없으면 별도 저장소를 임의로 만들지 않고 설정 오류를 반환한다.

## 등록 목록과 실행 권한

- **모델**은 앱이 `Catalog`에 등록한 별칭을 조회한다. 직접 입력한 제공자와 모델 이름도 런타임 및 앱 정책이 검사한다.
- **도구와 스킬**은 이름과 설명, 그룹에 포함된 도구, 추가 승인 및 미리 읽기 설정을 확인한다. 개별 정적 Agent에만 연결한 구현은 선택 목록에 공개되지 않는다.
- **도구 모음**은 공유 연결과 사용자별 커넥터를 구분한다. 목록을 조회하거나 초안을 검사할 때 원격 서버에 접속하지 않는다. 연결 ID와 허용할 도구 이름을 지정할 수 있다. `tools`를 생략하면 앱이 허용한 범위를 쓰고 `tools: []`는 아무 도구도 허용하지 않는다.
- **하위 에이전트**는 현재 관리 범위의 정의 목록에서 선택한다. 키를 명시한 읽기 전용 소스에서는 참조 대상을 조회하기 전에 동일한 범위 검사를 적용한다.
- **실행 시점**에 원래 요청자의 권한과 연결을 확인한다. 편집자가 게시할 수 있는 권한과 대화 참여자의 실행 권한은 별개다.

## 화면과 서버 간 계약

경로는 마운트 지점 기준이다. 모든 API 요청에는 `X-StoneTread-Admin: 1`이 필요하다. 정의 본문은 최대 256 KiB의 `application/yaml` 또는 `application/json`이다. 버전은 따옴표로 감싼 불투명 문자열로 보낸다. 예를 들어 버전 3의 요청 헤더는 `If-Match: "3"`이다.

| 요청 | 용도 |
| --- | --- |
| `GET /api/context` | 작업별 권한, 삭제 보호 키, 현재 카탈로그 |
| `GET /api/agents?after=KEY` | 키 순서로 한 번에 최대 20개. 검색은 지금까지 불러온 항목을 대상으로 한다. |
| `GET /api/agent?key=KEY` | 현재 정의와 버전 |
| `POST /api/parse` | SDK로 원문 형식과 필드를 검사해 폼에 필요한 정의를 반환한다. 참조 해석과 게시 권한 검사는 수행하지 않는다. |
| `POST /api/check` | 저장 없이 형식, 참조와 앱 정책을 검사한 결과 |
| `POST /api/agents` | 새 키로 정의 등록 |
| `PUT /api/agent?key=KEY` | `If-Match`가 일치하는 게시본 수정 |
| `DELETE /api/agent?key=KEY` | `If-Match`가 일치하는 키 폐기 |
| `GET /api/history?key=KEY&before=REV` | 최신순 이력과 작성자, 시각. 최대 10개 |
| `POST /api/test?key=KEY` | `If-Match`가 일치하는 게시본과 최대 8 KiB의 메시지를 앱이 연결한 실행기에 전달 |

단일 정의의 등록·조회·수정 응답에는 따옴표를 포함한 `ETag`가 있다. 이후 수정·삭제·테스트 요청의 `If-Match`에 그대로 보낸다. 사용자 정의 저장소의 버전 값은 공백과 큰따옴표를 제외한 출력 가능한 ASCII 문자 1~256개다.

잘못된 키와 중복 쿼리 매개변수는 400, 권한 부족은 403, 요청 버전 누락과 잘못된 헤더는 428, 버전 충돌과 키 중복은 409다. 입력을 고쳐야 하는 경우 422와 함께 필드별 오류를 반환한다. 앱 사용자에게 제공할 공개 Agent 등록 API는 별도 인증과 저장 정책으로 구성할 수 있다. [HTTP 예제](agent-definitions.md#try-it)를 참고한다.

## 사용 흐름

1. **찾기** — 이름이나 키로 조회한다. 목록은 표시 이름, 키와 버전을 보여 준다. 연결한 저장소에 읽기 권한이 있는 사용자만 들어온다.
2. **작성** — 새 정의를 만들거나 저장된 정의를 연다. 폼에서 선택해 입력하거나 YAML·JSON을 직접 수정한다. 폼에서 다루지 않는 메타데이터와 도구별 호출 한도도 보존한다. 작성 중인 원문은 브라우저 메모리에만 둔다. 서버 파일을 읽는 `instructions.file`은 웹 입력에서 거절한다.
3. **검사** — 파싱한 뒤 모델 별칭, 그룹과 Skill에서 파생된 실제 도구, 커넥터와 승인 요구를 확인한다. 원격 연결이나 모델 호출은 발생하지 않는다. 검사만으로 편집 권한을 획득하지 않는다.
4. **저장** — 현재 원문을 서버에서 다시 검사한다. 앱 정책과 버전 비교를 모두 통과하면 현재 정의와 이력을 함께 저장한다. 서버가 정한 작성자를 쓴다. DB에는 정규화한 JSON을 보관한다. YAML의 주석과 서식은 보존되지 않는다.
5. **충돌 해결** — 409를 받으면 초안을 유지하고 최신본과 비교한다. 최신 버전을 확인한 사용자가 직접 병합한 뒤 다시 저장한다. 자동 덮어쓰기는 없다.
6. **이력** — 두 버전의 필드 차이를 비교한다. 과거 버전을 편집기로 불러와 다시 검사한 뒤 새 버전으로 저장한다. 이전 이력은 그대로 남는다.
7. **테스트** — 앱이 별도 실행기를 제공해야 사용할 수 있다. 저장된 키와 현재 버전을 확인하고, 변경하지 않은 게시본으로만 실행한다. 실제로 실행할 수 있는 도구와 부작용은 앱이 제한해야 한다.
8. **삭제** — 키를 직접 입력하고 확인한다. 삭제 이력과 과거 승인은 남으며 같은 키로 다른 Agent를 생성할 수 없다.

## 저장한 에이전트로 대화 시작과 재개 {#conversation-api}

대화 실행을 제공하는 앱은 관리 화면과 독립적으로 `RunApi`를 연결한다. `Admin`만 연결한 서버에는 대화 API가 열리지 않는다. 두 서버가 같은 런타임을 쓰면 관리 API에서 등록한 키를 즉시 실행할 수 있다.

```rust
use stonetread_admin::RunApi;

let runs = RunApi::new(runtime.clone(), authorize_run)?;
let app = axum::Router::new().nest("/api", runs.router());
```

```python
from stonetread_admin import RunApi

app.mount("/api", RunApi(runtime, authorize=authorize_run))
```

앱은 인증 정보와 `RunAction`을 받아 요청자, 대화 접근권, 실행할 에이전트와 재개 권한을 확인한다. Rust 콜백은 `Option<Author>`, Python 콜백은 사용자 ID 또는 `None`을 반환한다. 권한이 없으면 403으로 거절한다. 생성 시 콜백이 받는 대화 ID는 서버가 발급한다. 앱이 대화 목록과 참여자 관계를 관리하고, 런타임이 모델·도구 실행과 답변 권한을 다시 검사한다.

| 단계 | 호출 | 결과 |
| --- | --- | --- |
| 빈 대화 생성 | `POST /api/threads`에 `{"agent":"ops"}` | 저장된 키를 확인하고 201과 `threadId`를 반환한다. 모델은 호출하지 않는다. |
| 첫 실행 | `POST /api/threads/{thread}/runs`에 `{"agent":"ops","message":"상태 확인","requestId":"m1"}` | 202와 `runId`, `messageSeq`, 재전송 여부를 반환한다. |
| 실행 조회 | `GET /api/threads/{thread}/runs/{run}` | 현재 상태, 적용된 `definitionRevision`, 공개 응답과 `pendingQuestions`를 반환한다. 실행이 끝날 때까지 기다리지 않는다. |
| 답변 | `POST /api/threads/{thread}/runs/{run}/resume`에 `{"answers":[{"kind":"approve","questionId":"q1"}]}` | 해당 실행의 질문만 처리한다. 202와 후속 실행 ID를 반환한다. |
| 대화 복구 | `GET /api/threads/{thread}` | 화면에 표시할 메시지, 남은 질문, 공유 상태를 확인한다. |

한 대화에서 다른 에이전트를 부를 수 있어 메시지를 보낼 때마다 키를 지정한다. 대화를 만든 시점에 버전을 고정하지 않는다. 실행을 준비할 때 최신 게시본을 읽고, 실행 기록에 적용한 버전을 남긴다.

- 같은 메시지의 재전송에는 같은 `requestId`를 쓴다. 같은 대화와 요청 ID에 다른 본문·에이전트·요청자를 쓰면 거절한다. 다음 메시지에는 새 ID를 사용한다.
- 거절은 `{"kind":"reject","questionId":"q1","reason":"보류"}`, 추가 입력은 `{"kind":"reply","questionId":"q2","value":"화요일"}` 형식이다. 실제 질문의 ID를 사용한다.
- 승인 대기 상태의 원본 Run은 그대로 남는다. 후속 Run은 시작 시점의 게시본을 읽고 원래 요청자에게 해당 도구와 연결이 여전히 허용되는지 다시 검사한다. 후속 Run의 `continues`와 원본의 `continuedBy`로 서로를 찾는다. 응답을 받지 못한 경우 원본을 먼저 다시 조회한다. 이미 처리했거나 해당 Run에 속하지 않는 질문은 409로 거절한다. 병합된 실행은 `mergedInto`를 따라간다.
- MySQL을 쓰면 재시작한 프로세스에서도 대화와 실행 ID로 같은 질문을 확인할 수 있다. 인증, 사용자와 조직의 대화 목록도 앱이 재시작 후 복원해야 한다.

[서버 예제와 HTTP 호출 순서](https://github.com/budeul-ai/stonetread/tree/main/admin#live-conversation-api) · [SDK 실행 API](api.md)

## 접근 경계

한 번 마운트한 관리 화면은 하나의 권한 범위에 속한다. 앱이 그 범위에 맞는 저장소와 Catalog를 제공한다. 여러 조직의 행을 포함한 저장소를 그대로 연결하면 목록에서도 전체 데이터가 노출될 수 있다. 조직별 스코프가 필요한 앱은 인증된 조직에 맞는 저장소와 라우터를 먼저 선택한다.

- 로그인 확인과 권한 부여를 앱 콜백에 위임한다. 허용된 사용자 정보가 없으면 거절한다. 조회 권한은 원문과 과거 이력을 읽을 권한까지 포함한다. 편집·삭제·테스트 권한은 따로 부여한다.
- 관리 API는 같은 출처의 전용 요청 헤더를 확인한다. 앱의 세션 정책과 CSRF 검사도 유지한다. 비밀값은 브라우저 입력, 목록, 로그, 오류 응답에 넣지 않는다.
- 읽기 전용 소스는 조회와 검사만 허용한다. 사용자 정의 소스에서 목록이 필요하면 앱이 열람 가능한 키를 제공해야 한다. 앱 DB를 직접 연결할 때는 Rust의 `AgentStore` 또는 Python의 `stonetread_admin.WritableSource`를 구현한다. 버전 비교, 조건부 수정과 삭제, 이력 추가를 한 트랜잭션에서 처리하며 삭제한 키는 재사용하지 않는다.
- 테스트는 기본 비활성이다. 독립 실행은 대화 이력을 격리하지만 외부 도구의 쓰기를 차단하지 않는다. 로컬 검증에서는 모의 모델과 임시 메모리 저장소만 사용했다.
- 승인 대기 중인 호출은 기존 승인 경로에서 처리한다. 관리자의 저장·테스트 권한은 다른 사람의 실행 승인 권한을 포함하지 않는다.

## 이번 범위와 후속 작업

이번 범위는 SDK에 연결할 수 있는 화면, Rust와 Python 어댑터, 로컬 적용과 회귀 검사다. 조직 간 동적 라우팅, 별도 게시 심사, 모든 대화의 Run 검색, 계정 연결과 비밀 저장, 운영 배포는 앱의 기존 기능과 별도 검토가 필요하다.

SDK 버전을 올릴 때는 동시 편집, 권한 변경 후 직접 API 요청, HTML이 포함된 원문, 삭제한 키 재사용, 파일 참조, 계정 교체, 테스트 실행 비활성화를 다시 확인한다.

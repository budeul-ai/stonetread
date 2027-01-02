# StoneTread 실행 예제

[빠른 시작](../../docs/examples/quickstart.md)과 [Components](../../docs/components/index.mdx)의 **전체 코드**에 표시되는 파일들이다. Rust 프로그램은 `src/bin/`, Python 프로그램은 `python/`에 있다. 아래 명령은 StoneTread 저장소 루트에서 실행한다.

[Rust](src/bin/import-paths.rs)와 [Python](python/import-paths.py)에서 같은 YAML을 등록하고 안내소 질문 하나에 답한다. 기본 실행 코드와 정의 발행에 필요한 명시적 import를 비교할 수 있다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin import-paths
python3 examples/handbook/python/import-paths.py
python3 examples/handbook/python/print-catalog.py
```

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin quickstart-weather
uv run --locked --project examples/handbook python examples/handbook/python/quickstart-weather.py
```

두 프로그램 모두 서울 날씨를 묻고 `weather`를 호출한 뒤 `서울은 맑고 12도입니다.`를 출력한다. 모델 응답과 날씨는 대본에 고정돼 있다. 다른 예제는 실행 명령의 파일 이름 또는 `--bin` 값을 바꾼다. Python은 CPython 3.14 이상 또는 3.14t 이상을 사용하고, 로컬 SDK 빌드에는 Rust 1.100 이상이 필요하다.

| 실행하려는 예제 | 준비 |
| --- | --- |
| [`standalone-letter`](src/bin/standalone-letter.rs) | 대화를 생성하지 않은 단발 편지에서 도서 조회 한 건을 허용한 방에 맡기고 원 요청을 확인한다. |
| [`catalogue-origin`](src/bin/catalogue-origin.rs) | 모델 대화에서 시작한 도서 조회 두 건을 역순으로 마치고 별도 표시 방에 원 글마다 한 번씩 답한다. |
| [`background-check`](src/bin/background-check.rs) | 모델의 예약 제안을 거부하고 원 요청에 허용된 조회 한 건만 실행한다. 같은 글에 대한 도구 호출 두 번을 한 Task로 제한한다. |
| [`parcel-archive`](src/bin/parcel-archive.rs) | 배송 업무의 저장소를 감싸고 실행 워커를 교체한 후 같은 승인 응답을 재전송한다. 운송장이 한 장만 출력되는지 확인한다. |
| [`keyed-input`](src/bin/keyed-input.rs) | 좌석 예약 승인 응답을 잃은 뒤 같은 결정을 재전송하고, 같은 요청 ID를 다른 좌석에 재사용하면 거절되는지 확인한다. |
| [`print-catalog`](src/bin/print-catalog.rs) · [Python](python/print-catalog.py) | 워커를 시작하지 않고 후보를 묶어서 검사한 뒤 판본을 발행한다. |
| [`library-chat`](src/bin/library-chat.rs) · [Python](python/library-chat.py) | 같은 [YAML](fixtures/library-chat.yaml)을 발행한다. 도서관 운영 시간을 바로 안내하고, 독립 검색이 진행되는 동안 다른 Agent에게 책 제목 확인을 맡긴다. |
| [`library-counter`](src/bin/library-counter.rs) | 기본 도구와 대출 Skill의 추가 도구를 구분하고 정책에서 `AgentResources`를 읽는다. |
| [`assembly-labels`](src/bin/assembly-labels.rs) | 같은 Agent를 조립하는 동안에만 원 요청 자료를 공유한다. |
| [`candidate-roster`](src/bin/candidate-roster.rs) | 해안 산책로 안내소가 두 후보의 요약을 전달한다. 선택된 물때 담당자만 실행하고 버스 담당자의 정의는 읽지 않는다. |
| [`observatory-limits`](src/bin/observatory-limits.rs) | 천문대의 연구 업무만 두 Task와 네 모델 단계로 제한한다. 같은 루트가 맡긴 날씨 확인은 계속 진행한다. 계정이나 DB 없이 `cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin observatory-limits`로 실행한다. |
| `reservation-receipt` | [방문자와 캘린더 소유자](src/bin/reservation-receipt.rs)가 다른 회의실 예약에서 응답이 끊긴다. 서비스의 예약은 한 건이고 SDK의 원 호출은 미확인 상태다. 기본은 메모리이며 `STONETREAD_HANDBOOK_MYSQL_URL`을 지정하면 전용 MySQL에 스키마를 적용하고 같은 검사를 실행한다. |
| [`trail-card`](src/bin/trail-card.rs) · [Python](python/trail-card.py) | 호수 산책로 안내소에서 저장된 Skill과 지도를 파일 시스템에 쓰지 않고 읽는다. 계정이나 DB가 필요 없다. |
| `packaged-skill` | [회의록 양식](src/bin/packaged-skill.rs)을 임시 폴더에 만들고 읽는다. 승인 대기 중에는 원래 호출에 읽기 분류만 있고, 사용자가 승인한 뒤에야 결과가 생긴다. |
| `shipping` | [문서 홈](https://budeul-ai.github.io/stonetread/)의 배송비 예제다. 기본 주문 금액은 32,000원이다. 무료 배송을 확인하려면 Python 명령 뒤에 `50000`, Cargo 명령 뒤에 `-- 50000`을 붙인다. |
| `runtime-tasks` | [두 개의 독립 작업과 후속 질문](../../docs/design/task-and-run.md)을 실행한다. 첫 Task의 모델 호출을 멈춘 상태에서 둘째 Task가 완료되고 두 답을 공유하면 마지막 질문이 단풍실을 선택한다. |
| `room-skills` | [회의실 조회와 예약](src/bin/room-skills.rs)에서 같은 정의를 쓰는 두 사람의 모의 캘린더를 구분한다. 조회 전용 Task에는 예약 도구가 보이지 않는다. 예약은 소유자가 승인한 뒤 한 번 실행한다. |
| `circulation-inbox` | [대출 데스크](src/bin/circulation-inbox.rs)에서 담당자별 승인을 구분하고 허용된 대화 세 곳의 업무와 마지막 글을 모아 읽는다. |
| `catalog-turns` | [자료실 두 곳](src/bin/catalog-turns.rs)이 담당자 정의를 공유해도 공개 이력이 섞이지 않는지 확인한다. 등록된 자원을 다시 조합하고, 새 Skill 등록이 필요한 경우에만 워커를 교체한다. [두 프로세스 시험](#catalog-turns)도 가능하다. |
| `print-shop` | [인쇄소의 스캐너와 라벨 프린터](src/bin/print-shop.rs). 같은 스캐너를 쓰는 두 작업에는 `exclusive`를 지정한다. 라벨은 병렬로 출력하고, 지도 스캔 취소가 확인되면 사진 스캔을 시작한다. 장비와 모델은 모의 실행한다. |
| `visit-request` | [도서관 열람 신청](src/bin/visit-request.rs). 실행 준비 시 열람실 업무인지 확인하고, 자료 도착과 방문 시간 입력 중 어느 실행에 답변이 남았는지 구분한다. 메모리 저장소와 합성 모델을 쓴다. |
| `app-proof-desk` | [조류 도감 인쇄 전 검토](https://budeul-ai.github.io/stonetread/examples/multi-agent/#proof-desk). 조판 인계와 도판 판본별 승인, 병렬 검토, 부적합 도판의 인쇄 보류를 외부 계정 없이 확인한다. [Rust 앱](src/bin/app-proof-desk.rs) · [조판 작업](src/bin/app-proof-desk/typesetter.rs) |
| `app-greenhouse` | [온실의 교대 기록](src/bin/app-greenhouse.rs). 공개 SDK로 재배 구역별 기억을 고른다. 지연된 갱신이 최신 기록을 덮지 않는지, 철회 직후 메모가 사라지는지 확인한다. |
| `app-index-jobs` | [문서 색인과 재검토](src/bin/app-index-jobs.rs). 앱이 제공한 저장소 어댑터로 중복 이벤트와 후속 작업을 처리한다. |
| `run-text` | 문서 색인 창에서 첫 조각을 받은 뒤 연결을 끊고 저장한 커서로 제목을 완성한다. 같은 대화의 다른 글이 섞이지 않고 모델 호출 횟수도 늘지 않는다. [Rust](src/bin/run-text.rs) · [Python](python/run-text.py) |
| `document-notice` | [자료실 알림](src/bin/document-notice.rs). 첫 응답을 잃은 편집자가 다른 글이 올라온 뒤 `Runtime::public_message`로 원본을 확인한다. 접수 ID가 같아도 작성자·본문·판본이 달라지면 확인을 보류한다. |
| `runtime-task-approval` | [위임 승인](../../docs/design/delegated-approvals.md)을 켜고 같은 Task의 메일 요청 두 건 중 한 건만 허용한다. 실제 메일을 보내지 않고 도구별 결과와 메모리에 기록한 수신자를 대조한다. [Rust](src/bin/runtime-task-approval.rs) · [Python](python/runtime-task-approval.py) |
| [`library-pickup`](src/bin/library-pickup.rs) | Rust 예제다. 예약 도서 두 권 중 한 권만 출고하도록 승인한다. 같은 저장소에서 런타임을 다시 열고 출고 기록과 기기의 바코드 응답을 대조한다. 바뀐 판본은 거절한다. 모의 서가와 스캐너로 오프라인에서 실행한다. |
| `app-local-toolset` | `#[toolset]`으로 이슈 조회와 종료를 묶고 승인 후 변경된 상태를 확인한다. 외부 서비스 없이 실행할 수 있다. |
| `app-document-versions` | Rust 전용. 앱이 `ArtifactStore`를 구현해 문서의 버전을 보관한다. 읽은 뒤 바뀐 문서에는 저장을 거절하고, 같은 호출을 다시 받으면 처음 버전을 돌려준다. `cargo test --locked --manifest-path examples/handbook/Cargo.toml --bin app-document-versions`로 런타임 재시작 뒤에도 한 Task에서 저장 한도가 유지되는지 확인한다. |
| `app-gallery-guide` | [호환 서버의 첨부와 응답 형식](https://budeul-ai.github.io/stonetread/components/model-provider/#chat-options). 로컬 모의 서버에서 전시 카드와 설명서를 전송하고 실제 소장품 조회 도구를 호출한다. SSE·JSON, 조회 전 오류, 실행 취소를 외부 키 없이 확인한다. [Rust 앱](src/bin/app-gallery-guide.rs) |
| `app-toolset-responses` | `--features openai-responses`를 추가한다. 키 없이 로컬 HTTP 서버에서 세 전송 방식으로 단위를 변환한다. [실행 명령과 요청 JSON](https://budeul-ai.github.io/stonetread/components/model-provider/#tool-groups) |
| `store-mysql`, `operations-takeover` | [Store](../../docs/components/store.mdx)의 전용 MySQL과 `STONETREAD_HANDBOOK_MYSQL_URL`. `operations-worker`는 변수가 없으면 메모리에서 실행한다. |
| `gemini-approval` | `GEMINI_API_KEY`를 설정하면 실제 Gemini가 임의의 슬롯을 조회한다. 승인 대기 중 Runtime을 다시 열고, 승인 후 로컬 장부에 한 번만 기록했는지와 영수증을 검증한다. 기본값은 `gemini-3.5-flash-lite`이며 `STONETREAD_GEMINI_MODEL`로 함수 호출과 JSON 응답을 함께 지원하는 다른 Gemini 모델 ID를 지정할 수 있다. API 비용이 발생할 수 있다. [Rust](src/bin/gemini-approval.rs) · [Python](python/gemini-approval.py) |
| `model-provider` | [ModelProvider](../../docs/components/model-provider.mdx)의 로컬 HTTP 모델 서버 또는 호환 엔드포인트. |
| `model-access` | [대출 조회](src/bin/model-access.rs) 도중 권한이 회수되면 도구 결과를 다음 모델 요청에 보내지 않는다. |
| `community-hall` | [공용 시설 예약](src/bin/community-hall.rs)에서 같은 함수로 MCP 서버 두 개를 등록하고 자식의 승인·거절·철회와 응답 유실 뒤 원본 확인을 검증한다. `cargo run --locked --offline --manifest-path examples/handbook/Cargo.toml --bin community-hall`로 실행한다. |
| `carrier-mcp` | [McpToolset](../../docs/components/mcp.mdx)의 Deskhand MCP 서버. |
| `seed-kiosk` | [씨앗 도서관](src/bin/seed-kiosk.rs)이 모델·Agent 없이 `call_once_for`로 예약을 전송한다. 소유자 불일치, 인자 변경, 응답 유실 뒤 중복 접수를 확인한다. |
| `rain-gauge` | [강우 관측소](src/bin/rain-gauge.rs)가 중복 키가 있는 접수 응답을 받는다. 같은 관측을 다시 보내지 않고 조회 도구로 원본을 대조한다. `cargo run --locked --offline --manifest-path examples/handbook/Cargo.toml --bin rain-gauge`로 실행한다. |
| `exhibit-pass` | [전시장 안내 Agent](src/bin/exhibit-pass.rs)의 도구가 모순된 예약 응답에 `ToolContext::forbid_unknown_retry()`를 적용한다. 같은 Agent가 별도로 조회할 때는 기존 재시도가 동작한다. `cargo run --locked --offline --manifest-path examples/handbook/Cargo.toml --bin exhibit-pass`로 실행한다. |
| `bicycle-station` | [자전거 대여소](src/bin/bicycle-station.rs)에서 열쇠 배출 응답을 잃은 뒤 같은 입력으로 새 호출이 승인된다. `inspect_attempt()`로 앞선 호출을 확인해 두 번째 전송을 보류하고, 표시등 조회는 `inspect_admission()`으로 해당 호출만 확인한다. `cargo run --locked --offline --manifest-path examples/handbook/Cargo.toml --bin bicycle-station`으로 실행한다. |
| `reading-room` | [지도 열람실](src/bin/reading-room.rs)에서 한 판본의 열람만 허용한다. `ToolContext::recheck_grant()`로 스캔 전 철회와 스캔 뒤 공개 전 철회를 구분한다. |
| `observatory` | [천문관 시간표](src/bin/observatory.rs)를 `Agent::builder(...).toolset(...)`으로 조회한다. 두 사용자의 세션 격리와 승인·거절·철회, 401·404 후 재전송 방지와 세션 정리를 확인한다. |
| `streaming-server`, `app-server` | [서버 가이드](../../docs/examples/server.md)에 있는 로컬 서버를 하나 실행하고 다른 터미널이나 브라우저에서 요청을 보낸다. |
| [`trail-notice`](python/trail-notice.py) | Python으로 산책로 안내 문구를 요청한다. 연결이 끊긴 뒤 같은 Skill과 요청 ID로 대화 기록을 읽고 모델이 한 번만 호출됐는지 확인한다. 외부 계정 없이 실행한다. |
| `reference-approval-http` | [Python API 레퍼런스](../../docs/design/python-api.html)의 승인 요청을 두 번째 터미널에서 보낸다. |

## 저장한 대화와 정의 재사용하기 <a id="catalog-turns"></a>

`cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin catalog-turns`는 모의 모델과 메모리 저장소만 쓴다. 서로 다른 독자의 공개 답변을 구분하고, 한 독자에게도 비공개 초안이 다음 독립 Task로 전달되지 않는지 확인한다. 같은 메시지를 재전송하면 원래 Task를 돌려준다.

등록된 Skill을 교체한 뒤 편집자는 `AgentStore::get_revision`으로 이전 역할 정의와 변경자를 확인한다. 다음 독자 요청에는 현재 정의가 적용된다.

프로세스 재시작까지 확인하려면 비어 있는 전용 MySQL 데이터베이스를 준비하고 `DESK_MYSQL_URL`을 설정한다. `publish`가 테이블을 만들고 예제 자료를 쓴다. `reopen`은 같은 DB를 다시 열고 새 Skill을 등록한 뒤 첫 답변과 새 지침을 확인한다. 기존 앱의 DB에 실행하지 않는다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin catalog-turns -- publish
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin catalog-turns -- reopen
```

## 동적으로 Agent 등록하기 <a id="agents"></a>

[정의](fixtures/agents/devops.yaml)와 [지침](fixtures/agents/devops.md)을 두 언어에서 함께 사용한다. 두 예제는 외부 모델을 호출하지 않고 `서비스는 정상입니다.`를 출력한다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin agents-yaml
uv run --locked --project examples/handbook python examples/handbook/python/agents-yaml.py
```

### 로컬 HTTP 서버

[Rust](src/bin/agent-definitions.rs)와 [FastAPI](python/agent-definitions.py) 중 하나를 실행한다. 두 예제 모두 `127.0.0.1:8789`에서 테스트용 계정 한 명과 대화 `t1`을 사용한다. 합성 데이터만 넣는다. 실제 서비스에서는 앱의 인증, 프로젝트 멤버십과 게시 권한 검사를 연결한다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin agent-definitions
# 또는
uv run --locked --project examples/handbook python examples/handbook/python/agent-definitions.py
```

다른 터미널에서 다음 순서로 호출한다. 등록은 201을 반환한다. 첫 실행을 마친 뒤 수정하면 다음 실행에 바뀐 지침이 적용된다. Rust 로컬 모델은 검증용 지침을 그대로 출력하고 Python 모델은 고정된 답을 돌려준다.

```sh
base=http://127.0.0.1:8789
auth='Authorization: Bearer demo-editor'
curl -fsS -H "$auth" "$base/agents" --json '{"key":"devops","model":"local","instructions":"첫 번째 지침"}'
curl -fsS -H "$auth" "$base/threads/t1/runs" --json '{"agent":"devops","message":"상태 확인"}'
curl -fsS -H "$auth" -H 'If-Match: "1"' -X PUT "$base/agents/devops" --json '{"key":"devops","model":"local","instructions":"두 번째 지침"}'
curl -fsS -H "$auth" "$base/threads/t1/runs" --json '{"agent":"devops","message":"다시 확인"}'
curl -fsS -H "$auth" "$base/agents/devops/history"
```

수정 요청을 같은 버전으로 다시 보내면 409다. 최신 정의는 `GET /agents/devops`로 읽는다. 삭제는 `DELETE /agents/devops`에 현재 버전의 `If-Match`를 보내면 된다. 삭제된 키는 이전 승인이 남아 있을 수 있으므로 재사용할 수 없다.

Rust 서버는 `STONETREAD_HANDBOOK_MYSQL_URL`에 전용 테스트 데이터베이스를 지정하면 마이그레이션을 적용하고 정의와 실행 이력을 그곳에 보관한다. 같은 URL을 쓰는 두 번째 서버를 `--bin agent-definitions -- 8790`으로 시작하면 다른 프로세스에서 등록한 정의를 실행할 수 있다.

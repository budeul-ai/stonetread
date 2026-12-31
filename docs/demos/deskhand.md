# Deskhand 예제 앱

Deskhand는 온라인 상점의 고객 지원 앱이다. 상담 agent `support`가 주문을 조회하고 환불 규정을 읽는다. 주문을 변경해야 하면 운영 agent `ops`에게 넘긴다. `ops`는 승인을 받아 환불을 실행하고, 택배사의 MCP 도구로 수거를 예약한다. 두 워커가 같은 MySQL을 사용하므로 다른 워커에 재접속해도 대화와 승인 요청을 확인할 수 있다.

## Store 연결과 전체 프로젝트

각 워커는 같은 상점 DB와 실행 기록 저장소에 연결하고 고유한 워커 이름으로 `Runtime`을 시작한다. `DATABASE_URL`은 주문을 읽고 쓰는 상점 DB다. `DESKHAND_STORE_URL`을 지정하면 실행 기록은 그 주소를 통해 저장한다. `--scripted`를 지정하면 같은 주문·승인 흐름을 API 키 없이 실행할 수 있다.

```rust
let shop = Shop::connect(&a.db_url).await?;
let store_url = std::env::var("DESKHAND_STORE_URL").unwrap_or_else(|_| a.db_url.clone());
let store = MysqlStore::connect(&store_url).await?;
store.migrate().await?;
```

[전체 코드](../../examples/deskhand/src/main.rs)

서버, CLI, MCP 데모 서버, Skill, 테스트와 시나리오가 [전체 프로젝트 ZIP](/downloads/deskhand.zip)에 들어 있다. 저장소의 `examples/deskhand`에서 바로 실행하거나, ZIP을 풀어 같은 저장소의 `examples/` 바로 아래 다른 이름으로 둔 뒤 아래 명령에서 해당 경로로 이동한다.

## 구조

```text
 화면(deskhand-cli, 브라우저)                       택배 회사(deskhand-mcp)
   |  POST /threads/{id}/runs  (AG-UI body, SSE)        ^  Streamable HTTP, MCP 2026-07-28
   |  GET  /threads/{id}/events (SSE, Last-Event-ID)    |  계정마다 bearer 토큰
   v                                                    |
 +-----------------------+   +-----------------------+  |
 | deskhand  desk-a      |   | deskhand  desk-b      |--+
 | :18081  Runtime       |   | :18082  Runtime       |
 +-----------+-----------+   +-----------+-----------+
             |  (S8: dbproxy :18090 를 거칠 수 있다)  |
             v                                       v
 +-----------------------------------------------------------+
 | MySQL st_deskhand                                         |
 |   st_*  : 프레임워크(run, 메시지, 이벤트, 질문, 승인 ...)   |
 |   app_* : 앱(주문, 도구가 남긴 일, 피드, 참여자, 스위치)    |
 +-----------------------------------------------------------+
```

두 프로세스는 서로를 모른다. 한 쪽이 죽거나 내려가면 다른 쪽이 run을 이어 받는다.

## 파일

| 파일 | 내용 |
| --- | --- |
| `src/shop.rs` | 상점 데이터와 실행 대상 식별. 메모리와 MySQL의 `app_*` 테이블을 지원한다 |
| `src/tools.rs` | 운영 도구 그룹 `OpsTools`, 독립 도구와 클라이언트 도구 `confirm_address`의 설명 |
| `src/agents.rs` | `AgentResolver`(`Desk`), `ContextSource`(`Notices`), 스킬, MCP toolset `carrier` |
| `src/observers.rs` | observer 셋(`feed`, `audit`, `handoff`), `may_answer`, 앱의 gate |
| `src/model.rs` | 모델 요청을 파일에 적는 `Recorder`, `--scripted`의 `DirectiveModel` |
| `src/server.rs` | axum 엔드포인트 |
| `src/main.rs` | 서버 프로세스 |
| `src/bin/deskhand-cli.rs` | 터미널 화면. AG-UI 본문을 보내고 화면이 받는 이벤트를 한 줄씩 찍는다 |
| `src/bin/deskhand-mcp.rs` | 택배 회사의 작은 MCP 서버. 요청마다 계정을 `var/mcp-calls.jsonl`에 남긴다 |
| `src/bin/dbproxy.rs` | 서버와 MySQL 사이의 TCP 프록시. 바이트를 붙잡아 DB를 느리게 만든다 |
| `skills/` | `refund-policy.md`(늦게 읽는 스킬), `shipping-faq/`(디렉터리 스킬) |
| `tests/desk.rs` | 역할별 도구 공개, 상점 변경 차단, 같은 MySQL 상점에서 워커 간 환불 승인 재개 |
| `tests/findings.rs` | 승인, 실행 인계, 도구 결과 크기에 대한 회귀 테스트 |
| `scenarios/` | 시나리오 S1~S22. 끝에 `RESULT: PASS` 또는 `FAIL` |

## 도구

### 주문 도구와 택배사 도구 등록하기

[`OpsTools`](../../examples/deskhand/src/tools.rs)는 같은 `Shop`을 공유하는 메서드 여섯 개를 [로컬 도구 그룹](../components/tools.mdx#local-toolset)으로 묶는다. `#[toolset]`의 `flat_names = "preserve"` 설정 덕분에 모델 지침과 대본은 `refund_order`처럼 기존 함수명을 그대로 쓴다. [역할별 Agent 구성](../../examples/deskhand/src/agents.rs)에서 `ops`만 이 그룹을 받는다.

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

- `.tool_group(...)`은 `refund_order`, `add_order_note`, `sync_inventory`, `slow_report`, `slow_export`, `export_order_history`를 현재 워커에서 실행한다.
- `.tool(...)`은 독립 함수 하나를 등록한다. 두 역할이 쓰는 `lookup_order`와 상담 전용 `list_orders`에도 `.with_target(self.shop.target().clone())`으로 같은 상점을 지정한다.
- `.toolset(...)`은 `DESKHAND_CARRIER_URL`이 설정됐을 때 [택배사 MCP 서버](../components/mcp.mdx)의 도구를 연결한다. 앱은 모델의 `carrier__book_pickup` 호출을 택배사의 `book_pickup`으로 전달한다.

### 승인한 상점이 맞는지 확인하기

예를 들어 Alice가 주문 `A-1001`에 대해 500센트 환불을 승인하면 같은 상점에 연결된 다른 워커도 이어서 처리할 수 있다. 주문 번호와 소유자가 같아도 상점이 다르면 [승인 처리 함수](../../examples/deskhand/src/observers.rs)가 답변을 거절한다.

[Shop](../../examples/deskhand/src/shop.rs)은 MySQL 쓰기 서버 한 대를 전제로 서버 UUID, 데이터베이스 이름, 실제 접속 계정(`CURRENT_USER()`)을 해시해 `ToolTarget`을 만든다. 새 연결을 열 때마다 대상이 일치하는지 확인한다. 로컬 환불 질문의 `target`에 이 대상 키가 들어간다. 별도 인증 연결이 없어 `account`와 `toolset`은 비어 있다. 키는 모델에 전달하지 않는다. 쓰기 서버나 계정을 교체하기 전에는 [미결 승인 처리 안내](../components/permissions.mdx#tool-target)를 확인한다.

### 역할별 도구와 승인 조건

| 도구 | agent | 성질 |
| --- | --- | --- |
| `lookup_order` | 둘 다 | 주문 한 건 조회, `idempotent` |
| `list_orders` | support | 주문 목록 조회, `idempotent` |
| `refund_order` | ops | gate가 묻는다. "이 thread에서 계속"을 내놓는다(키 `shop.refund:{주문}`). 500달러가 넘으면 거절. 답은 주문의 주인만(`may_answer`) |
| `add_order_note` | ops | 다시 실행하면 메모가 둘이 된다(`idempotent` 아님). `delay_secs`로 느리게 |
| `sync_inventory` | ops | `idempotent`. tool call id로 중복을 막는다 |
| `slow_report` | ops | 오래 걸리고 중지를 듣는다(`cx.cancelled()`) |
| `slow_export` | ops | 오래 걸리고 중지를 듣지 않는다 |
| `export_order_history` | ops | 1 MiB가 넘는 결과(약 1.4 MB) |
| `check_warehouse` | 둘 다 | 언제나 실패한다 |
| `run_diagnostics` | ops | panic한다 |
| `confirm_address` | support | 클라이언트 도구. 화면이 실행한다 |
| `carrier__track_parcel` | ops | MCP. gate가 연다, `idempotent` |
| `carrier__book_pickup` | ops | MCP. 계정의 주인(`user:sam`)이 승인한다 |
| `ask_user`, `read_skill`, `read_skill_file` | | 프레임워크의 도구 |

Deskhand는 Runtime gate를 등록한다. `support`가 분실 배송 안내문을 읽으려면 먼저
`read_skill(name="shipping-faq")`로 배송 FAQ를 활성화한 뒤
`read_skill_file(name="shipping-faq", path="references/lost-parcel.md")`를 호출한다.
환불 정책 `refund-policy`만 읽은 상태에서는 배송 FAQ의 파일을 열 수 없다.
[Skill 읽기 승인](../components/skills.mdx)

시나리오는 `POST /admin/flags/{이름}`으로 `app_flags`를 바꿔 다음 조건을 제어한다.

`ops_broken`,
`support_broken`(resolver 실패), `notices_broken`(context source 실패), `audit_ok`(꺼져 있으면 audit
observer가 언제나 실패), `gate_hang`(앱의 gate가 돌아오지 않는다), `carrier_account`, `carrier_owner`,
`ops_max_steps`, `handoff_off`.

## 실행

저장소 루트에서 다음 명령으로 데모를 빌드한다. 이후 명령은 모두 `examples/deskhand` 디렉터리에서 실행한다.

```sh
cd examples/deskhand
export CARGO_TARGET_DIR="$PWD/../../target"
cargo build --locked --bins
```

데모 전용 MySQL 데이터베이스를 만들고 `DATABASE_URL`을 설정한다. 환경 변수를 생략하면 `mysql://root:stonetread-root@127.0.0.1:3316/st_deskhand`를 사용한다. 서버가 시작할 때 StoneTread 스키마를 적용하고 예제 앱의 테이블을 준비한다.

아래 명령은 MCP 서버와 워커 둘을 실행한다. `--scripted` 모드는 메시지에 적힌 대본으로 모델 응답을 재현하므로 API 키 없이 승인·재접속·인계를 시험할 수 있다.

```sh
export DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp
"$CARGO_TARGET_DIR/debug/deskhand-mcp" --port 18085 &
"$CARGO_TARGET_DIR/debug/deskhand" --scripted --port 18081 --worker desk-a &
"$CARGO_TARGET_DIR/debug/deskhand" --scripted --port 18082 --worker desk-b &
```

실제 모델로 대화하려면 워커를 시작하는 환경에 `QWEN_API_KEY`를 설정하고 `--scripted`를 뺀다. 서비스 주소는 `QWEN_BASE_URL`로 변경할 수 있다. 데모의 기본 모델은 `qwen3.6-flash`다.

대본 예시는 다음과 같다.

```text
@ops
#script ops
call add_order_note {"order_id": "A-1001", "note": "x", "delay_secs": 20}
text Done.
```

대본에서 지원하는 명령은 다음과 같다.

`call 이름 JSON`, `calls 이름 JSON && 이름 JSON`, `text 글`, `slowtext MS 글`(낱말 하나에 MS
밀리초), `say MS 글 || 이름 JSON`(글 뒤에 같은 응답에서 도구 호출), `fail 글`, `repeat N call 이름 JSON`.

나머지 설정은 다음 환경 변수로 바꾼다.

`DESKHAND_CONTEXT_WINDOW`(기본 131072), `DESKHAND_KEEP_RECENT`(20),
`DESKHAND_LEASE_SECS`(15), `DESKHAND_SHUTDOWN_SECS`(20), `DESKHAND_CHARS_PER_SEC`(0이면 받는 대로),
`DESKHAND_MAX_TOKENS`(600), `DESKHAND_MAX_ATTEMPTS`(5), `DESKHAND_CLIENT_TOOL_SECS`(120),
`DESKHAND_STORE_URL`(프레임워크의 저장소만 다른 주소로, S8의 프록시), `DESKHAND_OBSERVER_RETRY_SECS`(실패하는
observer를 다시 부르는 기간, 기본 24시간).

### 화면 대신 CLI

데모는 `X-User` 헤더를 사용자 ID로 사용한다. CLI는 이벤트마다 순번과 경과 시간을 표시한다. `#-`는 해당 프레임에 커서가 없다는 뜻이다.

```sh
CLI="$CARGO_TARGET_DIR/debug/deskhand-cli"
thread="guide-$(date +%s)"
"$CLI" send "$thread" alice '@support
#script support
call lookup_order {"order_id":"A-1001"}
text 주문 조회를 마쳤습니다.'
"$CLI" history "$thread" alice
```

`send`는 답변을 받을 때까지 SSE를 읽는다. `history`에서 같은 thread의 기록을 확인한다. 다른 터미널에서 `watch`를 실행하면 연결을 열어 둔 채 새 이벤트를 받는다. 승인·브라우저 도구·재접속에 필요한 입력을 준비하는 명령은 전체 프로젝트의 `scenarios/s02-approvals.sh`, `s03-client-tool.sh`, `s13-sse.sh`에 있다.

## 엔드포인트

| 엔드포인트 | 하는 일 |
| --- | --- |
| `POST /threads/{id}/runs?after=` | 입력과 실행 예약을 함께 저장하고 대화가 한가해질 때까지 SSE로 전달 |
| `POST /threads/{id}/messages` | 도는 중에 온 메시지와 답. 202 |
| `GET /threads/{id}/events?after=&follow=1` | 구독. `Last-Event-ID`를 읽는다 |
| `GET /threads/{id}` | 대화 스냅숏 |
| `POST /threads/{id}/stop` | `cancel_thread` |
| `POST /threads/{id}/questions/{q}/answer` | `{"choice": "once"/"thread"/"always"/"reject", "reason"}` |
| `POST /threads/{id}/archive`, `DELETE /threads/{id}` | 보관, 삭제 |
| `GET /threads/{id}/stored` | 숨은 메시지까지 저장된 메시지 |
| `/admin/...` | 시나리오용: 스위치, 도구가 남긴 일, 피드, run 목록 |

## 한 메시지에 여러 Agent를 부를 때

두 POST 경로 모두 메시지와 실행 예약을 한 번에 저장한다. 각 사용자 메시지의 첫 호명 순서를 따르며 같은 Agent를 여러 번 불러도 한 번만 예약한다. 아무도 부르지 않은 글은 `support`가 맡는다.

| 제출한 사용자 메시지 | 처리 방식 |
| --- | --- |
| 모두 같은 Agent 한 명을 가리킴 | `agui::accept`로 접수한다. 추가 요청은 일반 대기열과 실행 중 입력 병합 규칙을 따른다. |
| 한 글이 여러 Agent를 부르거나 글마다 대상이 다름 | `agui::dispatch`에 메시지별 실행 계획을 넘긴다. Store는 새 일반 메시지에만 계획을 만들고 재전송된 이력은 건너뛴다. |
| 질문의 답이나 브라우저 도구 결과만 제출 | 해당 작업을 이어간다. 새 상담 요청은 만들지 않는다. |

예를 들어 예전 글이 `@ops`를 불렀어도 새 글이 “배송일을 알려 주세요”라면 새로 예약하는 Agent는 `support` 한 명이다. 혼합 이력의 새 글은 개별 계획으로 처리한다. 화면 도구는 허용 목록의 `confirm_address`만 `support`에 제공한다.

아래 대본을 보내면 `support`가 끝난 뒤 `ops`가 상담 결과를 읽고 주문을 조회한다. 첫 단계가 실패하거나 취소되면 두 번째 단계는 건너뛴다. 화면 도구 결과를 기다릴 때는 해당 결과를 받아 첫 단계가 성공해야 다음 Agent가 시작한다. [실행 순서와 재개](../design/multi-agent.md)

```sh
"$CLI" send "pair-$(date +%s)" ivy '@support @ops
#script support
text 주문 A-1002를 확인해 주세요.
#script ops
call lookup_order {"order_id":"A-1002"}
text 주문 조회를 마쳤습니다.'
```

일반 상담에서 `support`의 답변이 `@ops`를 부르면 `handoff` Observer가 운영 Agent에게 넘긴다. 현재 실행 계획에 이미 `ops`가 있으면 중복 예약하지 않는다.

## 테스트 {#deskhand-tests}

`examples/deskhand`에서 실행한다. 데모 서버와 외부 모델 API 키는 필요 없다. [테스트 코드](../../examples/deskhand/tests/desk.rs)는 `ScriptedProvider`로 응답을 고정한다.

```sh
cargo test --locked
```

`ops_group_keeps_public_names_and_does_not_leak_into_support`는 상담 Agent에게 운영 도구가 노출되지 않는지 확인한다. `a_pending_refund_cannot_move_to_a_different_shop`은 메모리 상점을 바꿔 승인하면 `ANSWER_NOT_ALLOWED`가 반환되고 두 상점 모두 환불 기록이 없는지 확인한다.

### MySQL로 워커 간 승인 재개 확인하기

테스트용 MySQL 서버와 임시 데이터베이스를 생성하고 삭제할 수 있는 계정이 필요하다. 아래 주소는 저장소의 `compose.yaml` 기본값이다. `STONETREAD_TEST_MYSQL_URL`에는 **데이터베이스 이름을 뺀 서버 주소**를 넣는다.

```sh
STONETREAD_TEST_MYSQL_URL=mysql://root:stonetread-root@127.0.0.1:3316 \
STONETREAD_REQUIRE_MYSQL=1 \
cargo test --locked --test desk mysql_workers_on_the_same_shop_can_resume_a_refund -- --exact
```

1. `first` 워커가 주문 `A-1001`의 500센트 환불 승인을 요청한 뒤 종료된다.
2. `second` 워커가 별도 연결로 같은 상점과 실행 기록을 열고 Alice의 승인을 처리한다.
3. 환불 기록이 한 건이며 실행 워커가 `second`인지 검사한다.

두 환경 변수를 모두 생략하면 MySQL 검증을 건너뛴다. `STONETREAD_REQUIRE_MYSQL=1`을 설정하면 URL 누락도 실패로 처리한다.

`tests/admission.rs`는 로컬 HTTP로 이력 재전송과 여러 Agent의 실행 순서를, `tests/findings.rs`는 승인과 인계 관련 회귀를 검사한다. `tests/round3.rs`는 메모리 저장소를 공유하는 두 Runtime으로 승인 만료, 워커 종료, 재시도와 늦게 도착한 클라이언트 결과를 검증한다.

## 시나리오

`scenarios/run-all.sh`가 모두 돌린다. 하나씩 돌려도 된다(`bash scenarios/s05-kill-mid-tool.sh`).
스크립트는 서버, MCP 서버, 프록시를 띄우고 끝에 내리며, 키가 로그와 데이터베이스에 새지 않았는지 센다.
S1, S11, S16의 e는 실제 모델을 쓰고 나머지는 `--scripted`다.

| 시나리오 | 보여 주는 것 |
| --- | --- |
| S1 `s01-conversation` | 실제 모델과 여러 차례 대화. 답하는 중에 같은 사람이 더 쓴다. 두 사람이 한 thread에 |
| S2 `s02-approvals` | 승인을 묻고, 답할 수 없는 사람이 답하고(403), "이 thread에서 계속", 거절, 승인한 뒤 중지 |
| S3 `s03-client-tool` | 클라이언트 도구의 왕복. 다른 사람이 보낸 결과(403) |
| S4 `s04-two-agents-setup-fails` | 한 메시지가 agent 둘을 부른다. 답을 읽지 않은 agent의 조립이 실패한다 |
| S5 `s05-kill-mid-tool` | 도구 도중의 `kill -9`. idempotent가 아닌 도구와 idempotent인 도구. 인계 시간, 모델이 받는 글, 화면 |
| S6 `s06-stop-on-last-words` | 승인으로 끝나는 답의 마지막 글자가 나가는 중에 중지 |
| S7 `s07-sigterm-handover` | 한 run 안에서 SIGTERM 세 번. 넘겨주기, 실패로 세는지, `worker.shutdown_timeout`보다 긴 단계 |
| S8 `s08-slow-db` | 프록시로 DB를 5초, 30초 멈춘다 |
| S9 `s09-mcp-kill-account` | MCP 호출 도중 `kill -9`, 그 사이에 toolset의 계정을 바꾼다 |
| S10 `s10-stop-slow-tool` | 느린 도구 도중 중지, 그다음 새 메시지 |
| S11 `s11-long-run-compaction` | 작은 context window에서 도구 30단계(압축), 그리고 `max_steps` |
| S12 `s12-large-result` | 1 MiB가 넘는 도구 결과가 모델, 저장소, 화면에 어떻게 가는가 |
| S13 `s13-sse` | `Last-Event-ID`로 답 도중에 다시 붙기, 열린 승인이 있을 때 붙기, 두 번째 화면 |
| S14 `s14-archive-delete` | run이 도는 thread를 보관하고 지운다 |
| S15 `s15-failures` | 늘 실패하는 observer, panic하는 도구, 돌아오지 않는 gate와 중지 |
| S16 `s16-own` | SIGTERM 여섯 번과 `worker.max_attempts`, 모델 실패, 답과 새 메시지를 한 요청에, 일하는 중의 합치기, thread를 건너는 run 요약(실제 모델) |
| S17 `s17-approval-carriers-fail` | 승인한 호출을 이어 갈 run이 모두 시작 전에 실패한다. 호출은 `failed`, 모델과 화면이 까닭을 받는다 |
| S18 `s18-handover-young-old` | SIGTERM으로 넘긴 run을 막 뜬 프로세스와 오래 뜬 프로세스가 각각 얼마 만에 가져가는가 |
| S19 `s19-observer-gives-up` | 늘 실패하는 observer를 `worker.observer_retry_for`(20초) 뒤에 그만두고 ERROR 한 줄을 남긴다 |
| S20 `s20-sigterm-many` | 한 run 안에서 SIGTERM으로 열 번 넘기고, 넘길 때마다 다른 프로세스가 가져가는 시간을 잰다 |
| S21 `s21-long-thread` | 끝난 run이 100개인 긴 thread: 메시지 목록 전체를 실은 요청, 그 thread의 중지, thread 30개를 한꺼번에. 시간을 잰다(`perf_long_thread.py`). `PERF_BIN`, `PERF_DB`로 다른 빌드를 다른 데이터베이스에서 돌려 견준다 |
| S22 `s22-answer-then-die` | 답을 받은 프로세스를 답한 직후에 `kill -9`해도 다른 프로세스가 호출을 한 번 실행한다. 답 도중에 끊긴 화면이 다른 프로세스에 `Last-Event-ID`로 다시 붙는다 |

`var/`에 서버의 로그, 모델 요청의 기록(`model-requests-<worker>.jsonl`), MCP 서버의 기록, 시나리오의 출력이
남는다.

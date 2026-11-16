# deskhand

작은 온라인 가게(Teacup & Co)의 팀 help desk 서버다. 사람들이 thread에 글을 쓰고, agent 둘이 그 안에서
일한다. 프레임워크를 처음부터 끝까지 실제 모델로 써 보려고 만든 앱이고, 프레임워크의 저장소 밖에 있는 앱처럼
따로 선 package다(빈 `[workspace]`, 자기 `Cargo.lock`, `../../crates/stonetread`에 대한 path 의존).

- `support`: 손님과 이야기한다. 주문을 찾아보고, 주소 확인을 화면에 맡기고(클라이언트 도구), 환불 규정을
  스킬로 읽는다. 주문에 손을 대야 하면 `@ops`를 부른다.
- `ops`: 주문에 손을 댄다. 환불(승인 필요), 메모, 재고 맞추기, 보고서와 내보내기, 택배 회사의 MCP 서버.

## 구조

```text
 화면(deskhand-cli, 브라우저)                       택배 회사(deskhand-mcp)
   |  POST /threads/{id}/runs  (AG-UI body, SSE)        ^  Streamable HTTP, MCP 2025-11-25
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
| `src/shop.rs` | 가게의 데이터. 서버는 MySQL의 `app_*` 테이블, 테스트는 메모리 |
| `src/tools.rs` | `#[tool]` 도구 전부와 클라이언트 도구 `confirm_address`의 설명 |
| `src/agents.rs` | `AgentResolver`(`Desk`), `ContextSource`(`Notices`), 스킬, MCP toolset `carrier` |
| `src/observers.rs` | observer 셋(`feed`, `audit`, `handoff`), `may_answer`, 앱의 gate |
| `src/model.rs` | 모델 요청을 파일에 적는 `Recorder`, `--scripted`의 `DirectiveModel` |
| `src/server.rs` | axum 엔드포인트 |
| `src/main.rs` | 서버 프로세스 |
| `src/bin/deskhand-cli.rs` | 터미널 화면. AG-UI 본문을 보내고 화면이 받는 이벤트를 한 줄씩 찍는다 |
| `src/bin/deskhand-mcp.rs` | 택배 회사의 작은 MCP 서버. 요청마다 계정을 `var/mcp-calls.jsonl`에 남긴다 |
| `src/bin/dbproxy.rs` | 서버와 MySQL 사이의 TCP 프록시. 바이트를 붙잡아 DB를 느리게 만든다 |
| `skills/` | `refund-policy.md`(늦게 읽는 스킬), `shipping-faq/`(디렉터리 스킬) |
| `tests/desk.rs` | 앱의 테스트. 정해 둔 대로 답하는 모델과 메모리 저장소, 네트워크 없음 |
| `tests/findings.rs` | 프레임워크에서 찾은 문제의 가장 작은 재현. 실패하는 테스트가 열린 문제다 |
| `scenarios/` | 시나리오 S1~S16. 끝에 `RESULT: PASS` 또는 `FAIL` |

## 도구

| 도구 | agent | 성질 |
| --- | --- | --- |
| `lookup_order`, `list_orders` | 둘 다 / support | 읽기, `idempotent` |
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

앱의 스위치(`app_flags`, `POST /admin/flags/{이름}`)로 시나리오가 실패를 만든다: `ops_broken`,
`support_broken`(resolver 실패), `notices_broken`(context source 실패), `audit_ok`(꺼져 있으면 audit
observer가 언제나 실패), `gate_hang`(앱의 gate가 돌아오지 않는다), `carrier_account`, `carrier_owner`,
`ops_max_steps`, `handoff_off`.

## 실행

빌드. 프레임워크의 저장소 안에 있지만 따로 선 package다.

```sh
cd examples/deskhand
export CARGO_TARGET_DIR=$PWD/../../target/dogfood
cargo build
```

MySQL에 데이터베이스 하나(`st_deskhand`)가 있어야 한다. 서버가 처음 뜰 때 프레임워크의 스키마를 올리고
(`migrate`), 앱의 테이블을 만든다. 주소는 `DATABASE_URL`이고, 없으면
`mysql://root:stonetread-root@127.0.0.1:3316/st_deskhand`다.

실제 모델은 `QWEN_API_KEY`와 `QWEN_BASE_URL`에서 읽는다(`qwen_cloud()`). 키는 대화형 셸에만 있으므로
`zsh -ic`로 띄운다. 모델은 `qwen3.6-flash`이고, 생각은 끄고 출력은 요청마다 600 토큰까지다.

```sh
# MCP 서버, 그리고 프로세스 둘
$CARGO_TARGET_DIR/debug/deskhand-mcp --port 18085 &
zsh -ic 'cd examples/deskhand && DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp exec $CARGO_TARGET_DIR/debug/deskhand --port 18081 --worker desk-a' &
zsh -ic 'cd examples/deskhand && DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp exec $CARGO_TARGET_DIR/debug/deskhand --port 18082 --worker desk-b' &
```

`--scripted`를 붙이면 실제 모델 대신 `DirectiveModel`이 답한다. 사람의 메시지에 적힌 대본을 따르고 상태를
갖지 않아서, 두 프로세스와 run을 이어 받은 프로세스가 같은 요청에 같은 답을 한다.

```text
@ops
#script ops
call add_order_note {"order_id": "A-1001", "note": "x", "delay_secs": 20}
text Done.
```

대본의 줄: `call 이름 JSON`, `calls 이름 JSON && 이름 JSON`, `text 글`, `slowtext MS 글`(낱말 하나에 MS
밀리초), `say MS 글 || 이름 JSON`(글 뒤에 같은 응답에서 도구 호출), `fail 글`, `repeat N call 이름 JSON`.

그 밖의 설정은 환경 변수다: `DESKHAND_CONTEXT_WINDOW`(기본 131072), `DESKHAND_KEEP_RECENT`(20),
`DESKHAND_LEASE_SECS`(15), `DESKHAND_SHUTDOWN_SECS`(20), `DESKHAND_CHARS_PER_SEC`(0이면 받는 대로),
`DESKHAND_MAX_TOKENS`(600), `DESKHAND_MAX_ATTEMPTS`(5), `DESKHAND_CLIENT_TOOL_SECS`(120),
`DESKHAND_STORE_URL`(프레임워크의 저장소만 다른 주소로, S8의 프록시), `DESKHAND_OBSERVER_RETRY_SECS`(실패하는
observer를 다시 부르는 기간, 기본 24시간).

### 화면 대신 CLI

사람은 `X-User` 헤더로 정한다(데모라 인증이 없다). 이벤트는 `#순번 +ms 종류 내용`으로 한 줄씩 나온다.
따라잡기 이벤트는 순번이 없다(`#-`).

```sh
CLI=$CARGO_TARGET_DIR/debug/deskhand-cli
$CLI send t-1 alice "Where is my order A-1001?"            # POST /runs, 한가해질 때까지
$CLI --base http://127.0.0.1:18081,http://127.0.0.1:18082 watch t-1 bob --follow --reconnect 5
$CLI post t-1 alice "and A-1002?"                            # 도는 중에: POST /messages
$CLI resume t-1 alice <question> thread                      # 승인 카드: resume, "이 thread에서 계속"
$CLI answer t-1 sam <question> once                          # 피드의 답 엔드포인트
$CLI send t-1 alice --tools "@support is my address right?"  # 클라이언트 도구를 내놓는다
$CLI result t-1 alice <tool_call_id> "confirmed"              # 화면이 실행한 결과
$CLI history t-1 alice; $CLI stop t-1 alice
```

`watch --follow`는 thread를 열어 둔 화면이다(`?follow=1`). 서버 예제(server.md)의 `/events`는 한가해지면
끝나서, 한가한 thread를 연 화면은 나중에 다른 사람이 시작한 run을 받지 못한다(보고서의 D2).

## 엔드포인트

| 엔드포인트 | 하는 일 |
| --- | --- |
| `POST /threads/{id}/runs?after=` | `receive`, 답할 agent의 run, SSE(한가해질 때까지) |
| `POST /threads/{id}/messages` | 도는 중에 온 메시지와 답. 202 |
| `GET /threads/{id}/events?after=&follow=1` | 구독. `Last-Event-ID`를 읽는다 |
| `GET /threads/{id}` | 대화 스냅숏 |
| `POST /threads/{id}/stop` | `cancel_thread` |
| `POST /threads/{id}/questions/{q}/answer` | `{"choice": "once"/"thread"/"always"/"reject", "reason"}` |
| `POST /threads/{id}/archive`, `DELETE /threads/{id}` | 보관, 삭제 |
| `GET /threads/{id}/stored` | 숨은 메시지까지 저장된 메시지 |
| `/admin/...` | 시나리오용: 스위치, 도구가 남긴 일, 피드, run 목록 |

누가 답하는가: `@support`, `@ops`로 부른 agent가 부른 차례로 답하고(둘째는 `starts_after`), 아무도 부르지
않으면 support가 답한다. support의 답이 `@ops`를 부르면 `handoff` observer가 ops의 run을 시작한다.

## 테스트

```sh
cargo nextest run          # 또는 cargo test
```

`tests/desk.rs`는 testing.md의 방식이다: `ScriptedProvider`, `MemoryStore`, 서버와 같은
`deskhand::desk_builder`. `tests/findings.rs`의 실패하는 테스트는 프레임워크의 열린 문제다.
`tests/round3.rs`는 승인을 이어 가는 길을 두 `Runtime`(한 `MemoryStore`)으로 두드린다: 만료, 답과 호출 사이의
`kill`, 호출 도중의 `kill`과 `retry` 질문(승인, 거절), 답과 겹친 중지(20번), 한 단계의 승인 둘, 늦은 클라이언트 도구 결과.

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
| S7 `s07-sigterm-handover` | 한 run 안에서 SIGTERM 세 번. 넘겨주기, 실패로 세는지, `shutdown_timeout`보다 긴 단계 |
| S8 `s08-slow-db` | 프록시로 DB를 5초, 30초 멈춘다 |
| S9 `s09-mcp-kill-account` | MCP 호출 도중 `kill -9`, 그 사이에 toolset의 계정을 바꾼다 |
| S10 `s10-stop-slow-tool` | 느린 도구 도중 중지, 그다음 새 메시지 |
| S11 `s11-long-run-compaction` | 작은 context window에서 도구 30단계(압축), 그리고 `max_steps` |
| S12 `s12-large-result` | 1 MiB가 넘는 도구 결과가 모델, 저장소, 화면에 어떻게 가는가 |
| S13 `s13-sse` | `Last-Event-ID`로 답 도중에 다시 붙기, 열린 승인이 있을 때 붙기, 두 번째 화면 |
| S14 `s14-archive-delete` | run이 도는 thread를 보관하고 지운다 |
| S15 `s15-failures` | 늘 실패하는 observer, panic하는 도구, 돌아오지 않는 gate와 중지 |
| S16 `s16-own` | SIGTERM 여섯 번과 `max_attempts`, 모델 실패, 답과 새 메시지를 한 요청에, 일하는 중의 합치기, thread를 건너는 run 요약(실제 모델) |
| S17 `s17-approval-carriers-fail` | (2차) 승인한 호출을 이어 갈 run이 모두 시작 전에 실패한다. 호출은 `failed`, 모델과 화면이 까닭을 받는다 |
| S18 `s18-handover-young-old` | (2차) SIGTERM으로 넘긴 run을 막 뜬 프로세스와 오래 뜬 프로세스가 각각 얼마 만에 가져가는가 |
| S19 `s19-observer-gives-up` | (2차) 늘 실패하는 observer를 `observer_retry_for`(20초) 뒤에 그만두고 ERROR 한 줄을 남긴다 |
| S20 `s20-sigterm-many` | (3차) 한 run 안에서 SIGTERM으로 열 번 넘기고, 넘길 때마다 다른 프로세스가 가져가는 시간을 잰다 |
| S21 `s21-long-thread` | (3차) 끝난 run이 100개인 긴 thread: 메시지 목록 전체를 실은 요청, 그 thread의 중지, thread 30개를 한꺼번에. 시간을 잰다(`perf_long_thread.py`). `PERF_BIN`, `PERF_DB`로 다른 빌드를 다른 데이터베이스에서 돌려 견준다 |
| S22 `s22-answer-then-die` | (3차) 답을 받은 프로세스를 답한 직후에 `kill -9`해도 다른 프로세스가 호출을 한 번 실행한다. 답 도중에 끊긴 화면이 다른 프로세스에 `Last-Event-ID`로 다시 붙는다 |

`var/`에 서버의 로그, 모델 요청의 기록(`model-requests-<worker>.jsonl`), MCP 서버의 기록, 시나리오의 출력이
남는다.

## 프레임워크를 우회한 곳

코드에 `WORKAROUND(D<n>)`으로 적었다.

- D1: `RecentRuns::in_threads(vec![])`가 모든 thread의 run 요약을 주던 문제. 2026-11-16 09:18에 고쳐져서
  우회를 뺐다(`tests/findings.rs`의 `d1_`가 통과한다).
- D2(`src/server.rs`): `/events`에 `?follow=1`(열어 둔 구독). 2차에서 server.md의 `/events`가 열어 두는 쪽으로
  바뀌었다. 이 앱은 시나리오가 "지금까지의 것"을 읽고 끝나도록 `follow` 없이는 한가해질 때 끝낸다.
- D3(`src/bin/deskhand-cli.rs`): run 도중에 깨끗하게 끝난 스트림(내려가는 pod)을 끊긴 것으로 보고 다시 붙는다.
- D26(`src/main.rs`): `ContextPolicy`에 필드가 늘어서(`tool_result_limit`) 운영 페이지처럼 두 필드만 적은
  literal은 컴파일되지 않는다. `..ContextPolicy::default()`를 붙였다.

1차의 열린 문제(D6, D7, D10, D28)는 2차(`bbe0c67`)에서 모두 고쳐져서 `tests/findings.rs`의 테스트가 모두
통과하고 시나리오 S4, S6, S9도 통과한다. `d6b_`, `d7_`, `d10_`는 고친 동작에 맞춰 고쳐 썼다.

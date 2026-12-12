# StoneTread 작업 안내

[전체 구조](docs/design/overview.md)에서 요청 흐름을 확인하고, 변경할 동작의 진입점과 테스트부터 읽는다.
아래 경로는 `crates/stonetread-<이름>/src/` 기준이다. Rust SDK는 `crates/stonetread/src/`에 있다.

## 수정 위치

| 변경할 동작 | 먼저 볼 코드 | 확인할 규칙 |
| --- | --- | --- |
| SDK 요청과 응답 | Rust SDK의 `runtime.rs`, `builder.rs`, `output.rs` | [접수와 예약](docs/design/runtime.md) |
| 대기·취소·인계 | engine의 `queue.rs`, `lease.rs`, `takeover.rs`, `writer.rs` | [실행 순서](docs/design/scheduling.md) |
| 모델 호출 | engine의 `run_loop.rs` → `run_loop/step.rs`, `run_loop/stream.rs` | [문맥과 압축](docs/components/context.mdx) |
| 도구 호출·승인 | engine의 `tools.rs`, `tools/authorization.rs`, `tools/execution.rs`, `recheck.rs`, `carrying.rs` | [권한과 재실행](docs/design/permissions.md) |
| 입력 검증과 도구 선언 | core의 `tool.rs`, macros의 `expand.rs`, `crates/stonetread-py/python/stonetread/_tool.py` | [도구 입력](docs/components/tools.mdx) |
| 저장·재전송 | core의 `store.rs`, store의 `checks.rs`, `receipt.rs`, `dispatch.rs`, `memory/`, `mysql/` | [트랜잭션과 스키마](docs/design/storage.md) |
| 구독과 재접속 | agui의 `request.rs`, `subscribe.rs`, `tail.rs`, `projection.rs` | [이벤트 재생](docs/design/output.md) |
| 모델·MCP 연동 | model-provider의 `openai.rs`, mcp의 `toolset.rs` | [모델](docs/components/model-provider.mdx) · [MCP](docs/components/mcp.mdx) |
| Python SDK | py의 `runtime.rs`, `bridge.rs`, `crates/stonetread-py/python/stonetread/` | [Python 바인딩](docs/design/python-bindings.md) |

## 변경할 때 지킬 동작

- 실행 중 쓰기는 `RunPort`를 거친다. 같은 시도에서 쓰기 순번을 재사용할 때는 같은 내용을 보낸다.
- Step은 모델 요청을 보내기 전에 예약된다. 취소·실패 시 미발송 호출도 정산한다. 담당권을 잃으면 다음 워커가 복구한다.
- 승인 후 실행과 재시도에서는 현재 도구·대상·정책을 다시 확인한다. Rust와 Python에 공통 승인 조건을 적용하고 Python 도구의 검증된 인자도 대조한다.
- 두 저장소의 판단은 공통 코드에 두고, 잠금·조회·저장은 각 구현에서 처리한다. 입력·예약·이벤트가 함께 커밋되거나 함께 롤백되는지 확인한다.
- `event_page`는 바이트 제한 때문에 요청 건수보다 적게 반환할 수 있다. 커서는 실제로 읽은 순번을 기준으로 이동한다.

## 검증

저장소 루트에서 변경한 경로의 테스트를 먼저 실행한다. 기존 시나리오와 `tests/support/`의 준비 코드를 재사용한다.

```sh
cargo test --locked -p stonetread-engine --test loop_compaction --test loop_recheck --test loop_review
cargo test --locked -p stonetread-store --test contract_memory
cargo test --locked -p stonetread-agui --test start
cargo fmt --all --check
cargo lint
```

- 저장·승인·복구 변경은 [전용 MySQL 설정](README.md#변경-범위에-맞춰-테스트하기) 후 해당 테스트와 `cargo test --locked -p stonetread-store --test contract_mysql --test contract_mysql_app_pool`을 실행한다. 테스트가 DB를 만들고 삭제한다.
- Python 변경은 [CI](.github/workflows/ci.yml)의 Python 작업처럼 현재 소스로 wheel을 빌드·설치한 환경에서 `python -m pytest`와 `python -m mypy tests`를 실행한다. 실행 위치는 `crates/stonetread-py/`다.
- 스트리밍 변경은 [JS 클라이언트 검증](crates/stonetread-agui/tests/js/README.md)도 확인한다.

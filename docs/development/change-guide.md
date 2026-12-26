# 기능별 구현과 테스트

저장소 루트에서 시작한다. 각 행의 테스트 이름은 Cargo 통합 테스트 대상이다.
예를 들어 승인 재시도는 `cargo test --locked -p stonetread-engine --test loop_unknown`으로 재현할 수 있다.

| 변경 영역 | 구현 진입점 | 먼저 확인할 테스트 |
|---|---|---|
| 요청 접수와 중복 제거 | [SDK](../../crates/stonetread/src/runtime.rs) → [AG-UI 입력](../../crates/stonetread-agui/src/request.rs) → [접수 기록](../../crates/stonetread-store/src/receipt.rs) | SDK의 `sdk_response`, `external_intake` |
| 예약, 인계, 모델, 도구 | [엔진 작업 안내](../../crates/stonetread-engine/AGENTS.md) | 엔진의 `queueing`, `loop_takeovers`, `loop_gates` |
| 승인 재검사 | [재검사](../../crates/stonetread-engine/src/recheck.rs) → [저장소 승인 조회](../../crates/stonetread-core/src/store.rs) | 엔진의 `loop_unknown`, 저장소 공통 테스트의 `standalone::`, `grants::` |
| 위임 승인 | [질문과 답변](../../crates/stonetread-engine/src/questions.rs) → [Task 재개](../../crates/stonetread-engine/src/team/scheduler.rs) → [하위 Agent 결과](../../crates/stonetread-engine/src/subagents.rs) | SDK의 `delegated_approvals`, `teams`, `respond_subagents` |
| 백그라운드 Job | [워커](../../crates/stonetread/src/jobs/worker.rs) → [핸들러와 후속 작업](../../crates/stonetread/src/jobs/attempt.rs) → [실행권과 저장](../../crates/stonetread-store/src/jobs.rs) | SDK와 저장소의 `jobs` |
| Task·Run 대기, 대화 삭제와 정리 재개 | [공통 대기](../../crates/stonetread-engine/src/wait.rs) · [조회 범위](../../crates/stonetread-engine/src/visibility.rs) · [대화 종료](../../crates/stonetread-engine/src/engine/threads.rs) | 엔진의 `task_run_lifecycle`, `queueing`, `shutdown`과 SDK의 `task_watch` |
| 작업 구독 | [Rust TaskWatch](../../crates/stonetread/src/task_watch.rs) → [Python 스트림](../../crates/stonetread-py/src/stream.rs) | SDK의 `task_watch`, Python의 `test_subagents.py` |
| 후속 실행과 위임 | [RunHandle](../../crates/stonetread-engine/src/handle.rs), [결과 인계](../../crates/stonetread-engine/src/subagents.rs), [응답](../../crates/stonetread-agui/src/response.rs) | `subagents`, `respond_subagents`, 저장소의 `reads::` |
| 삭제 표시·이력 정리·시각 경계 | [공통 규칙](../../crates/stonetread-store/src/rules.rs) · [메모리](../../crates/stonetread-store/src/memory/retention.rs) · [MySQL](../../crates/stonetread-store/src/mysql/retention.rs) | 저장소 공통 테스트 `parity_`, `mysql_concurrency`의 `sorted_run_filters` |
| 저장 규칙, 스키마 | [저장소 작업 안내](../../crates/stonetread-store/AGENTS.md) | `contract_memory`, `contract_mysql`, `contract_mysql_app_pool`, `mysql_upgrade` |
| 구독과 재접속 | [AG-UI 작업 안내](../../crates/stonetread-agui/AGENTS.md) | `start`, `tail`, JS 재생 |
| 모델 통신 | [OpenAI 호환 제공자](../../crates/stonetread-model-provider/src/openai.rs) | 제공자의 `protocols`, SDK의 `model_tool_roundtrip` |
| MCP 연결과 호출 | [도구 목록과 호출](../../crates/stonetread-mcp/src/toolset.rs) | MCP의 `failures`, `engine_failures`, `listing` |
| 도구 선언·인자 | [매크로](../../crates/stonetread-macros/src/expand.rs) → [도구 타입](../../crates/stonetread-core/src/tool.rs) | SDK의 `tool_macro`, `toolset_macro`, `tool_arguments` |
| Python 공개 API | [Python 작업 안내](../../crates/stonetread-py/AGENTS.md) | `test_parity.py`, `test_stubs.py`, `test_runtime.py` |

[보존할 동작](invariants.md) · [장애 재현](debugging.md) · [검증 명령](testing.md)

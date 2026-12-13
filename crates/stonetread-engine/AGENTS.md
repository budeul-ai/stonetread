# 실행과 복구

[실행 설계](../../docs/design/runtime.md) · [승인](../../docs/design/permissions.md) · [장애 재현](../../docs/development/debugging.md)

| 변경 | 먼저 읽을 코드 | `tests/`의 통합 테스트 |
|---|---|---|
| 접수·병합·예약 | `input.rs`, `merge.rs`, `queue.rs` | `queueing`, `starts_after` |
| 소유권·만료·종료 | `lease.rs`, `queue.rs`, `takeover.rs` | `sweep`, `takeover`, `shutdown` |
| 에이전트 준비·복원 | `assemble/prepare.rs`, `assemble.rs` | `loop_takeovers`, `loop_skills` |
| 모델 호출·사용량 | `run_loop/step.rs`, `run_loop/progress.rs`, `budget.rs` | `loop_limits`, `loop_compaction` |
| 도구 호출·승인 | `tools/step.rs`, `gates.rs`, `tools/execution.rs` | `loop_gates`, `loop_grants` |
| 재시도·인계 시 재검사 | `carrying.rs`, `recheck.rs`, `tools.rs` | `loop_unknown`, `loop_recheck` |
| 쓰기 순서와 응답 복구 | `writer.rs`, `writer/operation.rs` | `write_check`, `write_cycle` |
| 위임·독립 업무 | `subagents.rs`, `team/scheduler.rs` | `subagents`, `team_retry` |

실행 본문의 조회는 `StoreReads`, 쓰기는 `RunPort`를 통한다. 인계 시 이미 저장된 설정과 입력 경계를 사용한다.
단계 제한에는 부모에서 이어받은 단계를 포함하고 저장하는 합계에는 해당 run의 시도만 반영한다.
승인·인계 변경은 일반 대화와 독립 실행을 구분한다. 예를 들어 루트에서 `cargo test --locked -p stonetread-engine --test loop_unknown`을 실행한다.

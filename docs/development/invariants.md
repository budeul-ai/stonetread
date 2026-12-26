# 변경할 때 보존할 동작

| 동작 | 구현과 회귀 테스트 |
|---|---|
| 같은 대화에서 한 번에 하나의 run만 시작한다. 독립 실행의 기록은 같은 이름의 대화에서 보이지 않는다. | [예약과 병합](../design/scheduling.md) · [동시 실행](../../crates/stonetread-store/tests/contract/concurrent.rs) · [독립 실행](../../crates/stonetread-store/tests/contract/standalone.rs) |
| 같은 대화에서 독립 Task는 병행할 수 있다. 질문과 예약, 최종 답의 공개와 완료는 각각 함께 커밋한다. 공개하지 않은 작업 기록과 다른 요청의 스트림을 분리한다. | [작업 단위](../design/task-and-run.md) · [두 저장소에서 동시 요청](../../crates/stonetread/tests/teams/conversation.rs) · [저장 경합](../../crates/stonetread-store/tests/contract/teams.rs) |
| 실행 본문은 쓰기를 RunPort에 맡긴다. 커밋 후 응답이 유실되면 저장된 결과를 복구한다. 인계 전 워커의 쓰기는 거부한다. | [쓰기 순서](../../crates/stonetread-engine/src/writer.rs) · [응답 유실 테스트](../../crates/stonetread-engine/tests/write_check.rs) |
| 저장된 스냅샷이 있으면 인계 시 모델과 도구 설정을 복원한다. 과거 시도의 사용량도 합산한다. | [실행 준비](../../crates/stonetread-engine/src/assemble/prepare.rs) · [인계 테스트](../../crates/stonetread-engine/tests/loop_takeovers.rs) |
| 같은 Task의 여러 Run은 실행 한도를 공유한다. 같은 인스턴스에 새 Task를 맡기면 이전 Task의 개별 한도는 이어지지 않는다. 활성 팀의 모델 호출 기록은 정리하지 않는다. | [실행 이력 선택](../../crates/stonetread-engine/src/budget/history.rs) · [한도 테스트](../../crates/stonetread-engine/tests/loop_limits/tasks.rs) · [이력 보존](../../crates/stonetread/tests/teams/retention.rs) |
| 도구 재시도 전에 원래 승인자를 복구하고 현재 정책과 유효한 승인을 대조한다. 독립 Task의 일반 대화 승인은 `reuse_thread_grants`, 루트 Task의 자원 승인은 `reuse_resource_grants`와 gate의 자원 제안을 각각 확인한다. | [승인 규칙](../design/permissions.md) · [재시도 테스트](../../crates/stonetread-engine/tests/loop_unknown.rs) |
| 위임 승인은 기본으로 꺼져 있다. 켜면 열람과 답변을 각각 검사하고 같은 질문에 답해도 후속 Run과 사용량을 중복 생성하지 않는다. 대화 구독에서 위임 질문의 인자를 공개하지 않는다. | [위임 승인](../design/delegated-approvals.md) · [위임 승인 테스트](../../crates/stonetread/tests/delegated_approvals.rs) |
| 오래된 실행의 팀 변경을 거부한다. 정상 실행의 버전 충돌은 현재 상태를 다시 읽어 처리한다. 두 저장소의 결과가 같아야 한다. | [팀 저장 테스트](../../crates/stonetread-store/tests/contract/teams.rs) · [워커 재시도](../../crates/stonetread-engine/tests/team_retry.rs) |
| 첫 후속 실행만 자식의 결과를 전달한다. 대화 구독은 실행 기록을 따르고 요청별 응답은 그 요청에 속한 실행만 따라간다. | [출력 설계](../design/output.md) · [응답 테스트](../../crates/stonetread/tests/respond_subagents.rs) |
| Job의 성공과 후속 작업은 유효한 실행권으로 함께 커밋한다. 같은 키를 정리 후 재사용해도 이전 실행권은 무효다. 마지막 시도 만료를 처리한 워커는 즉시 다음 작업을 찾는다. | [Job 설계](../design/jobs.md) · [워커 테스트](../../crates/stonetread/tests/jobs.rs) · [저장소 테스트](../../crates/stonetread-store/tests/jobs.rs) |
| 같은 Job 키의 본문과 지연 시간은 최초 제출로 고정한다. 중복 제출이나 인계로 최초 예약을 미루지 않는다. 지연을 지원하지 않는 저장소는 양수 지연을 거절한다. | [예약과 재시작](../../crates/stonetread/tests/jobs/delayed.rs) · [예약 경합](../../crates/stonetread-store/tests/jobs/delayed.rs) · [외부 구현](../../examples/handbook/src/bin/app-index-jobs.rs) |
| 구독을 닫아도 실행은 계속된다. 요청자의 작업만 노출하며 삭제된 대화의 작업은 다시 표시하지 않는다. | [Rust 구독](../../crates/stonetread/tests/task_watch.rs) · [Python 구독](../../crates/stonetread-py/tests/test_subagents.py) |

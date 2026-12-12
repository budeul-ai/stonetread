# 장애 재현

## 모델 호출과 워커 인계

[엔진 테스트 도우미](../../crates/stonetread-engine/tests/support/mod.rs)와 가까운 시나리오에서 시작한다.
[도구 재시도](../../crates/stonetread-engine/tests/loop_unknown.rs)와 [실행 준비](../../crates/stonetread-engine/tests/loop_takeovers.rs)가 예시다.

1. `ScriptedProvider`에 모델 응답을 순서대로 넣고 `Harness::agents_on(backend, 2, parts)`로 같은 저장소를 공유하는 워커를 만든다. `both!`는 같은 시나리오를 Memory와 MySQL에서 실행한다.
2. [TestStore](../../crates/stonetread-engine/tests/support/store.rs)의 `hold_next`로 저장 호출 전에 멈춘다. 커밋 후 응답을 잃는 경우는 `fault_next`와 `Fault::HoldReply`를 쓴다. `entered().await`로 실제 중단 지점에 도달했는지 확인한다.
3. 워커가 죽는 시나리오는 `h.a().kill()`, 정상 종료는 `shutdown()`으로 구분한다. 보류를 해제하고 `h.advance(...)`로 담당 기한과 유예 기간을 넘긴 뒤 `h.b().tick_sweep().await`로 인계를 시도한다.
4. 최종 응답 외에 `attempt`, `write_seq`, 도구 호출 횟수, 승인자, 저장된 결과와 이벤트 순서를 확인한다. 실행권 갱신은 `tick_lease()`로 진행한다. 가상 시계와 Tokio의 실제 시간 제한은 별개다.

## 구독과 재접속

중단 직전 사용한 커서, 저장된 이벤트 순번, 실제로 열린 메시지·도구 호출을 비교한다.
[JS 테스트 안내](../../crates/stonetread-agui/tests/js/README.md)에 HTTP 시나리오별 결과와 단일 시나리오 실행법이 있다.
[검증 명령](testing.md)의 MySQL 설정이 없으면 DB 테스트가 생략될 수 있다.

# 저장소

[저장 규칙](../stonetread-core/src/store.rs) · [스키마와 트랜잭션](../../docs/design/storage.md)

- 값만으로 결정할 수 있는 규칙은 `src/rules.rs`와 `src/checks.rs`에서 공유한다. Memory의 상태 접근과 MySQL의 잠금·쿼리는 각 구현에 둔다.
- Store 메서드를 추가하면 기존 커스텀 구현의 기본 동작, [위임 매크로](../stonetread-core/src/store_forward.rs), 해당 조회를 쓰는 래퍼를 확인한다. 선택 기능 `team_store()`는 명시적으로 위임한다.
- 공통 시나리오는 `tests/contract/<영역>.rs`에 작성하고 `tests/contract/mod.rs`에 등록한다. 상태 변경 여부와 반환값을 함께 비교한다. 경합은 두 조건이 겹칠 때의 검사 순서까지 확인한다.
- 루트에서 `cargo test --locked -p stonetread-store --test contract_memory teams::`로 한 영역을 확인한다. [전용 MySQL](../../docs/development/testing.md)을 지정한 `./scripts/check store`는 일반 풀과 앱 풀, 동시성 및 업그레이드도 검증한다. 스키마 SQL 검사는 `MYSQL` 설정도 필요하다.

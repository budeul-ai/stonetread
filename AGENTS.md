# StoneTread 작업 안내

요청과 가까운 [기능별 구현·테스트](docs/development/change-guide.md) 한 행에서 시작한다.
실행 순서가 바뀌면 [보존할 동작](docs/development/invariants.md)을 확인한다.
[구조 개요](docs/design/overview.md)는 하나의 요청이 계층을 지나는 순서를 보여 준다.

| 변경 영역 | 진입점 |
|---|---|
| Rust SDK와 Runtime 조립 | [stonetread](crates/stonetread/src/lib.rs) |
| Python SDK와 asyncio | [Python 작업 안내](crates/stonetread-py/AGENTS.md) |
| 공통 타입과 Store·ModelProvider·Tool | [core](crates/stonetread-core/src/lib.rs) |
| 실행 예약, 인계, 모델·도구, 쓰기 순서 | [엔진 작업 안내](crates/stonetread-engine/AGENTS.md) |
| Memory·MySQL과 공통 저장 규칙 | [저장소 작업 안내](crates/stonetread-store/AGENTS.md) |
| AG-UI 요청, 구독, 재접속 | [AG-UI 작업 안내](crates/stonetread-agui/AGENTS.md) |
| 모델 요청과 응답 스트림 | [model-provider](crates/stonetread-model-provider/src/lib.rs) |
| MCP 연결, 검색, 호출 | [mcp](crates/stonetread-mcp/src/lib.rs) |
| Rust 도구 매크로 | [macros](crates/stonetread-macros/src/lib.rs) |

## 프레임워크 설계 원칙

- StoneTread는 다양한 에이전트 앱과 플랫폼을 위한 범용 오픈소스 프레임워크다. 특정 제품의 역할·업무 절차·운영 환경을 몰라도 사용할 수 있게 설계한다.
- 실행과 복구는 프레임워크가 맡고, 업무 정책과 접근 범위는 앱이 정한다. 외부 서비스별 구현은 교체 가능한 어댑터로 분리한다.
- 새 추상화를 추가하기 전에 기존 공개 API로 해결할 수 있는지 확인한다. 기본 사용법은 간단하게 유지하고 고급 동작은 선택할 수 있게 한다.
- 새 범용 기능이나 공개 API는 다른 도메인의 독립 앱 예제 한 개 이상으로 검증한다. `examples/`의 예제를 추가하거나 확장해 사내망이나 실계정 없이 공개 API만으로 실행하고, PR에 예제 경로와 실행 명령·결과를 남긴다.

## 수정과 검증

- 일반 의존성은 Python → Rust SDK → 엔진·저장소·어댑터 → core 방향이다. SDK에서 이미 구현한 판단은 바인딩에서도 재사용한다.
- 결함은 가까운 테스트에 재현 조건을 추가한다. [장애 재현](docs/development/debugging.md)에 워커 중단·저장 지연·가상 시간 예시가 있다.
- 빠른 확인은 `./scripts/check fast`, 기능 검증은 [범위별 명령](docs/development/testing.md)을 쓴다. 저장·인계 변경은 전용 MySQL로도 실행한다.
- `cargo lint`와 `cargo t`는 Python을 제외한다. 실행 결과에서 `ignored`와 `SKIPPED`를 확인하고 검증하지 못한 범위를 밝힌다.
- 병렬 작업 시 같은 실행 경로에서 바꾸는 파일과 테스트를 먼저 구분한다. 전용 DB를 따로 띄우면 worktree별 Compose 이름과 포트를 다르게 설정한다.

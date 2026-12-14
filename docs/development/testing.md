# 변경 범위별 로컬 검증

저장소 루트에서 `./scripts/check <범위>`를 실행한다. 처음 실패한 단계에서 멈춘다.
`PASS`는 해당 단계의 성공이며 `SKIPPED`와 테스트 러너의 `ignored`도 함께 확인한다.

| 범위 | 실행 내용 | MySQL |
|---|---|---|
| `fast` | Rust 포맷과 기본 크레이트의 라이브러리 테스트 | 사용하지 않음 |
| `engine` | 엔진의 전체 기능과 통합 테스트 | 선택 |
| `store` | 저장소의 Memory·MySQL 공통 테스트, 동시성, 마이그레이션 | 필수 |
| `python` | 바인딩 Clippy, 새 wheel 설치, pytest, mypy | 선택 |
| `agui` | AG-UI Rust 테스트, 실제 HTTP/SSE 클라이언트, 방금 생성한 이벤트 재생 | 선택 |
| `full` | Rust 포맷·Clippy·전체 기능·문서 테스트, AG-UI 클라이언트와 Python 검증 | 필수 |

`full`은 로컬 검증용이다. [CI](../../.github/workflows/ci.yml)는 Python 여러 버전, 독립 예제와 의존성 등도 검사한다.
단일 시나리오를 재현할 때는 `cargo test --locked -p stonetread-engine --test loop_unknown`처럼 직접 실행할 수 있다.

## 코딩 에이전트용 스킬

[배포용 스킬](../../skills/stonetread/SKILL.md)이나 도구 승인 예제를 수정했을 때는 Node.js 22.20 이상, Rust 1.100 이상과 CPython 3.14 이상을 준비한다. 저장소 루트에서 실행한다.

```sh
uv run --locked --project crates/stonetread-py python -I scripts/check-skill.py
```

[검사 스크립트](../../scripts/check-skill.py)는 임시 프로젝트에서 고정 버전의 `npx skills`로 저장소를 설치한다. 기본 탐색 결과가 `stonetread` 하나인지, Codex·Cursor와 Claude Code용 사본이 원본과 같은지 검사한 뒤 Rust·Python 승인 예제에서 도구 실행과 동의 저장 횟수를 확인한다. 실제 모델이나 DB는 사용하지 않는다. CI에서는 CPython 3.14에 설치한 wheel로 같은 검사를 실행한다.

저장소에서 사용하는 `qwencloud-api`는 `metadata.internal`로 기본 목록에서 제외한다.
이 스킬까지 점검하려면 `INSTALL_INTERNAL_SKILLS=1 npx skills add . --list`를 사용한다.

## 전용 MySQL

테스트가 데이터베이스를 만들고 삭제한다. **테스트 전용 서버**의 URL을 데이터베이스 이름 없이 지정한다.
변경 내용이 저장 순서, 승인, 취소, 인계에 영향을 주면 엔진 테스트도 MySQL과 함께 실행한다.

```sh
# 동시에 실행하는 worktree마다 프로젝트 이름과 비어 있는 포트를 다르게 지정한다.
export COMPOSE_PROJECT_NAME=stonetread-review
export STONETREAD_MYSQL_PORT=3317
podman compose up -d --wait mysql
export STONETREAD_TEST_MYSQL_URL="mysql://root:stonetread-root@127.0.0.1:${STONETREAD_MYSQL_PORT}"
export STONETREAD_REQUIRE_MYSQL=1
export MYSQL="podman exec -i ${COMPOSE_PROJECT_NAME}-mysql mysql -uroot -pstonetread-root"
./scripts/check store
./scripts/check engine
podman compose down
```

기본 프로젝트는 `stonetread`, 포트는 `3316`이다. 선택 범위에서 URL을 생략하면 MySQL 검증이 건너뛰어진다.
`STONETREAD_REQUIRE_MYSQL=1`을 지정하면 URL 누락 시 실패한다. `fast`는 항상 DB 없이 실행한다.
`store`와 `full`은 같은 서버의 클라이언트 명령 `MYSQL`을 지정할 때 [스키마 SQL 검사](../../scripts/schema-checks.sh)도 실행한다.

## Python과 AG-UI

- `python`과 `full`은 uv와 설치된 CPython 3.14를 사용한다. 다른 인터프리터는 `PYTHON_REQUEST=3.14t ./scripts/check python`처럼 선택한다. 임시 가상 환경을 만들어 기존 `.venv`와 분리한다.
- `agui`와 `full`은 Node.js 22와 [테스트 클라이언트](../../crates/stonetread-agui/tests/js/README.md)가 필요하다. 처음 한 번 `npm ci --ignore-scripts --prefix crates/stonetread-agui/tests/js`로 준비한다.

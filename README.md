# StoneTread

[공식 문서](https://budeul-ai.github.io/stonetread/) · [빠른 시작](https://budeul-ai.github.io/stonetread/examples/quickstart/)

StoneTread는 Rust와 Python에서 대화형 agent와 독립 작업을 실행하는 프레임워크다.
한 사용자가 도구 실행을 승인하면 같은 대화를 구독한 화면에 결과가 전달된다. MySQL을
공유하는 서버는 실행 기록을 읽어 다른 서버에서 중단된 run을 이어갈 수 있다.
앱은 사용자 인증, 대화 접근 권한, 어떤 agent가 답할지를 정한다.

## 설치와 첫 실행

v0.1.0을 게시한 뒤 새 프로젝트에 다음 명령으로 설치할 수 있다.

| SDK | 설치 | 지원 환경 |
| --- | --- | --- |
| Rust | `cargo add stonetread@0.1` | Rust 1.100 이상. 기본 기능에 MySQL 포함 |
| Python | `uv add "stonetread==0.1.0"` | CPython 3.14 이상, free-threaded 포함. Linux x86_64와 macOS arm64용 wheel |

이 브랜치를 바로 실행하려면 저장소 루트에서 아래 두 명령 중 하나를 선택한다. API 키나
MySQL 없이 모델 대역이 `weather` 도구를 호출한 뒤 `서울은 맑고 12도입니다.`를 출력한다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin quickstart-weather
uv run --locked --project examples/handbook python examples/handbook/python/quickstart-weather.py
```

[첫 앱의 전체 코드](docs/examples/quickstart.md) · [Python 바인딩](docs/design/python-bindings.md) · [변경 기록](CHANGELOG.md) · [배포 절차](docs/development/release.md)

## 코딩 에이전트에서 사용하기

Codex, Claude Code, Cursor 등에서 StoneTread 앱을 개발할 때 프로젝트 루트에서
[코딩 스킬](skills/stonetread/SKILL.md)을 설치할 수 있다. SDK는 위의 언어별 명령으로 따로 추가한다.
저장소 기본 브랜치에 스킬이 포함된 뒤에는 다음 명령을 사용한다.

```sh
npx skills add budeul-ai/stonetread
```

`GH_HOST`가 GitHub Enterprise를 가리키면 `npx skills add https://github.com/budeul-ai/stonetread --skill stonetread`를 사용한다.
로컬 체크아웃을 사용할 때는 앱 프로젝트에서 `npx skills add ../stonetread/skills/stonetread`를 실행한다.
설치 후 Codex에서는 다음과 같이 요청할 수 있다.

> $stonetread Python으로 팀 노트를 저장하는 도구를 만들어 줘. 같은 대화에서만 동의를 기억하고, 승인과 거절을 API 키 없이 테스트해 줘.

앱이 실행 중에 읽는 `Skill`은 [Skill과 SkillToolset](docs/components/skills.mdx)에서 다룬다.

## 기능별 안내

| 만들려는 것 | 시작하는 곳 |
| --- | --- |
| API 키 없이 첫 agent와 도구를 실행하는 앱 | [빠른 시작](docs/examples/quickstart.md) |
| 함수에 도구 이름, 인자별 기본값과 필수 앱 데이터를 선언하는 방법 | [Tool & ToolContext](docs/components/tools.mdx) |
| Rust 서비스 메서드에 상태와 승인 대상을 공유하는 방법 | [로컬 도구 그룹](docs/components/tools.mdx#local-toolset) · [모델별 전송 설정](docs/components/model-provider.mdx#tool-groups) |
| 검색 성공 뒤 요약하고 재시작 후에도 결과를 찾는 앱 | [멀티 Agent 실행 계획](docs/design/multi-agent.md) |
| 모델 제공자, 토크나이저, 캐시와 OpenTelemetry 선택 | [오픈소스 적용 범위](docs/design/open-source.md) |
| 같은 작업을 Rust와 Python으로 구현하는 방법 | [Components](docs/components/index.mdx) |
| 대화 없이 원자료로 위키 초안을 작성하고 작업 ID로 재접속하는 앱 | [독립 실행 예제](docs/examples/memory.md#대화-없이-위키-초안-만들기) |
| 여러 화면이 같은 대화를 보고 재접속할 수 있는 HTTP 서버 | [AG-UI 서버 예제](docs/examples/server.md) |
| Python으로 신청과 담당자 승인, 도구 실행을 연결하는 앱 | [회의실 예약 예제](docs/demos/room-booking.md) |
| 승인, 클라이언트 도구, 여러 서버 사이의 실행 인계를 함께 쓰는 서비스 | [Deskhand 예제 앱](docs/demos/deskhand.md) |

## 문서 사이트

[Docs](.github/workflows/docs.yml)는 PR마다 문서를 빌드하고 링크와 앵커를 검사한다.
`main`에 푸시하면 GitHub Pages에 자동 배포한다. 수동 배포는 Actions에서 Docs의
**Run workflow**를 선택하고 `main`에서 실행한다.

Node.js 20.19 이상, pnpm, Python 3이 설치된 환경에서 저장소 루트의 다음 명령을 실행한다.

```sh
pnpm -C docs install --frozen-lockfile
pnpm -C docs start
```

브라우저에서 [127.0.0.1:3000](http://127.0.0.1:3000)을 연다. 정적 사이트를 빌드하려면
`pnpm -C docs build`를 실행한다. 배포 경로에서 페이지와 다운로드 링크를 검사하려면 다음 명령을 실행한다.

```sh
DOCS_URL=https://budeul-ai.github.io/stonetread/ pnpm -C docs build
DOCS_URL=https://budeul-ai.github.io/stonetread/ python3 docs/scripts/check-pages.py
```

## 변경 범위에 맞춰 테스트하기

[기능별 구현과 테스트](docs/development/change-guide.md) · [보존할 동작](docs/development/invariants.md) · [장애 재현](docs/development/debugging.md) · [로컬 검증 명령](docs/development/testing.md)

`./scripts/check fast`는 외부 서비스 없이 Rust 포맷과 라이브러리 테스트를 확인한다.
`engine`, `store`, `python`, `agui`, `full`은 각 범위의 통합 검증을 실행한다.

로컬에서는 수정한 크레이트와 동작을 먼저 확인한다. 예를 들어 실행 계획을 바꾸면
`cargo test --locked -p stonetread --test dispatch`로 메모리 경로를 검증할 수 있다.

저장 형식, 마이그레이션, 예약·취소·병합·인계를 변경했다면 [로컬 MySQL](compose.yaml)을
시작하고 준비된 뒤 관련 테스트를 실제 DB에서도 실행한다. 아래 명령은 기본 포트와
개발용 계정을 사용한다. 각 테스트가 데이터베이스를 만들고 삭제하므로 전용 서버를 사용한다.

```sh
podman compose up -d mysql
export STONETREAD_TEST_MYSQL_URL="mysql://root:stonetread-root@127.0.0.1:${STONETREAD_MYSQL_PORT:-3316}"
export STONETREAD_REQUIRE_MYSQL=1
cargo test --locked -p stonetread --test dispatch
cargo test --locked -p stonetread-store --test mysql_upgrade
```

PR에서는 [CI](.github/workflows/ci.yml)가 Store와 나머지 Rust 테스트를 병렬로 실행한다.
간헐적인 동시성 문제는 [Soak](.github/workflows/soak.yml)에서 수동으로 반복 검증할 수 있다.

## 라이선스

StoneTread의 Rust SDK와 Python 바인딩은 [Apache License 2.0](LICENSE)으로 배포한다.
외부 의존성에는 각 프로젝트의 라이선스가 적용된다.

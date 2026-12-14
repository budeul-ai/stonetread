# 변경 기록

## 0.1.0

Rust SDK와 Python 패키지를 함께 배포하는 첫 버전이다. 게시 여부는
[crates.io](https://crates.io/crates/stonetread)와 [PyPI](https://pypi.org/project/stonetread/)에서 확인한다.

### 실행과 권한

- Rust와 Python에서 같은 Runtime으로 대화, 독립 작업, 하위 agent, 도구 호출을 실행한다.
  Memory와 MySQL 저장소, 중단된 요청 재개, AG-UI 이벤트 구독과 재접속을 지원한다.
- `Approval`로 도구와 그룹의 승인 여부, 사용자 동의 키와 기간, `upto`를 선언한다.
  Tool `gate`에서 호출 인자를, Runtime `gate`에서 현재 사용자와 조직의 권한을 확인할 수 있다.
- MCP 연결과 도구별 정책을 데이터로 구성한다. 다른 계정과 연결 대상에 이전 동의를 적용하지 않는다.
- Agent의 권한 목록을 조회하고 엄격 모드에서 미선언 도구를 거부할 수 있다. Skill 읽기 승인도
  기존 질문·응답 경로를 사용한다. [선언형 권한 4단계](docs/design/declarative-permissions.md)
- Rust 앱이 `stonetread` 의존성 이름을 바꾸면 `#[tool]`과 `#[toolset]`도 해당 이름을 사용한다.

### 설치와 지원 범위

- Codex·Claude Code·Cursor에서 [StoneTread 코딩 스킬](skills/stonetread/SKILL.md)을 설치해
  Rust·Python 개발 지침과 API 키 없이 실행하는 승인·거절 예제를 함께 사용할 수 있다.
- [Rust](crates/README.md)는 1.100 이상을 사용한다. 애플리케이션의 진입점은 `stonetread`다.
  MySQL이 기본 기능이고 MCP와 OpenAI Responses는 선택 기능이다.
- [Python](crates/stonetread-py/README.md)은 CPython 3.14 이상을 사용한다.
  Linux x86_64(glibc 2.28 이상)와 macOS 11 이상 arm64에서 3.14, 3.14t, 3.15, 3.15t를 검증한다.
- 라이선스는 [Apache-2.0](LICENSE)이다. Python 배포물에는 네이티브 의존성 고지문을 함께 담는다.
- [빠른 시작](docs/examples/quickstart.md) · [0.1.x 변경 기준과 릴리스 절차](docs/development/release.md)

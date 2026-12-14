# Rust와 Python 릴리스

[Release](../../.github/workflows/release.yml)는 수동 실행만 지원한다. 기본 동작인 `verify`는
배포 파일을 만들고 검사한다. 브랜치나 태그를 푸시해도 패키지가 게시되지 않는다.
`publish`를 선택하면 같은 검사를 거친 뒤 두 레지스트리의 승인 절차를 순서대로 진행한다.

## 배포 단위

| 대상 | 내용 |
| --- | --- |
| crates.io | `stonetread`, `stonetread-core`, `stonetread-macros`, `stonetread-engine`, `stonetread-store`, `stonetread-agui`, `stonetread-model-provider`, `stonetread-mcp` |
| PyPI | `stonetread` 소스 배포본 1개와 wheel 6개. Rust 확장 `stonetread-py`는 `publish = false` |
| 플랫폼 | Linux x86_64(glibc 2.28 이상)와 macOS 11 이상 arm64 |
| Python | 플랫폼별 3.14 ABI3, 3.14t 전용, 3.15 ABI3·ABI3T 겸용. 마지막 파일을 3.15와 3.15t 양쪽에서 설치한다. |

`Cargo.toml`의 `workspace.package.version`이 두 SDK의 버전이다. Python은 Maturin이 버전을
읽는다. Cargo가 각 묶음에서 의존성 순서대로 게시한다. 정식 버전은 `X.Y.Z`, 태그는 `vX.Y.Z`를 쓴다.
[Cargo 워크스페이스 게시](https://doc.rust-lang.org/cargo/commands/cargo-publish.html) ·
[uv 빌드와 게시](https://docs.astral.sh/uv/guides/package/) ·
[Maturin](https://www.maturin.rs/bindings.html)

### 0.1.x 변경 기준

[API 검사](../../.github/workflows/compatibility.yml)는 PR과 main에서 `v0.1.0` 태그의 소스를 꺼내 Rust 공개 항목을 `cargo-semver-checks`로, Python 공개 모듈·재노출 이름·네이티브 스텁을 Griffe로 대조한다. 첫 태그 전에는 후보 자체로 두 도구의 실행만 검증한다. 동작과 기본값은 아래 테스트로 확인한다.

- 패치 릴리스에서는 공개 Rust API, Python import와 스텁, 기본 기능, 최소 도구 버전과 지원 플랫폼의 호환성을 확인한다.
  호환성을 깨는 변경은 영향과 전환 방법을 정리하고 0.2.0에서 검토한다.
- 질문 지문과 승인 키를 바꿀 때 기존 미결 질문의 재개, 동의 범위와 철회를 검사한다.
  `upto`는 새 답변으로 생성할 동의의 상한이다. 저장된 Grant의 매칭 규칙은 그대로 유지한다.
- 이미 배포한 MySQL 마이그레이션을 수정하지 않는다. 새 마이그레이션은 이전 상태에서 업그레이드하고
  저장된 AG-UI 이벤트를 재생한다. [보존할 동작](invariants.md) · [검증](testing.md)
- 앱의 사용자 인증과 대화 접근 권한은 앱이 검사한다. [권한과 인증의 경계](../design/declarative-permissions.md)

## 릴리스 후보 준비

1. 새 버전이 필요하면 워크스페이스 버전과 내부 의존성 8개의 `=X.Y.Z`를 함께 바꾸고
   `cargo update --workspace`를 실행한다. 별도 워크스페이스인 `examples/deskhand`, `examples/handbook`,
   `examples/team-interop`의 Cargo.lock도 갱신한다. Python 의존성이 바뀌면 바인딩과 예제의 `uv lock`을 실행한다.
2. [변경 기록](../../CHANGELOG.md)과 설치 예제를 검토한다. Rust 최소 버전은 1.100이고
   개발·릴리스 도구는 [rust-toolchain.toml](../../rust-toolchain.toml)에 고정한다.
   CI는 최소 버전과 고정 버전을 따로 검사한다. uv 버전을 바꿀 때는 CI·API compatibility·Release의 실행 파일 체크섬을 함께 갱신한다.
3. [전용 MySQL](testing.md)을 준비해 `./scripts/check full`을 실행한다. `cargo deny --locked check`,
   `RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --exclude stonetread-py --all-features --no-deps`,
   문서 빌드와 링크 검사까지 확인한다.
4. 커밋한 후보에서 아래 검사를 수행한다. GitHub에서 검사할 때는 Release의 `verify`를 선택한다.
   두 플랫폼의 wheel을 같은 소스 배포본에서 만든다. 공개 이름의 가용성, 상표·라이선스와
   계정 소유권은 게시 전에 별도로 확인한다.

### 로컬 검증

저장소 루트에서 실행한다. Python 3.12 이상, uv, rustup과 해당 플랫폼 빌드 도구가 필요하다.
기존 파일을 섞지 않도록 새 출력 디렉터리를 사용한다.

```sh
python3 scripts/release/verify.py manifest
python3 -m unittest discover -s scripts/release
cargo publish --locked --workspace --exclude stonetread-py --dry-run
cargo fetch --locked
python3 scripts/release/verify.py rust "${CARGO_TARGET_DIR:-target}/package/tmp-crate"
```

마지막 검사는 고정한 Cargo가 예행연습에 만든 `.crate` 8개를 새 앱에 연결한다.
기본 기능을 끈 경우, 기본 구성, MCP와 OpenAI Responses를 추가한 경우에 각각 도구 승인과 철회를 확인한다.
Cargo를 갱신할 때 패키지 출력 위치도 확인한다.

```sh
uv python install 3.14 3.14t 3.15 3.15t
out=$(mktemp -d)
scripts/release/python.sh sdist "$out"
```

macOS arm64에서는 아래 명령으로 계속한다. Linux x86_64에서는 [Release의 manylinux 단계](../../.github/workflows/release.yml)를
사용해 고정한 컨테이너에서 빌드하고 호스트에서 `--platform linux`로 검사한다.
CPython 3.14t와 일반 3.14를 모두 설치해야 한다.

```sh
scripts/release/python.sh wheels "$out"
scripts/release/python.sh test "$out"
python3 scripts/release/verify.py python "$out" --platform macos
uvx --from twine==7.0.0 twine check --strict "$out"/*
uv publish --dry-run --trusted-publishing never --no-attestations --publish-url http://127.0.0.1:9/ "$out"/*
```

[고지문 생성기](../../scripts/release/notices.py)는 두 플랫폼의 고정된 Cargo 의존성에서 라이선스와
고지문을 수집한다. `.crate`에 원문이 없으면 해당 소스 커밋의 원문을 검토하고
[보관한 사본](../../scripts/release/licenses)과 커밋 번호를 함께 수정한다. Rust 표준 라이브러리
고지문도 포함한다. 생성 결과는 `python/stonetread/_licenses/`에 있으며 Git에 추가하지 않는다.
`uv build`의 격리 환경에서 쓸 Maturin 버전은 `uv.lock`에서 읽는다. wheel에는
`.dist-info/licenses/LICENSE`, `stonetread/_licenses/`, 타입 파일과 CycloneDX SBOM이 있어야 한다.

## 게시 전 저장소 소유자가 설정할 사항

- `v*` 태그에 생성·수정·삭제를 제한하는 GitHub ruleset을 적용한다.
  `crates-io`와 `pypi` 환경에는 보호된 릴리스 태그만 허용하고 필수 검토자를 설정한다.
  환경이 자동 생성되도록 두면 검토가 생략될 수 있다. 저장소 설정을 사전에 확인한다.
- crates.io의 최초 게시는 패키지를 생성할 수 있는 단기 API 토큰이 필요하다.
  `crates-io` 환경에만 `CRATES_IO_BOOTSTRAP_TOKEN`을 등록한다. `v0.1.0` 게시 직후 토큰을
  폐기하고 환경에서 제거한다. 이후 각 크레이트에 `budeul-ai/stonetread`, `release.yml`,
  `crates-io` 환경을 [Trusted Publisher](https://crates.io/docs/trusted-publishing)로 연결한다.
- PyPI는 프로젝트 생성 전에 [pending publisher](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/)로
  프로젝트 `stonetread`, 소유자 `budeul-ai`, 저장소 `stonetread`, 워크플로 `release.yml`,
  환경 `pypi`를 연결한다. PyPI API 토큰은 사용하지 않는다.

## 공개를 승인한 경우

1. `main`에 포함된 후보 커밋의 CI·Docs·API compatibility가 성공했는지 확인한다. 해당 커밋의 보호된
   `vX.Y.Z` 태그를 검토한다. 워크플로가 태그나 GitHub Release를 생성하지 않는다.
2. 해당 태그에서 Release를 수동 실행하고 `operation=publish`, `confirm=vX.Y.Z`를 선택한다.
   [게시 조건 검사](../../scripts/release/authorize.sh)가 커밋과 세 검사 결과를 다시 확인한다.
3. `crates-io` 검토자는 소스와 여덟 파일의 체크섬을 확인한다. [게시 작업](../../scripts/release/publish_crates.py)은
   각 묶음을 다시 패키징해 검증본과 대조하고 `cargo publish --no-verify`에만 토큰을 전달한다.
   0.1.0은 [신규 패키지 제한](https://crates.io/docs/rate-limits)에 따라 다섯 개를 게시하고 610초마다 하나씩 더 올린다.
   중간에 실패하면 같은 실행에서 실패한 작업만 재시도한다. 이미 게시한 버전의 SHA-256이 다르거나 회수된 상태면 중단한다.
   Rust 성공 후 `pypi` 검토자는 일곱 파일과 체크섬을 확인한다. uv가 검증한 배포물을 그대로 올린다.
4. 게시된 버전을 각 레지스트리에서 새 환경에 설치해 [첫 실행](../examples/quickstart.md)을 확인하고
   공개 기록을 남긴다. 두 레지스트리의 업로드는 하나의 트랜잭션으로 처리되지 않는다.
   중간에 실패하면 공개된 버전과 체크섬부터 조사한다. PyPI만 실패했다면 같은 실행의 검증된
   산출물로 실패한 작업만 재시도한다. 이미 공개된 파일을 교체하거나 다른 커밋으로 태그를 옮기지 않는다.

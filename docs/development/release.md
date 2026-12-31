# Rust와 Python 릴리스

[Release](../../.github/workflows/release.yml)는 보호된 `vX.Y.Z` 태그를 푸시하면 두 SDK를 자동 게시한다.
**태그 생성이 게시 승인이다.** 브랜치 푸시와 PR은 게시하지 않는다. Actions에서 수동으로 실행하면 태그를 선택해도 배포 파일 검증까지만 진행한다.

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

### 버전별 호환성 검사

[API 검사](../../.github/workflows/compatibility.yml)는 현재 버전 계열의 첫 태그를 기준으로 Rust 공개 항목과 Python 공개 모듈·재노출 이름·네이티브 스텁을 대조한다. 새 계열의 첫 태그가 없을 때는 PR의 공통 조상 또는 직전 커밋을 사용한다. 0.2.x에서 0.3.0으로 전환할 때는 [위임 승인에 필요한 공개 타입 변경](../design/delegated-approvals.md#upgrade)이 있는 `stonetread-core`와 `stonetread-agui`에 실제 버전 차이를 적용한다. 다른 크레이트와 이후 0.3.x 변경은 패치 호환성을 검사한다.

0.4.5은 [전환 안내](upgrade-0.4.5.md)에 따라 마지막 0.4 계열 태그인 `v0.4.4`와 비교한다. Rust의 8개 crate 전체에 모든 기능을 켜고 패치 수준 검사를 실행한다. Python은 공개 모듈, export, 네이티브 스텁을 검사한다. 두 검사의 변경 목록을 `scripts/rust-0.4.5.txt`와 `scripts/python-0.4.5.txt`에 기록한다. 예상치 못한 항목이 추가되거나 사라지면 검사가 실패한다. 이후 0.4 계열 패치는 `v0.4.5`을 기준으로 예외 없이 비교한다.

- 패치 릴리스에서는 공개 Rust API, Python import와 스텁, 기본 기능, 최소 도구 버전과 지원 플랫폼의 호환성을 확인한다.
  호환성을 깨는 변경은 영향과 전환 방법을 정리하고 다음 마이너 버전에서 검토한다.
- 질문 지문과 승인 키를 바꿀 때 기존 미결 질문의 재개, 동의 범위와 철회를 검사한다.
  `upto`는 새 답변으로 생성할 동의의 상한이다. 저장된 Grant의 매칭 규칙은 그대로 유지한다.
- 이미 배포한 MySQL 마이그레이션을 수정하지 않는다. 새 마이그레이션은 이전 상태에서 업그레이드하고
  저장된 AG-UI 이벤트를 재생한다. [보존할 동작](invariants.md) · [검증](testing.md)
- 앱의 사용자 인증과 대화 접근 권한은 앱이 검사한다. [권한과 인증의 경계](../design/declarative-permissions.md)

## 릴리스 후보 준비

1. 새 버전이 필요하면 워크스페이스 버전과 내부 의존성 8개의 `=X.Y.Z`를 함께 바꾸고
   `cargo update --workspace`를 실행한다.
   별도 워크스페이스인 `examples/deskhand`, `examples/handbook`, `examples/museum`,
   `examples/team-interop`의 Cargo.lock도 갱신한다. Python 의존성이 바뀌면 바인딩과 예제의 `uv lock`을 실행한다.
2. [변경 기록](../../CHANGELOG.md)과 설치 예제를 검토한다. Rust 최소 버전은 1.100이고
   개발·릴리스 도구는 [rust-toolchain.toml](../../rust-toolchain.toml)에 고정한다.
   CI는 최소 버전과 고정 버전을 따로 검사한다. uv 버전을 바꿀 때는 CI·API compatibility·Release의 실행 파일 체크섬을 함께 갱신한다.
3. [전용 MySQL](testing.md)을 준비해 `./scripts/check full`을 실행한다. `cargo deny --locked check`,
   `RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --exclude stonetread-py --all-features --no-deps`,
   문서 빌드와 링크 검사까지 확인한다.
4. 커밋한 후보에서 아래 검사를 수행한다. GitHub에서는 Release를 수동 실행한다.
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
  생성은 관리자에게만 허용하고 수정과 삭제는 차단한다. `crates-io`와 `pypi` 환경의 배포 대상은 `v*` 태그로 한정한다.
  보호 태그에서 자동 진행하도록 두 환경에 별도 승인 대기 단계를 두지 않는다.
- crates.io의 최초 게시는 패키지를 생성할 수 있는 단기 API 토큰이 필요하다.
  `crates-io` 환경에만 `CRATES_IO_BOOTSTRAP_TOKEN`을 등록한다. `v0.1.0` 게시 직후 토큰을
  폐기하고 환경에서 제거한다. 이후 각 크레이트에 `budeul-ai/stonetread`, `release.yml`,
  `crates-io` 환경을 [Trusted Publisher](https://crates.io/docs/trusted-publishing)로 연결한다.
- PyPI는 프로젝트 생성 전에 [pending publisher](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/)로
  프로젝트 `stonetread`, 소유자 `budeul-ai`, 저장소 `stonetread`, 워크플로 `release.yml`,
  환경 `pypi`를 연결한다. PyPI API 토큰은 사용하지 않는다.

## 태그로 게시하기

1. `main`에 병합한 커밋의 CI·Docs·API compatibility를 확인한다. Actions에서 **Release → Run workflow**로 같은 커밋의 패키징을 미리 검증할 수 있다.
2. 확정한 커밋에 `git tag v0.3.5 <commit>`으로 태그를 만들고 `git push origin refs/tags/v0.3.5`으로 푸시한다. 버전은 Cargo 워크스페이스와 일치해야 한다. [게시 조건 검사](../../scripts/release/authorize.sh)는 보호된 태그와 main에 포함된 커밋인지 확인하고 같은 SHA의 세 검사가 끝나기를 기다린다.
3. Rust와 Python 배포본이 검증되면 [crates.io 게시](../../scripts/release/publish_crates.py) 후 PyPI 게시가 이어진다. Rust는 검증본과 바이트가 일치한 파일만 올린다. 0.1.0은 [신규 패키지 제한](https://crates.io/docs/rate-limits)에 따라 다섯 개를 게시하고 610초마다 하나씩 더 올린다.
4. [공개 인덱스 검사](../../scripts/release/check_registries.py)가 파일 15개의 SHA-256을 비교한다. PyPI 버전 정보가 설치 도구의 목록보다 먼저 갱신될 수 있어 두 곳에서 같은 파일 일곱 개를 확인한다. 각 레지스트리에서 SDK를 새로 설치하고 승인·재사용·철회·거절을 실행한 뒤 GitHub Release와 `SHA256SUMS`를 게시한다.

## 중단된 게시 재개

같은 Actions 실행에서 실패한 작업만 다시 실행한다. 이미 공개된 파일의 체크섬이 다르거나 회수된 상태면 중단하고 해당 버전을 조사한다. 태그를 옮기거나 기존 배포물을 교체하지 않는다. GitHub Release가 이미 있으면 유지한다.

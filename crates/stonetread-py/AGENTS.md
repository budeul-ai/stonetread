# Python 바인딩

[Python 설계](../../docs/design/python-bindings.md) · [wheel 검증](../../docs/development/testing.md)

- 실행은 `python/stonetread/_runtime.py`, AG-UI 접수·구독은 `python/stonetread/agui.py`, Rust SDK 연결은 `src/runtime.rs`, 스트림 수명과 취소는 `src/stream.rs`에서 찾는다. 실행 규칙은 Rust SDK와 공유한다.
- 메서드와 설정을 변경하면 `python/stonetread/_native.pyi`, `tests/parity.toml`, `tests/test_stubs.py`, 공개 문서에 미치는 영향을 확인한다. 비동기 구독은 대기 취소·삭제·조기 종료를 구분한다.
- 루트에서 `./scripts/check python`으로 새 wheel을 설치한 임시 환경에서 검증한다. 지원하는 Python 버전과 free-threaded 조합은 [CI](../../.github/workflows/ci.yml)를 확인한다.

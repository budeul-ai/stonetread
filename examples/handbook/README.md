# StoneTread 실행 예제

[빠른 시작](../../docs/examples/quickstart.md)과 [Components](../../docs/components/index.mdx)의 **전체 코드**에 표시되는 파일들이다. Rust 프로그램은 `src/bin/`, Python 프로그램은 `python/`에 있다. 아래 명령은 StoneTread 저장소 루트에서 실행한다.

```sh
cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin quickstart-weather
uv run --locked --project examples/handbook python examples/handbook/python/quickstart-weather.py
```

두 프로그램 모두 서울 날씨를 묻고 `weather`를 호출한 뒤 `서울은 맑고 12도입니다.`를 출력한다. 모델 응답과 날씨는 대본에 고정돼 있다. 다른 예제는 실행 명령의 파일 이름 또는 `--bin` 값을 바꾼다. Python은 CPython 3.14 이상 또는 3.14t 이상을 사용하고, 로컬 SDK 빌드에는 Rust 1.100 이상이 필요하다.

| 실행하려는 예제 | 준비 |
| --- | --- |
| `shipping` | [문서 홈](https://budeul-ai.github.io/stonetread/)의 배송비 예제다. 기본 주문 금액은 32,000원이다. 무료 배송을 확인하려면 Python 명령 뒤에 `50000`, Cargo 명령 뒤에 `-- 50000`을 붙인다. |
| `app-local-toolset` | `#[toolset]`으로 이슈 조회와 종료를 묶고 승인 후 변경된 상태를 확인한다. 외부 서비스 없이 실행할 수 있다. |
| `app-toolset-responses` | `--features openai-responses`를 추가한다. 키 없이 로컬 HTTP 서버에서 세 전송 방식으로 단위를 변환한다. [실행 명령과 요청 JSON](https://budeul-ai.github.io/stonetread/components/model-provider/#tool-groups) |
| `store-mysql`, `operations-takeover` | [Store](../../docs/components/store.mdx)의 전용 MySQL과 `STONETREAD_HANDBOOK_MYSQL_URL`. `operations-worker`는 변수가 없으면 메모리에서 실행한다. |
| `model-provider` | [ModelProvider](../../docs/components/model-provider.mdx)의 로컬 HTTP 모델 서버 또는 호환 엔드포인트. |
| `carrier-mcp` | [McpToolset](../../docs/components/mcp.mdx)의 Deskhand MCP 서버. |
| `streaming-server`, `app-server` | [서버 가이드](../../docs/examples/server.md)에 있는 로컬 서버를 하나 실행하고 다른 터미널이나 브라우저에서 요청을 보낸다. |
| `reference-approval-http` | [Python API 레퍼런스](../../docs/design/python-api.html)의 승인 요청을 두 번째 터미널에서 보낸다. |

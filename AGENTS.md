```text
crates/
├── stonetread/                 Rust SDK와 Runtime 조립
├── stonetread-py/              Python SDK와 asyncio 연동
├── stonetread-core/            공통 타입과 Store·ModelProvider·Tool 인터페이스
├── stonetread-engine/          실행 예약·인계, 모델·도구 호출, 쓰기 순서와 복구
├── stonetread-store/           Memory·MySQL 저장소와 공통 저장 규칙
├── stonetread-agui/            AG-UI 요청 해석, SSE 구독과 재접속
├── stonetread-model-provider/  모델 API 요청과 응답 스트림 변환
├── stonetread-mcp/             MCP 서버 연결, 도구 검색과 호출
└── stonetread-macros/          Rust 함수·메서드를 도구로 등록하는 #[tool]과 #[toolset]
```

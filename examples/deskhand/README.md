# Deskhand

StoneTread로 만든 온라인 가게의 팀 헬프 데스크 서버다.
[Deskhand 예제 앱 가이드](../../docs/demos/deskhand.md)에 구성, 실행 방법, 검증 시나리오가 있다.

## 재전송과 저장 비용 확인

`cargo run --locked --example ticket_admission`은 외부 계정 없이 새 요청·재전송·담당자 변경 거절을 확인한다.
`admitted_input()`은 대화에 새로 저장한 공개 사용자 메시지가 한 건이고 작성자가 요청자와 일치할 때 그 ID와 순번을 알려 준다.
기존 실행을 다시 연결하거나 입력이 병합된 경우 저장된 실행을 확인한다. 이 값으로 접근을 허용하지 않는다.

`stonetread_db` 대상의 로컬 디버그 span 중 `stonetread.db.writer`는 쓰기 요청부터 처리까지,
`stonetread.db.job`은 백그라운드 큐 조회 또는 실행 한 번을 감싼다. 여러 실행의 공용 flush는 한 요청에 귀속하지 않는다.
이 예제는 쓰기 구간을 표시한다. 내장 OTLP 레이어는 이 디버그 span을 전송하지 않는다.

## 주문 도구와 승인

Ops의 주문 도구 여섯 개를 [`OpsTools`](src/tools.rs)에 묶고 [에이전트 설정](src/agents.rs)에서 `.tool_group(ops.into_group())`으로 등록한다. `flat_names = "preserve"`로 `refund_order` 등 시나리오가 사용하는 기존 이름을 유지한다. Support에는 이 그룹을 등록하지 않는다.

이 예제는 단일 MySQL 쓰기 서버를 사용한다. [Shop](src/shop.rs)은 서버 UUID, 데이터베이스 이름, 실행 계정을 조합한 해시로 대상을 식별하고 새 연결마다 같은 대상인지 확인한다. 같은 가게에 연결된 다른 워커도 대기 중인 환불을 이어받을 수 있다. 서버를 교체하거나 계정을 바꾸면 실행 대상도 달라진다. 이전 버전에서 대상 정보 없이 대기 중인 환불은 업그레이드 전에 처리한다.

`cargo test --locked`는 외부 모델 없이 실행된다. `STONETREAD_TEST_MYSQL_URL`에 테스트용 MySQL 서버를 지정하면 워커 간 환불 재개 시험도 실행한다. 테스트 계정은 임시 데이터베이스를 만들고 지울 수 있어야 한다. [승인 재개 테스트 실행법과 기대 결과](https://budeul-ai.github.io/stonetread/demos/deskhand/#deskhand-tests)를 참고한다.

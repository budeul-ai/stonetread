---
slug: /guide
---

# StoneTread

StoneTread는 모델 호출, 도구 실행, 사람의 승인, 실행 기록을 관리하는 Rust·Python 프레임워크다. 대화형 앱은 AG-UI로 사용자의 메시지를 받고 답을 스트리밍한다. 문서 초안 작성 같은 백그라운드 작업은 대화 없이 실행하고 나중에 run ID로 결과를 조회할 수 있다.

## 시작하기

| 하려는 일 | 문서 |
| --- | --- |
| 로컬에서 첫 agent를 실행하고 결과 읽기 | [빠른 시작](examples/quickstart.md) |
| Rust 서비스에 도구를 묶고 승인한 뒤 실행하기 | [로컬 그룹과 실행 대상](components/tools.mdx#local-toolset) · [모델에 보낼 요청 비교](components/model-provider.mdx#tool-groups) |
| 필요한 기능의 Rust 또는 Python 코드 찾기 | [Components](components/index.mdx) |
| 메서드, 반환값, 오류 코드 확인하기 | [공개 API 레퍼런스](design/api.md) · [Python API 상세 레퍼런스](design/python-api.html) |
| 독립 Task와 하위 Agent의 도구 승인 받기 | [위임 승인과 호출별 결과](design/delegated-approvals.md) · [두 수신자 예제](components/permissions.mdx#task-approval) |
| 여러 워커가 같은 작업을 처리하는 방식 이해하기 | [프레임워크 구조](design/overview.md) · [실행과 인계](design/runtime.md) |

각 Rust·Python 탭에서 **핵심 로직**을 읽고 **전체 코드**를 펼치면, 복사할 소스와 저장소 루트에서 실행할 명령이 함께 나온다.

## 앱으로 따라가기

- [회의실 예약](demos/room-booking.md)은 Python 앱이다. 신청자가 요청을 보내면 agent가 예약 스킬을 읽고 담당자의 승인을 받은 뒤 예약을 확정한다.
- [Deskhand](demos/deskhand.md)는 Rust로 만든 고객 지원 앱이다. 상담 agent가 주문을 조회하고 운영 agent에게 작업을 넘긴다. 환불 승인과 브라우저에서 실행하는 도구도 포함한다.
- [HTTP 서버 예제](examples/server.md)는 Rust와 Python에서 AG-UI 요청 하나를 받아 SSE 응답을 여는 방법을 보여 준다.

## 자주 쓰는 용어

| 용어 | 의미 |
| --- | --- |
| `Agent` | 실행할 모델, 지침과 도구를 묶는 설정. 앱은 agent 키로 실행 대상을 고른다. |
| Thread | 사용자와 agent가 주고받은 메시지를 보관하는 대화. |
| [Task](design/task-and-run.md) | 같은 대화에서 따로 진행 상황을 확인하고, 추가 지시를 보내거나 취소할 수 있는 일. 여러 Run에 걸쳐 이어질 수 있다. |
| Run | 워커가 맡아 실행하고 종료 상태를 기록하는 단위. 한 Run에서 모델과 도구를 여러 번 호출할 수 있다. |
| `RunHandle` | 접수된 실행을 가리키는 객체. 현재 상태를 조회하거나 `wait()`로 결과를 기다린다. |
| `ToolCall` | 모델이 도구 이름과 인자를 지정한 호출. 앱이 등록한 서버 도구, 원격 MCP 도구, 브라우저 도구가 실행 대상이 될 수 있다. |
| `PermissionDecision` | `gate`가 반환하는 판단값. 호출을 즉시 실행할지, 승인·입력을 요청할지, 거절할지를 나타낸다. |
| `RunObserver` | 실행 완료를 전달받는 앱 콜백. 재전달될 수 있으므로 앱에서 중복 기록을 방지한다. |
| Cursor | 화면이 적용한 이벤트 순번. 재접속할 때 서버에 전달하면 해당 순번 다음부터 읽는다. |
| Lease · Takeover | 워커가 run을 담당할 수 있는 기간. 워커가 사라지면 다른 워커가 저장된 기록을 읽고 이어서 처리한다. |

## 문서 사이트 실행

Node.js 20.19 이상, pnpm, Python 3이 필요하다. 저장소 루트에서 `pnpm -C docs install --frozen-lockfile` 후 `pnpm -C docs start`로 실행한다. `pnpm -C docs build`는 문서 페이지를 빌드하고 내부 링크와 앵커를 검사한다.

로컬 문서 홈은 선택한 언어와 주문 금액으로 `shipping` 예제를 실행하고 표준 출력을 `Terminal`에 표시한다. Python 실행에는 uv, Rust 실행에는 Cargo가 필요하다. 정적 사이트에는 캡처한 표준 출력이 포함된다. 예제를 수정한 뒤 저장소 루트에서 `pnpm -C docs capture:quickstart`를 실행하면 두 언어의 기록을 갱신한다.

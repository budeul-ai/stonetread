# UTC 시각과 정밀도

Rust 공개 레코드와 `Store::now()`는 `time::UtcDateTime`을 사용한다. Python에서는 UTC 시간대가 있는 `datetime`으로 읽고, 값이 없으면 `None`을 받는다.

| 경계 | 표현 |
| --- | --- |
| Rust JSON 레코드 | RFC 3339의 UTC와 `Z`. 소수초는 정밀도에 따라 표시한다. 입력에 오프셋이 있으면 UTC로 변환한다. |
| MySQL | `DATETIME(6)`에 UTC로 기록한다. SQLx 경계에서 `time::OffsetDateTime`을 사용한다. |
| AG-UI | `expiresAt` 같은 시각을 UTC의 RFC 3339 문자열로 쓰고 밀리초 세 자리를 유지한다. |
| Python | `datetime`의 마이크로초 정밀도를 사용한다. |

[JSON 레코드](../../crates/stonetread-core/src/timestamp.rs) · [MySQL 변환](../../crates/stonetread-store/src/mysql/rows.rs) · [AG-UI 직렬화](../../crates/stonetread-agui/src/wire.rs)

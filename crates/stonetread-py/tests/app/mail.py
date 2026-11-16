"""A mailer that sends nothing and remembers what it was asked to send."""

from __future__ import annotations

from dataclasses import dataclass

from app.testing import Hold


@dataclass(frozen=True)
class SentMail:
    by: str | None
    to: str
    subject: str
    body: str


class FakeMailer:
    def __init__(self, hold: Hold | None = None) -> None:
        self.sent: list[SentMail] = []
        self._keys: set[str] = set()
        self._hold = hold

    async def send(self, by: str | None, to: str, subject: str, body: str) -> None:
        if self._hold is not None:
            await self._hold.wait()
        self.sent.append(SentMail(by, to, subject, body))

    async def send_once(self, key: str, by: str | None, to: str, subject: str, body: str) -> None:
        """As `send`, but a second request with the same key sends nothing."""
        if self._hold is not None:
            await self._hold.wait()
        if key not in self._keys:
            self._keys.add(key)
            self.sent.append(SentMail(by, to, subject, body))

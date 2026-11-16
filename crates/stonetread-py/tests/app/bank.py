"""A bank that moves no money."""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class Transfer:
    to: str
    amount: int
    approver: str | None


class FakeBank:
    def __init__(self) -> None:
        self.transfers: list[Transfer] = []

    async def transfer(self, to: str, amount: int, approver: str | None) -> None:
        self.transfers.append(Transfer(to, amount, approver))

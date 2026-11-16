"""Who calls the server: the header `x-user` (401 without it) and, optionally, `x-user-name`."""

from __future__ import annotations

from dataclasses import dataclass

from fastapi import Header, HTTPException

from stonetread import Author


@dataclass(frozen=True)
class User:
    id: str
    name: str | None = None

    @property
    def author(self) -> Author:
        return Author(self.id, name=self.name)


async def current_user(
    x_user: str | None = Header(default=None), x_user_name: str | None = Header(default=None)
) -> User:
    if x_user is None:
        raise HTTPException(401, "sign in first")
    return User(x_user, x_user_name)

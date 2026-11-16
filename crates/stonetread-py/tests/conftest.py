"""Fixtures of the binding's tests (phase 9 brief 5.2, 5.6)."""

from __future__ import annotations

import os
import secrets
from collections.abc import Iterator
from urllib.parse import urlsplit, urlunsplit

import pytest

from stonetread import _native

MYSQL_URL = "STONETREAD_TEST_MYSQL_URL"


@pytest.fixture(autouse=True)
def no_runtime_is_left_started() -> Iterator[None]:
    """Fails a test that leaves a Runtime started: its engine would run on into the next test."""
    yield
    left = _native._live_runtimes()
    assert left == 0, f"the test left {left} Runtime(s) started: shut it down (async with Runtime(..))"


def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    if os.environ.get(MYSQL_URL):
        return
    if os.environ.get("STONETREAD_REQUIRE_MYSQL"):
        # CI sets it, so that a missing database fails the run instead of skipping its tests.
        raise pytest.UsageError(f"STONETREAD_REQUIRE_MYSQL is set but {MYSQL_URL} is not")
    skip = pytest.mark.skip(reason=f"{MYSQL_URL} is not set")
    for item in items:
        if "mysql" in item.keywords:
            item.add_marker(skip)


@pytest.fixture
def mysql_url() -> Iterator[str]:
    """A fresh database `st_py_<12 hex digits>` on the server of `STONETREAD_TEST_MYSQL_URL`,
    dropped at the end."""
    import pymysql  # type: ignore[import-untyped]

    server = os.environ.get(MYSQL_URL)
    if not server:
        pytest.skip(f"{MYSQL_URL} is not set")
    parts = urlsplit(server)
    name = f"st_py_{secrets.token_hex(6)}"
    connection = pymysql.connect(
        host=parts.hostname or "127.0.0.1",
        port=parts.port or 3306,
        user=parts.username or "root",
        password=parts.password or "",
    )
    try:
        with connection.cursor() as cursor:
            cursor.execute(f"CREATE DATABASE `{name}`")
        yield urlunsplit((parts.scheme, parts.netloc, f"/{name}", "", ""))
    finally:
        with connection.cursor() as cursor:
            cursor.execute(f"DROP DATABASE IF EXISTS `{name}`")
        connection.close()

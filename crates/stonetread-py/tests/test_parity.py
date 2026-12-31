"""The parity inventory: every Python test of the page and twin files is a twin of a
Rust test or says why it has none, and every name in `parity.toml` exists, so the two suites stay
together. `python -m support.parity --write` (from tests/) brings the inventory up to date."""

from __future__ import annotations

import ast
import re
import tomllib
from pathlib import Path

TESTS = Path(__file__).resolve().parent
ROOT = TESTS.parent.parent.parent
INVENTORY = tomllib.loads((TESTS / "parity.toml").read_text(encoding="utf-8"))
TWIN_FILES = [
    "test_files.py",
    "test_background.py",
    "test_execution_policy.py", "test_run_text.py", "test_run_progress.py", "test_runtime.py", "test_hooks.py", "test_observer.py", "test_tool_decorator.py",
    "test_testing_helpers.py", "test_dispatch.py", "test_external_intake.py",
    "test_subagents.py", "test_task_graph.py", "test_delegated_approvals.py", "test_skill_toolset.py", "test_definitions.py", "test_gemini.py",
]


def python_tests(file: Path) -> list[str]:
    tree = ast.parse(file.read_text(encoding="utf-8"))
    return [
        node.name
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test_")
    ]


def split(entry: str) -> tuple[Path, str]:
    path, name = entry.split("::")
    return ROOT / path, name


def test_every_python_test_named_exists() -> None:
    missing = []
    for key in ("pair", "python_only"):
        for entry in INVENTORY.get(key, []):
            file, name = split(entry["python"])
            if not file.exists() or name not in python_tests(file):
                missing.append(entry["python"])
    assert missing == []


def test_every_rust_test_named_exists() -> None:
    missing = []
    for key in ("pair", "rust_only"):
        for entry in INVENTORY.get(key, []):
            file, name = split(entry["rust"])
            if not file.exists() or not re.search(rf"\bfn {re.escape(name)}\(", file.read_text(encoding="utf-8")):
                missing.append(entry["rust"])
    assert missing == []


def test_every_page_and_twin_test_is_a_pair_or_says_why_it_is_python_only() -> None:
    listed = {split(entry["python"]) for key in ("pair", "python_only") for entry in INVENTORY.get(key, [])}
    files = sorted(TESTS.glob("test_example_*.py")) + [TESTS / name for name in TWIN_FILES] + [TESTS / "test_mysql.py"]
    unlisted = [f"{file.name}::{name}" for file in files for name in python_tests(file) if (file, name) not in listed]
    assert unlisted == []


def test_every_rust_only_and_python_only_entry_says_why() -> None:
    unexplained = [
        entry.get("rust") or entry.get("python")
        for key in ("rust_only", "python_only")
        for entry in INVENTORY.get(key, [])
        if not entry.get("why") or entry["why"] == "TODO"
    ]
    assert unexplained == [], "write their reasons in parity.toml"

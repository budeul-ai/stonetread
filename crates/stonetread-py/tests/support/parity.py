"""Keeps `tests/parity.toml` in step with both suites.

`python -m support.parity --write` (from `tests/`) rewrites the inventory: a pair whose two tests
still exist is kept; a Python test whose name (without `test_`) is a Rust test's is paired with it;
every other Python test of the page and twin files is `python_only`, and every other Rust test of
the twin files is `rust_only`, each with the reason it had, or `why = "TODO"` for a new one, which
`test_parity.py` refuses until someone writes the reason.
"""

from __future__ import annotations

import ast
import re
import sys
import tomllib
from pathlib import Path

TESTS = Path(__file__).resolve().parent.parent
ROOT = TESTS.parent.parent.parent
RUST = ROOT / "crates" / "stonetread" / "tests"
INVENTORY = TESTS / "parity.toml"

# Each Python file and the Rust file its twins are in (None: twins anywhere in the suite).
FILES = {
    "test_files.py": None,
    "test_example_quickstart.py": "example_quickstart.rs",
    "test_example_tools.py": "example_tools.rs",
    "test_example_server.py": "example_server.rs",
    "test_example_memory.py": "example_memory.rs",
    "test_example_multi_agent.py": "example_multi_agent.rs",
    "test_example_client_tools.py": "example_client_tools.rs",
    "test_example_operations.py": "example_operations.rs",
    "test_example_testing.py": "example_testing.rs",
    "test_example_skills_and_toolsets.py": "example_skills_and_toolsets.rs",
    "test_skill_toolset.py": "example_skills_and_toolsets.rs",
    "test_run_text.py": "run_text.rs",
    "test_run_progress.py": None,
    "test_runtime.py": "runtime.rs",
    "test_hooks.py": "hooks.rs",
    "test_observer.py": "observer.rs",
    "test_tool_decorator.py": "tool_macro.rs",
    "test_testing_helpers.py": "testing_helpers.rs",
    "test_mysql.py": None,
    "test_dispatch.py": None,
    "test_external_intake.py": None,
    "test_subagents.py": None,
    "test_task_graph.py": "task_graph.rs",
    "test_delegated_approvals.py": None,
    "test_gemini.py": "gemini.rs",
    "test_definitions.py": "definitions.rs",
    "test_execution_policy.py": "execution_policy.rs",
}
# Rust files whose tests without a Python twin are listed as `rust_only`, with the twin files'.
ALSO_SCANNED = ["shutdown.rs", "sigterm.rs"]
TEST_FN = re.compile(r"#\[(?:tokio::)?test[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:async )?fn (\w+)\(")


def python_tests(file: Path) -> list[str]:
    tree = ast.parse(file.read_text(encoding="utf-8"))
    return [
        node.name
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test_")
    ]


def rust_tests() -> dict[str, list[str]]:
    return {file.name: TEST_FN.findall(file.read_text(encoding="utf-8")) for file in RUST.glob("*.rs")}


def write() -> None:
    old = tomllib.loads(INVENTORY.read_text(encoding="utf-8")) if INVENTORY.exists() else {}
    whys = {entry["python"]: entry["why"] for entry in old.get("python_only", [])}
    whys |= {entry["rust"]: entry["why"] for entry in old.get("rust_only", [])}
    kept = {entry["python"]: entry["rust"] for entry in old.get("pair", [])}
    rust = rust_tests()
    anywhere = {name: file for file, names in rust.items() for name in names}

    def rust_path(file: str, name: str) -> str:
        return f"crates/stonetread/tests/{file}::{name}"

    def exists(path: str) -> bool:
        # A recorded pair can also point to a shared test body invoked by the
        # memory and MySQL test harnesses, or to another crate's test suite.
        file, name = path.split("::")
        source = ROOT / file
        return source.is_file() and bool(re.search(rf"\bfn {re.escape(name)}\(", source.read_text(encoding="utf-8")))

    pairs: list[tuple[str, str]] = []
    python_only: list[str] = []
    for py_file, rs_file in FILES.items():
        for name in python_tests(TESTS / py_file):
            path = f"crates/stonetread-py/tests/{py_file}::{name}"
            base = name.removeprefix("test_")
            if path in kept and exists(kept[path]):
                pairs.append((path, kept[path]))
            elif rs_file and base in rust.get(rs_file, []):
                pairs.append((path, rust_path(rs_file, base)))
            elif base in anywhere:
                pairs.append((path, rust_path(anywhere[base], base)))
            else:
                python_only.append(path)
    for path, rs in kept.items():
        file, name = path.removeprefix("crates/stonetread-py/tests/").split("::")
        py_file = TESTS / file
        if file not in FILES and exists(rs) and py_file.is_file() and name in python_tests(py_file):
            pairs.append((path, rs))
    paired = {rust for _, rust in pairs}
    rust_only = [
        rust_path(file, name)
        for file in sorted({f for f in FILES.values() if f} | set(ALSO_SCANNED))
        for name in rust.get(file, [])
        if rust_path(file, name) not in paired
    ]
    lines = [
        "# The parity inventory: which Rust scenarios have a Python twin, which are",
        "# Rust only and why, which Python tests have no Rust twin and why. tests/test_parity.py checks it;",
        "# `python -m support.parity --write` (from tests/) brings it up to date.",
        "",
    ]
    for py, rs in pairs:
        lines += ["[[pair]]", f'python = "{py}"', f'rust = "{rs}"', ""]
    for rs in rust_only:
        lines += ["[[rust_only]]", f'rust = "{rs}"', f'why = "{whys.get(rs, "TODO")}"', ""]
    for py in python_only:
        lines += ["[[python_only]]", f'python = "{py}"', f'why = "{whys.get(py, "TODO")}"', ""]
    INVENTORY.write_text("\n".join(lines), encoding="utf-8")


if __name__ == "__main__":
    if sys.argv[1:] != ["--write"]:
        raise SystemExit("usage: python -m support.parity --write")
    write()

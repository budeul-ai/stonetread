"""The end of a program with runs in flight (ruling P2): no crash and no hang at interpreter exit.

The crash came about once in 25 to 50 programs, so each case runs 60 programs, 8 at a time.
"""

from __future__ import annotations

import os
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

TESTS = Path(__file__).parent
PROGRAMS = 60
CRASH = ("Segmentation fault", "Fatal Python error", "panicked", "Traceback", "Exception ignored", "Abort")


def run(case: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-m", "support.exit_program", case],
        cwd=TESTS,
        env={**os.environ, "PYTHONPATH": str(TESTS)},
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )


@pytest.mark.parametrize("case", ["async", "def", "approval"])
def test_a_program_that_ends_with_runs_in_flight_exits_cleanly(case: str) -> None:
    with ThreadPoolExecutor(8) as pool:
        done = list(pool.map(run, [case] * PROGRAMS))
    for program in done:
        assert program.returncode == 0, program.stderr[-2000:]
        assert program.stdout.splitlines()[-1] == "returned"
        assert not [line for line in program.stderr.splitlines() if any(text in line for text in CRASH)]
        # The engine's one warning names the runs it let go; nothing else is said.
        warnings = [line for line in program.stderr.splitlines() if "WARN" in line or "warning" in line.lower()]
        assert len(warnings) <= 2, program.stderr


def test_a_program_that_shut_down_exits_silently() -> None:
    with ThreadPoolExecutor(8) as pool:
        done = list(pool.map(run, ["clean"] * 16))
    for program in done:
        assert program.returncode == 0, program.stderr[-2000:]
        assert program.stdout.splitlines()[-1] == "returned"
        assert program.stderr == ""

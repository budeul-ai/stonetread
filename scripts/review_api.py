"""Check a release transition against its reviewed public API changes."""

import difflib
import re
import subprocess
import sys
from pathlib import Path


def reviewed(language, changes, version="0.4.5"):
    inventory = Path(__file__).with_name(f"{language}-{version}.txt")
    actual = sorted(changes)
    expected = inventory.read_text().splitlines()
    if not expected or actual != expected:
        print("\n".join(difflib.unified_diff(expected, actual, "reviewed", "observed", lineterm="")))
        sys.exit(f"Unexpected {language} API delta")
    print(f"{language} migration matched {len(expected)} reviewed changes")


def rust_changes(report):
    # cargo-semver-checks 0.52.0 prints absolute and line-numbered locations.
    # Compare the diagnostic and API path, independent of checkout directory.
    groups = re.split(r"^--- failure (\w+):.*? ---\n", report, flags=re.M)
    if len(groups) != 1 + 2 * report.count("--- failure "):
        raise ValueError("Unrecognized semver-checks diagnostics")
    for lint, details in zip(groups[1::2], groups[2::2], strict=True):
        rows = details.split("\nFailed in:\n", 1)[1].split("\n\n", 1)[0].splitlines()
        if not rows:
            raise ValueError(f"No affected items for {lint}")
        for row in rows:
            item = re.sub(r"(?:, previously)? in (?:file )?[^,\n]*?\.rs:\d+", "", row.strip())
            yield f"{lint} {item}"


if __name__ == "__main__":
    command = [
        "cargo", "semver-checks", "--workspace", "--exclude", "stonetread-py",
        "--all-features", "--baseline-root", sys.argv[1], "--release-type", "patch",
        "--color", "never",
    ]
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    print(result.stdout)
    finished = re.findall(r"^ +Finished \[.*?\] (stonetread[\w-]*)$", result.stdout, flags=re.M)
    if result.returncode != 100 or len(set(finished)) != 8:
        sys.exit("Expected patch diagnostics and a completed comparison for all eight crates")
    reviewed("rust", rust_changes(result.stdout), sys.argv[2] if len(sys.argv) > 2 else "0.4.5")

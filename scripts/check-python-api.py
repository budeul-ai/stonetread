# /// script
# requires-python = ">=3.14"
# dependencies = ["griffe==2.4.1"]
# ///
"""Check the public Python modules, including re-exports from the native stubs."""

import sys
from pathlib import Path

import griffe


def api(root):
    package = griffe.load(
        "stonetread",
        search_paths=[root / "crates/stonetread-py/python"],
        allow_inspection=False,
        resolve_aliases=True,
        resolve_external=False,
    )
    return {name: module for name, module in package.modules.items() if not name.startswith("_")} | {
        "stonetread": package,
    }


def check(old, new):
    for name, previous in old.items():
        if name not in new:
            yield f"Removed module {previous.path}"
            continue
        current = new[name]
        for export in sorted(set(previous.exports or ()) - set(current.exports or ())):
            yield f"Removed export {previous.path}.{export}"
        for change in griffe.find_breaking_changes(previous, current):
            yield change.explain()


if __name__ == "__main__":
    baseline = Path(sys.argv[1]).resolve()
    issues = sorted(set(check(api(baseline), api(Path.cwd()))))
    if issues:
        sys.exit("\n".join(issues))
    print("Python API compatible")

# /// script
# requires-python = ">=3.14"
# dependencies = ["griffe==2.4.1"]
# ///
"""Check the public Python modules, including re-exports from the native stubs."""

import re
import shutil
import sys
import tempfile
import tomllib
from pathlib import Path

import griffe

from review_api import reviewed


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
            # Keep the complete public path and signature diagnostic, without
            # console colors, checkout-specific locations or changing line numbers.
            description = re.sub(r"\x1b\[[\d;]*m", "", change.explain())
            yield f"{previous.path} {description.split(': ', 1)[1]}"


def release(root):
    return tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"]


def baseline_api(baseline):
    # Compare the renamed types and all of their members across the 0.4 boundary.
    # Never edit the original baseline or skip signature checks.
    if not (release(baseline).startswith("0.3.") and release(Path.cwd()) == "0.4.0"):
        return api(baseline)
    with tempfile.TemporaryDirectory() as tmp:
        package = Path("crates/stonetread-py/python/stonetread")
        out = Path(tmp) / package
        shutil.copytree(baseline / package, out)
        for name in ("__init__.py", "_definitions.py", "_native.pyi", "_runtime.py"):
            source = out / name
            text = re.sub(r"\bConnectRequest\b", "ToolsetRequest", source.read_text())
            text = re.sub(r"\bCatalog\b", "AgentCatalog", text)
            source.write_text(text.replace("connectors: Mapping[", "toolset_providers: Mapping["))
        return api(Path(tmp))


if __name__ == "__main__":
    baseline = Path(sys.argv[1]).resolve()
    issues = sorted(set(check(baseline_api(baseline), api(Path.cwd()))))
    if release(baseline) == "0.4.4" and release(Path.cwd()) == "0.4.5":
        reviewed("python", issues)
    elif release(baseline) == "0.4.5" and release(Path.cwd()) == "0.5.0":
        reviewed("python", issues, "0.5.0")
    elif issues:
        sys.exit("\n".join(issues))
    else:
        print("Python API compatible")

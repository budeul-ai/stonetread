"""Publish only the checked Cargo archives from the protected release job."""

import hashlib
import json
import os
import subprocess
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import urlopen

import verify

# The first five include all dependencies of the two adapters, including dev-dependencies.
FIRST = ("stonetread-core", "stonetread-macros", "stonetread-store",
         "stonetread-model-provider", "stonetread-engine")
LAST = ("stonetread-agui", "stonetread-mcp", "stonetread")


def existing(name, version):
    try:
        with urlopen(f"https://index.crates.io/st/on/{name}", timeout=30) as response:
            return next((v for v in map(json.loads, response) if v["vers"] == version), None)
    except HTTPError as error:
        if error.code == 404:
            return None
        raise


def pending(directory, version):
    missing = set()
    for name in sorted(verify.CRATES):
        file = directory / f"{name}-{version}.crate"
        digest = hashlib.sha256(file.read_bytes()).hexdigest()
        entry = existing(name, version)
        if entry is None:
            missing.add(name)
        else:
            verify.check(entry["cksum"] == digest and not entry["yanked"], f"Conflicting release of {name}")
            print(f"Already published and verified {file.name}", flush=True)
    return missing


def batches(version, missing):
    if not missing:
        return
    if version != "0.1.0":
        yield 0, sorted(missing)
        return
    verify.check(set(FIRST + LAST) == verify.CRATES, "Review first publication order")
    first = [name for name in FIRST if name in missing]
    if first:
        yield 0, first
    # https://crates.io/docs/rate-limits allows five new names then one per ten minutes.
    for name in LAST:
        if name in missing:
            yield 610, [name]


def publish(directory):
    version = verify.version()
    verify.check(os.environ.get("GITHUB_REF") == f"refs/tags/v{version}", "Unexpected release tag")
    token = os.environ.pop("CARGO_REGISTRY_TOKEN")
    verify.check(token, "Missing publishing credentials")
    for delay, names in batches(version, pending(directory, version)):
        if delay:
            print(f"Waiting {delay}s for the next new crate slot", flush=True)
            time.sleep(delay)
        args = ["--locked", "--no-verify", *[arg for name in names for arg in ("-p", name)]]
        subprocess.run(["cargo", "package", *args], check=True)
        for name in names:
            filename = f"{name}-{version}.crate"
            verify.check(
                (Path("target/package") / filename).read_bytes() == (directory / filename).read_bytes(),
                f"Repackaged bytes differ for {filename}",
            )
        subprocess.run(
            ["cargo", "publish", *args],
            env={**os.environ, "CARGO_REGISTRY_TOKEN": token},
            check=True,
        )


if __name__ == "__main__":
    publish(Path("verified"))

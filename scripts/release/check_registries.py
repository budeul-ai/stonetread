"""Compare both public indexes with tested artifacts, then run a fresh Rust consumer."""

import hashlib
import json
import tempfile
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import publish_crates
import verify


def pypi_matches(directory, version):
    expected = {}
    for file in directory.iterdir():
        with file.open("rb") as stream:
            expected[file.name] = hashlib.file_digest(stream, "sha256").hexdigest()
    verify.check(len(expected) == 7, "Expected one sdist and six wheels")
    try:
        with urlopen(f"https://pypi.org/pypi/stonetread/{version}/json", timeout=30) as response:
            files = json.load(response)["urls"]
    except HTTPError as error:
        if error.code == 404:
            return False
        raise
    for item in files:
        name = item["filename"]
        verify.check(not item["yanked"] and expected.get(name) == item["digests"]["sha256"],
                     f"Unexpected PyPI artifact {name}")
    if set(expected) != {item["filename"] for item in files}:
        return False

    # The installer index can lag behind the version-specific JSON endpoint.
    # Wait for the tested wheels there too. A mismatch is a hard error.
    request = Request("https://pypi.org/simple/stonetread/",
                      headers={"Accept": "application/vnd.pypi.simple.v1+json"})
    try:
        with urlopen(request, timeout=30) as response:
            indexed = json.load(response)["files"]
    except HTTPError as error:
        if error.code == 404:
            return False
        raise
    present = set()
    for item in indexed:
        name = item["filename"]
        if name in expected:
            verify.check(item["yanked"] is False and item["hashes"]["sha256"] == expected[name],
                         f"Unexpected PyPI installer artifact {name}")
            present.add(name)
    return present == set(expected)


def main():
    version = verify.version()
    for attempt in range(12):
        if attempt:
            time.sleep(15)
        if not publish_crates.pending(Path("rust"), version) and pypi_matches(Path("python"), version):
            break
    else:
        raise SystemExit("Not all verified files are visible in both indexes yet")
    print("Both registries match the tested artifacts", flush=True)
    with tempfile.TemporaryDirectory() as directory:
        verify.rust_consumer(Path(directory), version)


if __name__ == "__main__":
    main()

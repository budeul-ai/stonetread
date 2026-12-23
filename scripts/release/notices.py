"""Collect upstream notices for both native wheel targets from the locked Cargo graph."""

import json
import re
import shutil
import subprocess
from pathlib import Path

# These crates omit the repository license from their .crate. Each text is
# LICENSE at the revision recorded by Cargo in the package's .cargo_vcs_info.json.
JSONSCHEMA = ("jsonschema", "0399b89fe0145d6be90492f513d6319b44d479bf")
UPSTREAM = {
    "async-openai": ("async-openai", "e4daebb3ef3f4b89df9fbab5fb319bff077dcfce"),
    "jsonschema-graph": JSONSCHEMA,
    "jsonschema-regex": JSONSCHEMA,
    "jsonschema-value": JSONSCHEMA,
    "uuid-simd": ("simd", "d74c030d9dc4f3cae02146d1f497ff62726ef09a"),
    "vsimd": ("simd", "d74c030d9dc4f3cae02146d1f497ff62726ef09a"),
}

NOTICE = re.compile(r"^(?:LICEN[CS]E|COPYING|COPYRIGHT|NOTICE)(?:[._-].*)?$|[-_]LICENSE$", re.IGNORECASE)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def collect(package):
    folder = Path(package["manifest_path"]).parent
    for path in sorted(folder.rglob("*")):
        if path.is_file() and (NOTICE.search(path.name) or path.parent.name == "LICENSES"):
            yield str(path.relative_to(folder)), path.read_text(encoding="utf-8")
    if package["name"] in UPSTREAM:
        name, sha = UPSTREAM[package["name"]]
        if json.loads((folder / ".cargo_vcs_info.json").read_text())["git"]["sha1"] != sha:
            raise SystemExit(f"Review the upstream license for {name} at its new revision")
        src = Path(__file__).parent / "licenses" / f"{name}-MIT.txt"
        yield f"{package['repository']}/blob/{sha}/LICENSE", src.read_text(encoding="utf-8")


def main():
    metadata = json.loads(output("cargo", "metadata", "--format-version", "1", "--locked"))
    packages = {(p["name"], "v" + p["version"]): p for p in metadata["packages"]}
    tree = output(
        "cargo",
        "tree",
        "--locked",
        "-p",
        "stonetread-py",
        "-e",
        "normal,build",
        "--target",
        "x86_64-unknown-linux-gnu",
        "--target",
        "aarch64-apple-darwin",
        "--prefix",
        "none",
        "--format",
        "{p}",
    )
    # Group identical texts without discarding attribution or the source filenames.
    texts = {}
    dependencies = sorted({tuple(line.split()[:2]) for line in tree.splitlines() if line})
    for key in dependencies:
        package = packages[key]
        if package["id"] in metadata["workspace_members"]:
            continue
        files = list(collect(package))
        if not files or not package["license"]:
            raise SystemExit(f"Review missing license or notices for {key}")
        for path, text in files:
            if not text.strip():
                raise SystemExit(f"Empty notice for {key}: {path}")
            label = f"{' '.join(key)} ({package['license']}) — {path}"
            texts.setdefault(text, []).append(label)

    dest = Path("crates/stonetread-py/python/stonetread/_licenses")
    dest.mkdir(exist_ok=True)
    with (dest / "dependencies.txt").open("w", encoding="utf-8") as f:
        print("Rust dependencies for the Linux x86_64 and macOS arm64 wheels, including build tools.", file=f)
        for text, labels in texts.items():
            print("\n" + "=" * 72, *labels, "", text, sep="\n", file=f)
    rust = Path(output("rustc", "--print", "sysroot")) / "share/doc/rust"
    shutil.copyfile(rust / "COPYRIGHT-library.html", dest / "COPYRIGHT-library.html")
    print(f"Collected {len(texts)} distinct notices and Rust standard library notices")


if __name__ == "__main__":
    main()

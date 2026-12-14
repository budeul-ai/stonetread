"""Offline release checks. None of these commands can upload a package."""

import argparse
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
from email.parser import BytesParser
from pathlib import Path
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[2]
PYTHON = ROOT / "crates/stonetread-py"
CRATES = {
    "stonetread",
    "stonetread-core",
    "stonetread-engine",
    "stonetread-store",
    "stonetread-macros",
    "stonetread-agui",
    "stonetread-model-provider",
    "stonetread-mcp",
}


def read_toml(path):
    return tomllib.loads(path.read_text(encoding="utf-8"))


def check(ok, message):
    if not ok:
        raise SystemExit(message)


def version():
    value = read_toml(ROOT / "Cargo.toml")["workspace"]["package"]["version"]
    check(re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value), "Expected X.Y.Z")
    return value


def manifest():
    release = version()
    workspace = read_toml(ROOT / "Cargo.toml")["workspace"]
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--format-version", "1", "--locked", "--no-deps"], cwd=ROOT
        )
    )
    packages = {p["name"]: p for p in metadata["packages"]}
    check(set(packages) == CRATES | {"stonetread-py"}, "Review the release package list")
    for name, pkg in packages.items():
        check(pkg["version"] == release and pkg["license"] == "Apache-2.0", name)
        if name == "stonetread-py":
            check(pkg["publish"] == [], "Keep the Python extension off crates.io")
            continue
        check(pkg["publish"] == ["crates-io"], f"Unexpected publish target for {name}")
        check(workspace["dependencies"][name]["version"] == "=" + release, name)
    mysql = ("stonetread", "stonetread-engine", "stonetread-store", "stonetread-agui")
    check(
        len({(ROOT / "crates" / name / "build.rs").read_bytes() for name in mysql}) == 1,
        "Keep all four MySQL test build scripts identical",
    )
    project = read_toml(PYTHON / "pyproject.toml")["project"]
    check(
        project["name"] == "stonetread"
        and project["dynamic"] == ["version"]
        and "version" not in project
        and project["license"] == "Apache-2.0",
        "Python metadata",
    )
    print(release)


def rust(directory):
    release = version()
    expected = {f"{name}-{release}.crate" for name in CRATES}
    files = {p.name for p in directory.glob("*.crate")}
    check(files == expected, f"Check packaged crates: {files ^ expected}")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    with tempfile.TemporaryDirectory() as tmp:
        app = Path(tmp)
        patches = []
        for name in sorted(CRATES):
            folder = f"{name}-{release}"
            with tarfile.open(directory / f"{folder}.crate") as archive:
                archive.extractall(app, filter="data")
            crate = app / folder
            for file in crate.rglob("*"):
                if file.is_file():
                    inspect_member(str(file.relative_to(app)), file.read_bytes())
            pkg = read_toml(crate / "Cargo.toml")["package"]
            vcs = json.loads((crate / ".cargo_vcs_info.json").read_text())["git"]
            check(vcs["sha1"] == head and not vcs.get("dirty"), f"Wrong source for {name}")
            check(pkg["name"] == name and pkg["version"] == release, name)
            check((crate / "LICENSE").read_bytes() == (ROOT / "LICENSE").read_bytes(), name)
            check((crate / "README.md").read_bytes() == (ROOT / "crates/README.md").read_bytes(), name)
            if name == "stonetread-store":
                migrations = ROOT / "crates/stonetread-store/migrations"
                for sql in migrations.glob("*.sql"):
                    check((crate / "migrations" / sql.name).read_bytes() == sql.read_bytes(), sql.name)
            patches.append(f'{name} = {{ path = "{folder}" }}')

        rust_consumer(app, release, patches)


def rust_consumer(app, release, patches=None):
    # The same application runs before upload from extracted archives and after upload from crates.io.
    (app / "src").mkdir()
    shutil.copyfile(Path(__file__).with_name("consumer.rs"), app / "src/main.rs")
    (app / "Cargo.toml").write_text(
        f"""[package]
name = "consumer"
version = "0.0.0"
edition = "2024"

[dependencies]
st = {{ package = "stonetread", version = "={release}", default-features = false }}
serde_json = "1"
tokio = {{ version = "1", features = ["macros", "rt-multi-thread"] }}

[features]
default = ["st/default"]
"""
        + ("\n[patch.crates-io]\n" + "\n".join(patches) + "\n" if patches else "")
    )
    env = os.environ.copy()
    env["RUSTUP_TOOLCHAIN"] = read_toml(ROOT / "rust-toolchain.toml")["toolchain"]["channel"]
    if not patches:
        subprocess.run(["cargo", "run"], cwd=app, env=env, check=True)
        return
    for flags in (["--no-default-features"], [], ["--features", "st/mcp,st/openai-responses"]):
        print(f"Testing {release} {flags or 'default'}", flush=True)
        subprocess.run(["cargo", "run", "--offline", *flags], cwd=app, env=env, check=True)


def inspect_member(name, content):
    parts = Path(name).parts
    check(not Path(name).is_absolute() and ".." not in parts, f"Unsafe archive path: {name}")
    excluded = {".git", ".venv", "node_modules", "__pycache__", "taskspace", "AGENTS.md"}
    check(
        not excluded & set(parts)
        and "tests/js/" not in name
        and not any(p.startswith(".env") for p in parts),
        f"Unwanted file: {name}",
    )
    check(
        not any(path in content for path in (b"/Users/", b"/home/", b"/.codex/"))
        and not re.search(rb"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----", content),
        f"Review local paths or private key material in {name}",
    )


def python_packages(directory, platform):
    release = version()
    base = f"stonetread-{release}"
    platforms = {"macos": "macosx_11_0_arm64", "linux": "manylinux_2_28_x86_64"}
    targets = list(platforms.values()) if platform == "all" else [platforms[platform]]
    abis = ["cp314-abi3", "cp314-cp314t", "cp315-abi3.abi3t"]
    wheels = {f"{base}-{abi}-{target}.whl" for abi in abis for target in targets}
    files = {p.name for p in directory.iterdir()}
    unexpected = files ^ (wheels | {base + ".tar.gz"})
    check(not unexpected, f"Unexpected or missing release files: {unexpected}")

    readme = (PYTHON / "README.md").read_bytes()
    license_text = (ROOT / "LICENSE").read_bytes()
    with tarfile.open(directory / (base + ".tar.gz")) as archive:
        sources = {}
        for entry in archive:
            if entry.isdir():
                continue
            check(entry.isfile() and entry.name.startswith(base + "/"), entry.name)
            check(not entry.name.endswith((".so", ".pyd", ".pyc")), entry.name)
            content = archive.extractfile(entry).read()
            inspect_member(entry.name, content)
            sources[entry.name.removeprefix(base + "/")] = content
    package = BytesParser().parsebytes(sources["PKG-INFO"], headersonly=True)
    check(
        package["Name"] == "stonetread"
        and package["Version"] == release
        and package["License-Expression"] == "Apache-2.0"
        and package["Requires-Python"] == ">=3.14"
        and not package.get_all("Requires-Dist"),
        "Unexpected Python package metadata",
    )
    check(sources["LICENSE"] == license_text and sources["README.md"] == readme, "sdist metadata")
    check(sources["Cargo.lock"] == (ROOT / "Cargo.lock").read_bytes(), "sdist Cargo.lock")
    check(sources["crates/stonetread-py/uv.lock"] == (PYTHON / "uv.lock").read_bytes(), "sdist uv.lock")
    for name in ("dependencies.txt", "COPYRIGHT-library.html"):
        check(sources[f"python/stonetread/_licenses/{name}"].strip(), f"Empty notice: {name}")
    for filename in sorted(wheels):
        with ZipFile(directory / filename) as wheel:
            names = wheel.namelist()
            check(len(set(names)) == len(names), f"Duplicate wheel entry: {filename}")
            check(
                any(re.fullmatch(r"stonetread/_native[^/]*[.]so", name) for name in names),
                f"No native module: {filename}",
            )
            for name in names:
                inspect_member(name, wheel.read(name))
            info = base + ".dist-info"
            check(wheel.read(info + "/licenses/LICENSE") == license_text, filename)
            metadata = wheel.read(info + "/METADATA")
            check(metadata == sources["PKG-INFO"] and readme.strip() in metadata, "Inconsistent metadata")
            for file in (
                "py.typed",
                "_native.pyi",
                "_licenses/dependencies.txt",
                "_licenses/COPYRIGHT-library.html",
            ):
                path = "stonetread/" + file
                check(wheel.read(path) == sources["python/" + path], path)
            sbom = json.loads(wheel.read(info + "/sboms/stonetread-py.cyclonedx.json"))
            check(sbom["components"] and sbom["bomFormat"] == "CycloneDX", "Missing SBOM")
        print(f"Verified {filename}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("manifest")
    commands.add_parser("rust").add_argument("directory", type=Path)
    python = commands.add_parser("python")
    python.add_argument("directory", type=Path)
    python.add_argument("--platform", choices=["macos", "linux", "all"], default="all")
    args = parser.parse_args()
    if args.command == "manifest":
        manifest()
    elif args.command == "rust":
        rust(args.directory)
    else:
        python_packages(args.directory, args.platform)


if __name__ == "__main__":
    main()

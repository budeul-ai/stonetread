"""Install this checkout into a disposable project, then run both SDK examples."""

import json
import os
import re
import shutil
import subprocess
import sys
import textwrap
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]


def install(project: Path) -> Path:
    # Omit --skill deliberately. The short install must discover only the public skill.
    env = os.environ.copy()
    env.pop("INSTALL_INTERNAL_SKILLS", None)
    env.update(
        HOME=str(project / "home"),
        DISABLE_TELEMETRY="1",
        npm_config_ignore_scripts="true",
    )
    subprocess.run(
        [
            "npx",
            "--yes",
            "skills@1.11.0",
            "add",
            str(ROOT),
            "--agent",
            "codex",
            "claude-code",
            "cursor",
            "--copy",
            "--yes",
        ],
        cwd=project,
        env=env,
        check=True,
    )
    for folder in (".agents", ".claude"):
        skills = project / folder / "skills"
        if {item.name for item in skills.iterdir()} != {"stonetread"}:
            raise SystemExit(f"Unexpected skills in {skills}")
        subprocess.run(
            ["diff", "-r", ROOT / "skills/stonetread", skills / "stonetread"],
            check=True,
        )
    return project / ".agents/skills/stonetread/assets"


def check(project: Path) -> None:
    assets = install(project)
    if (assets.parent / "LICENSE").read_bytes() != (ROOT / "LICENSE").read_bytes():
        raise SystemExit("The installed skill must include StoneTread's license")
    for doc in assets.parent.rglob("*.md"):
        for href in re.findall(r"\]\(([^)]+)\)", doc.read_text()):
            if href.startswith(("https://", "#")):
                continue
            target = (doc.parent / href.partition("#")[0]).resolve()
            if not target.is_relative_to(assets.parent.resolve()) or not target.is_file():
                raise SystemExit(f"Invalid installed link in {doc.name}: {href}")
    # Keep the quickstart excerpts in sync with the programs installed and run below.
    readme = (ROOT / "README.md").read_text()
    for language, filename, indent in (("python", "approval.py", 8), ("rust", "approval.rs", 4)):
        snippets = re.findall(rf"^```{language}\n(.*?)^```$", readme, re.MULTILINE | re.DOTALL)
        program = (assets / filename).read_text()
        if not snippets:
            raise SystemExit(f"Missing {language} quickstart in README")
        for snippet in snippets:
            if snippet not in program and textwrap.indent(snippet, " " * indent) not in program:
                raise SystemExit(f"README {language} snippet differs from the installed {filename}")
    manifest = project / "Cargo.toml"
    manifest.write_text(f"""[package]
name = "skill-example"
version = "0.0.0"
edition = "2024"

[[bin]]
name = "approval"
path = ".agents/skills/stonetread/assets/approval.rs"

[[bin]]
name = "selected"
path = ".agents/skills/stonetread/assets/selected.rs"

[dependencies]
stonetread = {{ path = {json.dumps(str(ROOT / "crates/stonetread"))}, default-features = false }}
tokio = {{ version = "1", features = ["macros", "rt-multi-thread"] }}
serde_json = "1"
""")
    shutil.copyfile(ROOT / "Cargo.lock", project / "Cargo.lock")
    for program, args, expected in (
        ("approval", ["approve"], "writes=1 grants=1"),
        ("approval", ["reject"], "writes=0 grants=0"),
        ("selected", [], "tasks=2 replay=same tool=weekly"),
    ):
        rust = ["cargo", "run", "--quiet", "--manifest-path", str(manifest), "--bin", program, "--"]
        python = [sys.executable, "-I", str(assets / f"{program}.py")]
        for command in (rust, python):
            output = subprocess.check_output([*command, *args], cwd=ROOT, text=True).strip()
            if output != expected:
                raise SystemExit(f"Unexpected result for {program} {args}: {output}")
            print(Path(command[0]).name, program, *args, output)


if __name__ == "__main__":
    with TemporaryDirectory(prefix="stonetread-skill-") as tmp:
        check(Path(tmp))

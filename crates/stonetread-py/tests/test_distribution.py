"""Check the license shipped in the installed wheel."""

from importlib.metadata import distribution
from pathlib import Path


def test_wheel_contains_the_project_license() -> None:
    package = distribution("stonetread")
    assert package.metadata.get("License-Expression") == "Apache-2.0"
    assert "LICENSE" in package.metadata.get_all("License-File", [])
    license_text = (Path(__file__).resolve().parents[3] / "LICENSE").read_text(encoding="utf-8")
    assert package.read_text("licenses/LICENSE") == license_text


def test_wheel_uses_workspace_version_and_python_readme() -> None:
    import tomllib

    root = Path(__file__).resolve().parents[3]
    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    package = distribution("stonetread")
    assert package.version == workspace["package"]["version"]
    assert package.metadata["Name"] == "stonetread"
    assert not package.requires
    assert package.metadata["Description-Content-Type"].startswith("text/markdown")
    readme = (root / "crates/stonetread-py/README.md").read_text(encoding="utf-8")
    assert package.metadata["Description"].strip() == readme.strip()

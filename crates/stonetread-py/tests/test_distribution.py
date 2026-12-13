"""Check the license shipped in the installed wheel."""

from importlib.metadata import distribution
from pathlib import Path


def test_wheel_contains_the_project_license() -> None:
    package = distribution("stonetread")
    assert package.metadata.get("License-Expression") == "Apache-2.0"
    assert "LICENSE" in package.metadata.get_all("License-File", [])
    license_text = (Path(__file__).resolve().parents[3] / "LICENSE").read_text(encoding="utf-8")
    assert package.read_text("licenses/LICENSE") == license_text

"""Package the two multi-file apps for the documentation download links."""
from io import BytesIO
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

DOCS = Path(__file__).resolve().parents[1]
DEMOS = {
    "room-booking": ["app.py", "index.html", "pyproject.toml", "uv.lock", "test_app.py", "README.md"],
    "deskhand": ["Cargo.toml", "Cargo.lock", "README.md", "src", "skills", "tests", "scenarios"],
}


def package(name, entries):
    project = DOCS.parent / "examples" / name
    buffer = BytesIO()
    with ZipFile(buffer, "w") as archive:
        for entry in entries:
            path = project / entry
            files = sorted(path.rglob("*")) if path.is_dir() else [path]
            for file in files:
                if file.is_file() and "__pycache__" not in file.parts and not file.name.startswith("."):
                    info = ZipInfo(f"{name}/{file.relative_to(project).as_posix()}")
                    info.external_attr = file.stat().st_mode << 16
                    archive.writestr(info, file.read_bytes(), compress_type=ZIP_DEFLATED)
    output = DOCS / "static" / "downloads" / f"{name}.zip"
    output.parent.mkdir(parents=True, exist_ok=True)
    if not output.exists() or output.read_bytes() != buffer.getvalue():
        output.write_bytes(buffer.getvalue())


for demo, entries in DEMOS.items():
    package(demo, entries)

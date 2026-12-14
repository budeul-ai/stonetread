"""Check rendered links, including downloads skipped by Docusaurus."""
import os
import re
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urljoin, urlsplit

build = Path(__file__).resolve().parents[1] / "build"
site = os.environ["DOCS_URL"].rstrip("/") + "/"
base = urlsplit(site)


def check_file(page, value, path):
    target = build / path
    if not path or path.endswith("/"):
        target /= "index.html"
    if not target.is_file():
        raise SystemExit(f"{page}: missing file for {value}")
    return target


class PageLinks(HTMLParser):
    def __init__(self, page):
        super().__init__()
        self.page = page.relative_to(build)
        self.url = urljoin(site, self.page.as_posix())

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if key not in {"href", "src", "poster"} or not value or value.startswith("#"):
                continue
            url = urlsplit(urljoin(self.url, value))
            if url.netloc != base.netloc:
                continue
            path = unquote(url.path)
            if not path.startswith(base.path):
                raise SystemExit(f"{self.page}: link outside {base.path}: {value}")
            check_file(self.page, value, path.removeprefix(base.path))


if not (build / "index.html").is_file():
    raise SystemExit("Missing docs/build/index.html")
for page in build.rglob("index.html"):
    PageLinks(page).feed(page.read_text(encoding="utf-8"))

# The package registries and coding skill link directly to public pages outside the docs build.
root = build.parents[1]
entrypoints = [
    *root.glob("*.md"),
    root / "crates/README.md",
    *root.glob("crates/*/README.md"),
    *root.glob("examples/*/README.md"),
    *root.glob("skills/stonetread/**/*.md"),
]
published = "https://budeul-ai.github.io/stonetread/"
for page in entrypoints:
    for value in re.findall(r"\]\((https://[^)\s]+)\)", page.read_text(encoding="utf-8")):
        if value.startswith(published):
            url = urlsplit(value.removeprefix(published))
            target = check_file(page.relative_to(root), value, unquote(url.path))
            if url.fragment and f'id="{unquote(url.fragment)}"' not in target.read_text(encoding="utf-8"):
                raise SystemExit(f"{page.relative_to(root)}: missing anchor for {value}")

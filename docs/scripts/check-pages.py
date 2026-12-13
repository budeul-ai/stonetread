"""Check rendered links, including downloads skipped by Docusaurus."""
import os
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urljoin, urlsplit

build = Path(__file__).resolve().parents[1] / "build"
site = os.environ["DOCS_URL"].rstrip("/") + "/"
base = urlsplit(site)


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
            target = build / path.removeprefix(base.path)
            if path.endswith("/"):
                target /= "index.html"
            if not target.is_file():
                raise SystemExit(f"{self.page}: missing file for {value}")


if not (build / "index.html").is_file():
    raise SystemExit("Missing docs/build/index.html")
for page in build.rglob("index.html"):
    PageLinks(page).feed(page.read_text(encoding="utf-8"))

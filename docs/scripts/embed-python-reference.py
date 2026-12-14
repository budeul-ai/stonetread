"""Bundle the handbook's Python programs into its offline HTML reference."""
import json
import re
from pathlib import Path


def main() -> None:
    docs = Path(__file__).resolve().parents[1]
    reference = docs / "design/python-api.html"
    examples = docs.parent / "examples/handbook/python"
    html = reference.read_text(encoding="utf-8")
    programs = {
        name: (examples / f"{name}.py").read_text(encoding="utf-8")
        for name in sorted(set(re.findall(r' data-program="([a-z0-9-]+)"', html)))
    }
    # Keep Python strings such as "</script>" inside the JSON script element.
    bundle = json.dumps(programs, ensure_ascii=False, separators=(",", ":")).replace("<", r"\u003c")
    opening = '<script type="application/json" id="handbook-programs">'
    before, rest = html.split(opening, 1)
    _, after = rest.split("</script>", 1)
    rendered = f"{before}{opening}{bundle}</script>{after}"
    if rendered != html:
        reference.write_text(rendered, encoding="utf-8")
    # Serve the same file at a stable URL for PyPI and direct bookmarks.
    public = docs / "static/design/python-api.html"
    public.parent.mkdir(parents=True, exist_ok=True)
    public.write_text(rendered, encoding="utf-8")


if __name__ == "__main__":
    main()

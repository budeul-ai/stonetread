"""The example pages' Python blocks and where the tests place them (brief 5.3).

A placed block is framed in a test file or an `app/` module by

    # ---- examples/<page> block <n> (lines <a>-<b>) ----
    ...the block's lines, as written (indented when it is a helper's body)...
    # ---- end of examples/<page> block <n> ----

or, for a block placed in parts, `block <n>, part (lines ..)`. `test_pages.py` checks that every
region is its block's text (a part: a contiguous run of its lines) and that every block is placed.

`python -m support.pages --write` (from `tests/`) rewrites every whole-block region with the page's
current text and line numbers; parts are kept by hand. A region is matched to its block by its text
first (the same text, else the most similar block of the page), and by its number only when no block
is similar: pages gain and lose blocks while they are edited.
"""

from __future__ import annotations

import difflib
import re
import sys
from dataclasses import dataclass
from pathlib import Path

TESTS = Path(__file__).resolve().parent.parent
PAGES = TESTS.parent.parent.parent / "docs" / "examples"

START = re.compile(
    r"^(?P<indent>\s*)# ---- examples/(?P<page>[\w.-]+\.md) block (?P<n>\d+)(?P<part>, part)? \(lines \d+-\d+\) ----$"
)


@dataclass(frozen=True)
class Block:
    page: str
    n: int
    first: int  # the line of the page where it starts
    lines: list[str]


@dataclass(frozen=True)
class Region:
    file: Path
    start: int  # index of the start marker in the file
    end: int  # index of the end marker
    indent: str
    page: str
    n: int
    part: bool
    lines: list[str]  # without the indent


def blocks(page: str) -> list[Block]:
    """The Python blocks of a page, in order."""
    text = (PAGES / page).read_text(encoding="utf-8").split("\n")
    out: list[Block] = []
    start: int | None = None
    for i, line in enumerate(text):
        if line.startswith("```python"):
            start = i + 1
        elif start is not None and line.startswith("```"):
            out.append(Block(page, len(out) + 1, start + 1, text[start:i]))
            start = None
    return out


def pages() -> list[str]:
    return sorted(path.name for path in PAGES.glob("*.md"))


def regions(file: Path) -> list[Region]:
    """The placed blocks of a file."""
    text = file.read_text(encoding="utf-8").split("\n")
    out: list[Region] = []
    i = 0
    while i < len(text):
        m = START.match(text[i])
        if not m:
            i += 1
            continue
        end_marker = f"{m['indent']}# ---- end of examples/{m['page']} block {m['n']} ----"
        try:
            end = text.index(end_marker, i + 1)
        except ValueError:
            raise AssertionError(f"{file}:{i + 1}: no `{end_marker.strip()}`") from None
        indent = m["indent"]
        body = [line[len(indent):] if line.startswith(indent) else line.lstrip() for line in text[i + 1:end]]
        out.append(Region(file, i, end, indent, m["page"], int(m["n"]), bool(m["part"]), body))
        i = end + 1
    return out


def placed_files() -> list[Path]:
    return sorted(p for p in TESTS.rglob("*.py") if ".venv" not in p.parts and p.name != "pages.py")


def find(part: list[str], block: Block) -> int | None:
    """Where `part` starts in the block's lines, or None."""
    n = len(part)
    for k in range(len(block.lines) - n + 1):
        if block.lines[k:k + n] == part:
            return k
    return None


def match(region: Region) -> Block | None:
    """The block a region places: by text (equal, or containing a part), else the most similar
    block, else the block its number names."""
    all_blocks = blocks(region.page)
    for block in all_blocks:
        if (block.lines == region.lines) if not region.part else (find(region.lines, block) is not None):
            return block
    if region.part:
        return None
    text = "\n".join(region.lines)
    scored = [(difflib.SequenceMatcher(None, text, "\n".join(b.lines)).ratio(), b) for b in all_blocks]
    scored.sort(key=lambda pair: -pair[0])
    if scored and scored[0][0] >= 0.6:
        return scored[0][1]
    return all_blocks[region.n - 1] if region.n <= len(all_blocks) else None


def write() -> None:
    """Rewrites every whole-block region with the page's current text."""
    for file in placed_files():
        found = regions(file)
        if not found:
            continue
        text = file.read_text(encoding="utf-8").split("\n")
        for region in reversed(found):
            block = match(region)
            if block is None:
                print(f"{file.name}: no block of {region.page} matches the region at line {region.start + 1}", file=sys.stderr)
                continue
            if region.part:
                at = find(region.lines, block)
                assert at is not None
                first, last = block.first + at, block.first + at + len(region.lines) - 1
                kind = ", part"
                body = [f"{region.indent}{line}" if line else "" for line in region.lines]
            else:
                first, last = block.first, block.first + len(block.lines) - 1
                kind = ""
                body = [f"{region.indent}{line}" if line else "" for line in block.lines]
            head = f"{region.indent}# ---- examples/{region.page} block {block.n}{kind} (lines {first}-{last}) ----"
            tail = f"{region.indent}# ---- end of examples/{region.page} block {block.n} ----"
            text[region.start:region.end + 1] = [head, *body, tail]
        file.write_text("\n".join(text), encoding="utf-8")


if __name__ == "__main__":
    if sys.argv[1:] != ["--write"]:
        raise SystemExit("usage: python -m support.pages --write")
    write()

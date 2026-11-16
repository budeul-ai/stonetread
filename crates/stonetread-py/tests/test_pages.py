"""Every Python block of every example page is placed in the tests as the page writes it
(brief 5.3), and stays so while the pages change: `python -m support.pages --write` (from `tests/`)
refreshes a placed block from its page."""

from __future__ import annotations

from support import pages


def test_every_placed_block_is_its_pages_text() -> None:
    wrong = []
    for file in pages.placed_files():
        for region in pages.regions(file):
            all_blocks = pages.blocks(region.page)
            if region.n > len(all_blocks):
                wrong.append(f"{file.name}: {region.page} has no block {region.n}")
                continue
            block = all_blocks[region.n - 1]
            if region.part:
                if pages.find(region.lines, block) is None:
                    wrong.append(f"{file.name}: a part of {region.page} block {region.n} is not the page's text")
            elif region.lines != block.lines:
                wrong.append(f"{file.name}: {region.page} block {region.n} differs from the page")
    assert wrong == [], "\n".join(wrong + ["run `python -m support.pages --write` from tests/ and check the tests"])


def test_every_python_block_of_every_page_is_placed() -> None:
    covered: dict[tuple[str, int], set[int]] = {}
    for file in pages.placed_files():
        for region in pages.regions(file):
            all_blocks = pages.blocks(region.page)
            if region.n > len(all_blocks):
                continue
            block = all_blocks[region.n - 1]
            at = 0 if not region.part else pages.find(region.lines, block)
            if at is None:
                continue
            covered.setdefault((region.page, region.n), set()).update(range(at, at + len(region.lines)))
    missing = []
    for page in pages.pages():
        for block in pages.blocks(page):
            lines = covered.get((page, block.n), set())
            left = [i for i, line in enumerate(block.lines) if line.strip() and i not in lines]
            if left:
                missing.append(f"{page} block {block.n} (lines {block.first}-{block.first + len(block.lines) - 1})")
    assert missing == [], "not placed: " + ", ".join(missing)

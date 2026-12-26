"""Check both entry points and local links without making network calls."""

import re
from pathlib import Path

root = Path(__file__).resolve().parents[1]
for file in [root / "README.md", root / "README.ru.md", *root.glob("docs/*.md")]:
    peer = file.with_name(
        file.name.removesuffix(".ru.md") + ".md"
        if file.name.endswith(".ru.md")
        else file.stem + ".ru.md"
    )
    assert peer.is_file(), peer
    text = file.read_text(encoding="utf-8")
    assert text.count("```") % 2 == 0, file
    for dest in re.findall(r"\]\(([^)]+)\)", text):
        if not dest.startswith(("https://", "http://", "#")):
            assert (file.parent / dest.split("#")[0]).is_file(), (file, dest)

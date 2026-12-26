"""Package the native build and tracked demo assets, then exercise the archive."""

import platform
import re
import shutil
import subprocess as sp
import tempfile
from pathlib import Path

root = Path(__file__).resolve().parents[1]
version = re.search(
    r'^version = "([0-9]+[.][0-9]+[.][0-9]+)"$', (root / "Cargo.toml").read_text(), re.M
)[1]
system = {"Windows": "windows", "Darwin": "macos", "Linux": "linux"}[platform.system()]
arch = {"arm64": "arm64", "aarch64": "arm64", "x86_64": "x86_64", "amd64": "x86_64"}[
    platform.machine().lower()
]
name = f"meowlights-{version}-{system}-{arch}"
exe = "meowlights.exe" if system == "windows" else "meowlights"


def run(folder, *args):
    sp.run([str(folder / exe), *args], cwd=folder, check=True, timeout=90)


with tempfile.TemporaryDirectory() as tmp:
    stage = Path(tmp).resolve() / name
    stage.mkdir()
    tracked = (
        sp.check_output(
            [
                "git",
                "ls-files",
                "-z",
                "--",
                "LICENSE",
                "NOTICE.md",
                "README*.md",
                "docs",
                "skills",
                "effects",
                "examples",
                "transitions",
                "crates/sdk/src/lib.rs",
                ".github/workflows/ci.yml",
            ],
            cwd=root,
        )
        .decode()
        .split("\0")
    )
    for path in filter(None, tracked):
        dest = stage / path
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(root / path, dest)
    shutil.copy2(root / "target" / "release" / exe, stage / exe)
    assert (
        sp.check_output([str(stage / exe), "--version"], text=True).strip()
        == f"meowlights {version}"
    )
    for folder, flags in [("effects", []), ("transitions", ["--transition"])]:
        for source in sorted((stage / folder).glob("*.rs")):
            run(stage, "build", *flags, str(source), "-o", str(source.with_suffix(".wasm")))
    output = root / "dist"
    output.mkdir(exist_ok=True)
    archive = shutil.make_archive(
        str(output / name), "zip" if system == "windows" else "gztar", stage.parent, name
    )
    fresh = stage.parent / "verify"
    shutil.unpack_archive(archive, fresh)
    run(fresh / name, "--json", "project", "examples/winter.meow.json")
    run(fresh / name, "--json", "show", "examples/show.json")
    print(archive)

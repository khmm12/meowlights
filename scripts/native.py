"""Run the actual downloaded kit, not a local rebuild."""

import shutil
import subprocess as sp
import tempfile
from pathlib import Path

from package import ROOT, TARGETS, VERSION, executable, host_target, smoke

target = host_target()
name = f"meowlights-{VERSION}-{TARGETS[target]}"
archive = ROOT / "dist" / (name + (".zip" if "windows" in target else ".tar.gz"))
with tempfile.TemporaryDirectory() as work:
    shutil.unpack_archive(archive, work)
    folder = Path(work) / name
    exe = folder / executable(target)
    if target.startswith("aarch64-apple"):
        sp.run(["codesign", "--verify", exe], check=True, timeout=30)
    smoke(folder, [exe])
    sp.run(
        [exe, "build", "effects/solstice.rs", "-o", "test.wasm"],
        cwd=folder,
        check=True,
        timeout=90,
    )
    sp.run([exe, "export", "test.wasm", "-o", "compiled"], cwd=folder, check=True, timeout=90)

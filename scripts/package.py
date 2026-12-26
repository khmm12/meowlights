"""Build sample modules on the host; archive each target's actual executable."""

import argparse
import platform
import re
import shutil
import subprocess as sp
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
VERSION = re.search(
    r'^version = "([0-9]+[.][0-9]+[.][0-9]+)"$', (ROOT / "Cargo.toml").read_text(), re.M
)[1]
LINUX = "x86_64-unknown-linux-gnu"
ARM = "aarch64-unknown-linux-gnu"
TARGETS = {
    LINUX: "linux-x86_64",
    ARM: "linux-arm64",
    "aarch64-apple-darwin": "macos-arm64",
    "x86_64-apple-darwin": "macos-x86_64",
    "x86_64-pc-windows-gnu": "windows-x86_64",
}


def check_binary(data, target):
    """Reject wrong architecture, format or object type (not a runtime check)."""

    def uint(offset, size):
        return int.from_bytes(data[offset : offset + size], "little")

    if len(data) < 64:
        raise ValueError("truncated binary")
    if target in (LINUX, ARM):
        valid = (
            data.startswith(b"\x7fELF\x02\x01")
            and uint(16, 2) in (2, 3)
            and uint(24, 8) != 0  # ELF entry point, not just a shared object
            and uint(18, 2) == (183 if target == ARM else 62)
        )
    elif target.endswith("darwin"):
        cpu = 0x0100000C if target.startswith("aarch64") else 0x01000007
        valid = uint(0, 4) == 0xFEEDFACF and uint(4, 4) == cpu and uint(12, 4) == 2
    else:
        pe = uint(60, 4)
        valid = (
            data.startswith(b"MZ")
            and data[pe : pe + 6] == b"PE\0\0\x64\x86"
            and uint(pe + 24, 2) == 0x20B
            and uint(pe + 22, 2) & 0x2002 == 2
        )
    if not valid:
        raise ValueError(f"not a {target} executable")


def host_target():
    system = {"Windows": "windows", "Darwin": "macos", "Linux": "linux"}[platform.system()]
    arch = {"arm64": "arm64", "aarch64": "arm64", "x86_64": "x86_64", "amd64": "x86_64"}[
        platform.machine().lower()
    ]
    return next(t for t, label in TARGETS.items() if label == f"{system}-{arch}")


def executable(target):
    return "meowlights.exe" if "windows" in target else "meowlights"


def binary(target):
    out = ROOT / "target"
    if target != host_target():
        out /= target
    return out / "release" / executable(target)


def assets(stage, host):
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
                ".github/workflows",
            ],
            cwd=ROOT,
        )
        .decode()
        .split("\0")
    )
    for path in filter(None, tracked):
        dest = stage / path
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / path, dest)
    for folder, flags in [("effects", []), ("transitions", ["--transition"])]:
        for source in sorted((stage / folder).glob("*.rs")):
            sp.run(
                [host, "build", *flags, source, "-o", source.with_suffix(".wasm")],
                check=True,
                timeout=90,
            )


def smoke(folder, command):
    if (
        sp.check_output([*command, "--version"], cwd=folder, text=True, timeout=30).strip()
        != f"meowlights {VERSION}"
    ):
        raise ValueError("unexpected version")
    for args in [
        ("project", "examples/winter.meow.json"),
        ("show", "examples/show.json"),
        ("show", "examples/relay-fir.json"),
        ("show", "examples/relay-curtain.json", "--map", "examples/relay-grid.json"),
    ]:
        sp.run([*command, "--json", *args], cwd=folder, check=True, timeout=90)


def package(tmp, shared, target, qemu_root):
    name = f"meowlights-{VERSION}-{TARGETS[target]}"
    stage = tmp / name
    shutil.copytree(shared, stage)
    exe = executable(target)
    source = binary(target)
    check_binary(source.read_bytes(), target)
    shutil.copyfile(source, stage / exe)
    (stage / exe).chmod(0o755)
    archive = shutil.make_archive(
        str(ROOT / "dist" / name), "zip" if exe.endswith(".exe") else "gztar", tmp, name
    )
    fresh = tmp / "verify"
    shutil.unpack_archive(archive, fresh)
    folder = fresh / name
    if (folder / exe).read_bytes() != source.read_bytes():
        raise ValueError("archive mismatch")
    if target == host_target():
        smoke(folder, [folder / exe])
    elif target == ARM:
        smoke(folder, ["qemu-aarch64", "-L", qemu_root, folder / exe])
    print(archive)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--all-targets", action="store_true", help="assemble the five Linux-built kits"
    )
    parser.add_argument("--qemu-root", default="/usr/aarch64-linux-gnu")
    args = parser.parse_args()
    host = host_target()
    if args.all_targets and host != LINUX:
        parser.error("release packaging requires Linux x86_64")
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp).resolve()
        shared = tmp / "assets"
        assets(shared, binary(host))
        for target in TARGETS if args.all_targets else [host]:
            package(tmp, shared, target, args.qemu_root)


if __name__ == "__main__":
    main()

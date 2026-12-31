"""Verify GoReleaser kits against the exact Cargo outputs and staged files."""

import json
import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from package import (  # noqa: E402
    ARM,
    LINUX,
    ROOT,
    TARGETS,
    VERSION,
    check_binary,
    executable,
    smoke,
)


def files(root):
    return {p.relative_to(root) for p in root.rglob("*") if p.is_file()}


class MarketplaceTests(unittest.TestCase):
    def test_integration_repository(self):
        # Marketplace validates the repository root before looking at the component.
        repo = json.loads((ROOT / "hacs.json").read_text(encoding="utf-8"))
        component = ROOT / "custom_components/meowlights/manifest.json"
        manifest = json.loads(component.read_text(encoding="utf-8"))
        self.assertEqual(repo["name"], manifest["name"])
        self.assertFalse(repo.get("content_in_root"))
        self.assertFalse(repo.get("zip_release"))
        self.assertEqual(manifest["domain"], "meowlights")
        self.assertEqual(manifest["version"], VERSION)


class BinaryTests(unittest.TestCase):
    def test_no_truncated_or_mislabeled_files(self):
        for target in TARGETS:
            for data in [b"", b"MZ", b"\x7fELF", b"\xcf\xfa\xed\xfe", bytes(128)]:
                with self.subTest(target=target), self.assertRaises(ValueError):
                    check_binary(data, target)

    def test_kits(self):
        shared = ROOT / "dist/kit"
        assets = files(shared)
        self.assertIn(Path("LICENSE"), assets)
        for target, label in TARGETS.items():
            name = f"meowlights-{VERSION}-{label}"
            ext = ".zip" if "windows" in target else ".tar.gz"
            with self.subTest(target=target), tempfile.TemporaryDirectory() as tmp:
                shutil.unpack_archive(ROOT / "dist" / (name + ext), tmp)
                folder = Path(tmp) / name
                exe = folder / executable(target)
                self.assertEqual(files(folder), assets | {Path(exe.name)})
                for path in assets:
                    self.assertEqual(
                        (shared / path).read_bytes(), (folder / path).read_bytes(), path
                    )
                data = exe.read_bytes()
                self.assertEqual(
                    data, (ROOT / "target" / target / "release" / exe.name).read_bytes()
                )
                check_binary(data, target)
                if "linux" in target:
                    with self.assertRaises(ValueError):
                        check_binary(data[:24] + bytes(8) + data[32:], target)
                for other in TARGETS.keys() - {target}:
                    with self.assertRaises(ValueError):
                        check_binary(data, other)
                if target == LINUX:
                    smoke(folder, [exe])
                elif target == ARM:
                    root = os.getenv("QEMU_LD_PREFIX", "/usr/aarch64-linux-gnu")
                    smoke(folder, ["qemu-aarch64", "-L", root, exe])


if __name__ == "__main__":
    unittest.main()

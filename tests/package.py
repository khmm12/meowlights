"""Catch swapped or malformed binaries before publishing a foreign kit."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from package import TARGETS, binary, check_binary  # noqa: E402


class BinaryTests(unittest.TestCase):
    def test_no_truncated_or_mislabeled_files(self):
        for target in TARGETS:
            for data in [b"", b"MZ", b"\x7fELF", b"\xcf\xfa\xed\xfe", bytes(128)]:
                with self.subTest(target=target), self.assertRaises(ValueError):
                    check_binary(data, target)

    def test_real_binaries(self):
        for target in TARGETS:
            data = binary(target).read_bytes()
            check_binary(data, target)
            if "linux" in target:
                with self.assertRaises(ValueError):
                    check_binary(data[:24] + bytes(8) + data[32:], target)
            for other in TARGETS.keys() - {target}:
                with self.subTest(target=target, wrong=other), self.assertRaises(ValueError):
                    check_binary(data, other)


if __name__ == "__main__":
    unittest.main()

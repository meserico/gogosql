"""Tests of helpers in scripts/integration-tests.py that need no server.

Run with `python -m unittest discover scripts`.
"""
from __future__ import annotations

import importlib.util
import os
import stat
import tempfile
import unittest
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("integration_tests", HERE / "integration-tests.py")
it = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(it)


def _link(zf: zipfile.ZipFile, name: str, target: str) -> None:
    info = zipfile.ZipInfo(name)
    info.create_system = 3
    info.external_attr = (stat.S_IFLNK | 0o777) << 16
    zf.writestr(info, target)


@unittest.skipIf(os.name == "nt", "symbolic links are restored on Unix only")
class Extract(unittest.TestCase):
    def test_symlink_entries_become_links(self):
        with tempfile.TemporaryDirectory() as work:
            archive = Path(work) / "a.zip"
            with zipfile.ZipFile(archive, "w") as zf:
                real = zipfile.ZipInfo("ic/libclntsh.so.23.1")
                real.create_system = 3
                real.external_attr = (stat.S_IFREG | 0o755) << 16
                zf.writestr(real, b"\x7fELF")
                _link(zf, "ic/libclntsh.so", "libclntsh.so.23.1")
            dest = Path(work) / "out"
            it.extract(archive, dest)
            link = dest / "ic" / "libclntsh.so"
            self.assertTrue(link.is_symlink())
            self.assertEqual(os.readlink(link), "libclntsh.so.23.1")
            self.assertEqual(link.read_bytes(), b"\x7fELF")

    def test_link_leaving_the_folder_is_refused(self):
        with tempfile.TemporaryDirectory() as work:
            archive = Path(work) / "a.zip"
            with zipfile.ZipFile(archive, "w") as zf:
                _link(zf, "ic/evil", "../../etc/passwd")
            with self.assertRaises(OSError):
                it.extract(archive, Path(work) / "out")


if __name__ == "__main__":
    unittest.main()

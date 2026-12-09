"""Tests of gogosql-cmd.py and scripts/term.py helpers that run no external tool.

Run with `python -m unittest discover scripts`.
"""
from __future__ import annotations

import importlib.util
import io
import os
import sys
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import term  # noqa: E402

_spec = importlib.util.spec_from_file_location("gogosql_cmd", HERE.parent / "gogosql-cmd.py")
cmd = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(cmd)


class Tty(io.StringIO):
    def isatty(self):
        return True


class Colour(unittest.TestCase):
    def test_plain_when_redirected(self):
        self.assertEqual(term.style("x", "1", io.StringIO()), "x")

    def test_plain_when_no_color_is_set(self):
        with mock.patch.dict(os.environ, {"NO_COLOR": "1"}):
            self.assertEqual(term.style("x", "1", Tty()), "x")

    @unittest.skipIf(os.name == "nt", "a Unix terminal")
    def test_coloured_on_a_terminal(self):
        env = {k: v for k, v in os.environ.items() if k != "NO_COLOR"}
        with mock.patch.dict(os.environ, env, clear=True):
            self.assertEqual(term.style("x", "1", Tty()), "\033[1mx\033[0m")


class MetainfoReleases(unittest.TestCase):
    BASE = ('<component>\n  <releases>\n    <release version="0.1.0" date="2026-01-01" />\n'
            '  </releases>\n</component>\n')

    def test_new_version_goes_first(self):
        out = cmd.ProjectVersion.with_release(self.BASE, "0.2.0", "2026-02-02")
        self.assertLess(out.index('"0.2.0"'), out.index('"0.1.0"'))
        self.assertIn('<release version="0.2.0" date="2026-02-02" />', out)

    def test_listed_version_is_left_alone(self):
        self.assertEqual(cmd.ProjectVersion.with_release(self.BASE, "0.1.0", "2030-01-01"), self.BASE)

    def test_metainfo_lists_the_workspace_version(self):
        version = cmd.ProjectVersion(None, None).current()
        self.assertIn(f'<release version="{version}"', cmd.METAINFO.read_text(encoding="utf-8"))

    def test_bump_writes_the_metainfo(self):
        self.assertIn(cmd.METAINFO, cmd.ProjectVersion(None, None).files())


if __name__ == "__main__":
    unittest.main()


class DuckDbCache(unittest.TestCase):
    """A restored build cache can hold libduckdb's folder without the library in it."""

    def fetch(self, cache, files):
        folder = cache / "v9.9.9" / "linux-amd64"
        folder.mkdir(parents=True)
        for name in files:
            (folder / name).write_text("")
        duck = cmd.DuckDb(console=mock.Mock())
        with (
            mock.patch.object(cmd, "DUCKDB_CACHE", cache),
            mock.patch.object(cmd.DuckDb, "version", lambda self: "v9.9.9"),
            mock.patch.dict(cmd.DuckDb.SHA256, {("v9.9.9", "linux-amd64"): "0" * 64}),
            mock.patch.object(cmd, "download", side_effect=RuntimeError("downloading")),
        ):
            return duck.fetch("linux-amd64")

    def test_a_folder_with_the_library_is_used(self):
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            got = self.fetch(Path(tmp), ["libduckdb.so"])
            self.assertEqual(got, Path(tmp) / "v9.9.9" / "linux-amd64")

    def test_a_folder_without_the_library_is_downloaded_again(self):
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(RuntimeError, "downloading"):
                self.fetch(Path(tmp), ["duckdb.h"])

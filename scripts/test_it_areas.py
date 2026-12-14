"""Tests of the change -> live test selection in it_areas.py.

Run with `python -m unittest discover scripts` (or `python gogosql-cmd.py check`, which runs them
first). They read the real test files of crates/gogosql-it, so a renamed test that falls out of
its area shows up here too.
"""
from __future__ import annotations

import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
import it_areas  # noqa: E402

TESTS = ROOT / "crates" / "gogosql-it" / "tests"


def select(*paths: str):
    return it_areas.select(paths)


class ProviderFiles(unittest.TestCase):
    def test_provider_file_selects_only_its_engine_and_areas(self):
        self.assertEqual(select("crates/providers/oracle/src/plan.rs"), {"oracle": {"plan"}})

    def test_unknown_provider_file_selects_every_area_of_its_engine(self):
        self.assertEqual(select("crates/providers/sqlserver/src/connection.rs"),
                         {"mssql": set(it_areas.EVERY_AREA)})

    def test_file_only_provider_has_no_server(self):
        self.assertEqual(select("crates/providers/sqlite/src/lib.rs"), {})

    def test_gated_provider_file_also_selects_its_extra_server_engine(self):
        self.assertEqual(select("crates/providers/postgresql/src/catalog.rs"),
                         {"postgres": {"metadata", "schema_compare", "admin"},
                          "postgres96": set(it_areas.EVERY_AREA)})
        self.assertEqual(set(select("crates/providers/postgresql/src/scripter.rs")),
                         {"postgres", "postgres96"})
        # Other provider files leave the older server alone.
        self.assertEqual(set(select("crates/providers/postgresql/src/value.rs")), {"postgres"})

    def test_extra_server_test_file_selects_its_engine(self):
        self.assertEqual(select("crates/gogosql-it/tests/postgres96.rs"),
                         {"postgres96": set(it_areas.EVERY_AREA)})
        self.assertEqual(select("crates/gogosql-it/tests/mariadb.rs"),
                         {"mariadb": set(it_areas.EVERY_AREA)})

    def test_mysql_plan_reader_also_selects_mariadb(self):
        self.assertEqual(select("crates/providers/mysql/src/plan.rs"),
                         {"mysql": {"plan"}, "mariadb": set(it_areas.EVERY_AREA)})
        self.assertEqual(set(select("crates/providers/mysql/src/ddl.rs")), {"mysql"})

    def test_shared_files_leave_extra_server_engines_alone(self):
        self.assertNotIn("postgres96", select("Cargo.lock", "crates/gogosql-data/src/session.rs"))
        self.assertEqual(it_areas.ui_tests("postgres96", None), {})
        self.assertNotIn("mariadb", select("Cargo.lock", "crates/gogosql-data/src/session.rs"))
        self.assertEqual(it_areas.ui_tests("mariadb", None), {})


class VendoredCrates(unittest.TestCase):
    def test_every_vendored_crate_is_mapped(self):
        folders = sorted(d.name for d in (it_areas.ROOT / "crates" / "vendor").iterdir() if d.is_dir())
        unmapped = [f for f in folders if f not in it_areas.VENDOR_ENGINES]
        self.assertEqual(unmapped, [], "add these to it_areas.VENDOR_ENGINES")


class Rules(unittest.TestCase):
    def test_first_matching_rule_wins(self):
        # schema_compare.rs is matched before the wider gogosql-ui/src/admin/* rule.
        self.assertEqual(select("crates/gogosql-ui/src/admin/schema_compare.rs"),
                         {e: {"schema_compare"} for e in it_areas.ENGINES})
        self.assertEqual(select("crates/gogosql-ui/src/admin/jobs.rs"),
                         {e: {"admin"} for e in it_areas.ENGINES})

    def test_shared_file_selects_everything(self):
        self.assertEqual(select("Cargo.lock"), {e: set(it_areas.EVERY_AREA) for e in it_areas.ENGINES})

    def test_engine_named_file_selects_only_that_engine(self):
        self.assertEqual(select("crates/gogosql-data/src/debugger/jdwp.rs"),
                         {e: {"debugger"} for e in it_areas.ENGINES})
        # A rule matching a file whose stem names an engine: that engine only.
        rules = list(it_areas.RULES)
        try:
            it_areas.RULES.insert(0, ("crates/example/*", ["cursor"]))
            self.assertEqual(select("crates/example/mariadb.rs"), {"mysql": {"cursor"}})
        finally:
            it_areas.RULES[:] = rules

    def test_engine_test_file_selects_all_of_its_engine(self):
        self.assertEqual(select("crates/gogosql-it/tests/mysql.rs"), {"mysql": set(it_areas.EVERY_AREA)})

    def test_shared_test_file_selects_its_engines_and_areas(self):
        self.assertEqual(select("crates/gogosql-it/tests/prerequisites.rs"),
                         {"postgres": {"connect"}, "oracle": {"connect"}})

    def test_unmapped_file_selects_nothing(self):
        self.assertEqual(select("docs/features/mcp-server.md", "crates/gogosql-ui/src/theme.rs"), {})

    def test_windows_separators(self):
        self.assertEqual(select("crates\\providers\\oracle\\src\\plan.rs"), {"oracle": {"plan"}})


class TestNames(unittest.TestCase):
    def test_area_of(self):
        self.assertEqual(it_areas.area_of("cursor_load_more"), "cursor")
        self.assertEqual(it_areas.area_of("routine_debugger_session"), "debugger")
        self.assertEqual(it_areas.area_of("prerequisite_oracle_x"), "connect")
        self.assertIsNone(it_areas.area_of("something_else"))

    def test_tests_for_keeps_unmapped_tests(self):
        names = ["cursor_load_more", "metadata_tree", "odd_one"]
        self.assertEqual(it_areas.tests_for(names, {"cursor"}), ["cursor_load_more", "odd_one"])

    def test_every_live_test_has_an_area_and_an_engine(self):
        known = set(it_areas.ALL_ENGINES) | set(it_areas.SHARED_TEST_FILES)
        for path in sorted(TESTS.glob("*.rs")):
            names = it_areas.test_names(path)
            if not names or path.stem in it_areas.CROSS_ENGINE_TEST_FILES:
                continue
            self.assertIn(path.stem, known, f"{path.name} has live tests no engine runs")
            prefixes = tuple(it_areas.SHARED_TEST_FILES.get(path.stem, {}).values()) or ("",)
            for name in names:
                self.assertIsNotNone(it_areas.area_of(name), f"{path.name}: {name} has no area")
                self.assertTrue(name.startswith(prefixes), f"{path.name}: {name} names no engine")

    def test_every_cross_engine_test_names_its_servers_and_area(self):
        for stem in it_areas.CROSS_ENGINE_TEST_FILES:
            names = it_areas.test_names(TESTS / f"{stem}.rs")
            self.assertTrue(names, f"{stem}.rs has no live tests")
            for name in names:
                self.assertIsNotNone(it_areas.area_of(name), f"{stem}.rs: {name} has no area")
                self.assertTrue(it_areas.cross_engines(name), f"{stem}.rs: {name} names no server")

    def test_cross_engines_read_from_the_name(self):
        self.assertEqual(it_areas.cross_engines("transfer_oracle_to_postgres_types"),
                         ["oracle", "postgres"])
        self.assertEqual(it_areas.cross_engines("transfer_postgres_to_sqlite"), ["postgres"])
        self.assertEqual(it_areas.cross_engines("transfer_sqlite_to_duckdb"), [])
        self.assertIsNone(it_areas.cross_engines("export_import_roundtrip"))

    def test_cross_engine_tests_need_all_their_servers_and_the_area(self):
        groups = it_areas.cross_engine_tests("transfer_engines", ["postgres"], None)
        self.assertIn(("postgres",), groups)
        self.assertNotIn(("oracle", "postgres"), groups)
        both = it_areas.cross_engine_tests("transfer_engines", ["oracle", "postgres"],
                                           {"oracle": {"transfer"}, "postgres": {"cursor"}})
        self.assertIn(("oracle", "postgres"), both)
        none = it_areas.cross_engine_tests("transfer_engines", ["oracle", "postgres"],
                                           {"oracle": {"cursor"}, "postgres": {"cursor"}})
        self.assertEqual(none, {})

    def test_cross_engine_file_selects_transfer(self):
        self.assertEqual(select("crates/gogosql-it/tests/transfer_engines.rs"),
                         {e: {"transfer"} for e in it_areas.ENGINES})

    def test_every_live_interface_test_has_its_area_and_an_engine(self):
        prefixes = tuple(it_areas.UI_ENGINE_PREFIX.values())
        for stem, area in it_areas.UI_TEST_FILES.items():
            names = it_areas.test_names(it_areas.ui_test_file(stem))
            self.assertTrue(names, f"{stem}.rs has no live test")
            for name in names:
                self.assertEqual(it_areas.area_of(name), area, f"{stem}.rs: {name}")
                self.assertTrue(name.startswith(prefixes), f"{stem}.rs: {name} names no engine")
        # Interface test files with live tests are all registered.
        for path in sorted(it_areas.ui_test_file("x").parent.glob("it_*.rs")):
            if it_areas.test_names(path):
                self.assertIn(path.stem, it_areas.UI_TEST_FILES, path.name)

    def test_ui_tests_by_engine_and_area(self):
        self.assertEqual(it_areas.ui_tests("mysql", {"data_compare"}),
                         {"it_data_compare": ["mysql_data_compare_apply_recompare"]})
        self.assertEqual(set(it_areas.ui_tests("mssql", None)),
                         {"it_schema_compare", "it_data_compare", "it_object_editor"})
        self.assertEqual(it_areas.ui_tests("postgres", {"cursor"}), {})


class DataCompareRules(unittest.TestCase):
    def test_data_compare_files_select_their_area(self):
        for path in ("crates/gogosql-ui/src/admin/data_compare.rs",
                     "crates/gogosql-ui/src/admin/data_compare/sorted_rows.rs",
                     "crates/gogosql-ui/tests/it_data_compare.rs"):
            self.assertEqual(select(path), {e: {"data_compare"} for e in it_areas.ENGINES}, path)
        self.assertEqual(it_areas.area_of("oracle_data_compare_apply_recompare"), "data_compare")
        self.assertEqual(it_areas.area_of("postgres_schema_compare_apply_recompare"),
                         "schema_compare")


class EveryServerFileIsMapped(unittest.TestCase):
    """Every source file of a crate that talks to a server selects some live test, or is listed in
    `it_areas.SERVER_NEUTRAL`; a new file cannot silently fall out of `--changed`."""

    SERVER_CRATES = ["gogosql-data", "gogosql-sql", "gogosql-providers", "gogosql-tunnel",
                     "gogosql-transfer", "vendor/mysql", "vendor/tiberius"]

    def test_every_source_file_is_mapped_or_listed_as_neutral(self):
        neutral = set(it_areas.SERVER_NEUTRAL)
        unmapped = []
        for crate in self.SERVER_CRATES:
            src = ROOT / "crates" / crate / "src"
            self.assertTrue(src.is_dir(), src)
            for path in sorted(src.rglob("*.rs")):
                rel = path.relative_to(ROOT).as_posix()
                if rel not in neutral and not select(rel):
                    unmapped.append(rel)
        self.assertEqual(unmapped, [], "map these in it_areas.RULES or list them in SERVER_NEUTRAL")

    def test_neutral_files_exist_and_select_nothing(self):
        for rel in it_areas.SERVER_NEUTRAL:
            self.assertTrue((ROOT / rel).is_file(), rel)
            self.assertEqual(select(rel), {}, rel)

    def test_vendored_drivers_select_their_engines(self):
        self.assertEqual(set(select("crates/vendor/mysql/src/io/mod.rs")), {"mysql", "mariadb"})
        self.assertEqual(set(select("crates/vendor/tiberius/src/lib.rs")), {"mssql"})
        self.assertEqual(
            set(select("crates/vendor/postgres/src/client.rs")), {"postgres", "postgres96"}
        )
        self.assertEqual(select("crates/vendor/egui_dock/src/lib.rs"), {})

    def test_mcp_callee_reader_and_registry_are_mapped(self):
        self.assertIn("mcp", select("crates/gogosql-sql/src/callee.rs")["postgres"])
        self.assertEqual(select("crates/gogosql-providers/src/lib.rs")["mysql"],
                         set(it_areas.EVERY_AREA))


if __name__ == "__main__":
    unittest.main()

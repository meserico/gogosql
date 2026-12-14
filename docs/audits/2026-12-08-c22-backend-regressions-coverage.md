# Audit: Transfer, plugins and localization: regressions, coverage pass (cycle 22)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Cycle 22 — regression pass (backend 2): diff 5d21f50..3b78704

Scope reviewed: gogosql-data/src/testing.rs (FakeCatalog children/detail), gogosql-abstractions/src/transfer.rs,
gogosql-transfer catalogue.rs, errors.rs, format.rs, text.rs, formats/{csv,excel,fixed_width,html,sheet_stream}.rs,
gogosql-plugins errors.rs, manifest.rs, store.rs, ui.rs. Also: locale key sets, Detail_Columns order.

Checks that passed:
- The five locale files have the same 2771 keys; new keys (Error_JsonRecordNotObject, Error_Script*, Error_Plugin*) present in all five.
- `Detail_Columns` starts with `Detail_Column`, `Detail_Type` in information_schema.rs (MySQL/MariaDB/DuckDB), ODBC, Oracle, SQL Server, PostgreSQL, SQLite; completion's `relation_columns` (name, then type) matches all of them.
- `invalid_operation` fully removed (no remaining callers); `sort_by_cached_key` in catalogue.rs keeps the same ordering; HTML NULL cell via `NULL_DISPLAY` is equivalent; new TRF codes 0034–0037 are unique.
- Manifest validation: empty extension / blank titles now refused, with tests.

## Summary: 0 alta, 0 media, 2 bassa

### [BASSA] `PluginError::SaveFailed` is never constructed; store save failures surface as generic `Io`
`crates/gogosql-plugins/src/errors.rs:68,182`, `crates/gogosql-plugins/src/store.rs` (`register`, `remove`: `self.save().map_err(PluginError::from)`).
`PluginStore::save` returns `std::io::Result`, and every caller maps it with `From<io::Error>` -> `PluginError::Io`
(GGS-PLG-0050, "Error_PluginIo" with the raw OS text). The dedicated `SaveFailed` variant (GGS-PLG-0051,
`Plugins_SaveFailed`) is only built in the unit test: dead code. Scenario: plugins.json is read-only; disabling the old
build during reinstall fails and the user sees the generic I/O message instead of "The plugin choices could not be saved."
Fix: map `self.save()` failures to `PluginError::SaveFailed(e.to_string())` (e.g. a `fn save_coded(&self) -> Result<(), PluginError>`
used by `register`/`remove`), or delete the variant and its code if Io is intended.

### [BASSA] `DuplicateId` doc claims it covers settings; duplicate setting ids are reported as `InvalidSetting`
`crates/gogosql-plugins/src/errors.rs:27` vs `crates/gogosql-plugins/src/manifest.rs:203`.
The variant doc says "Two commands, formats or settings share an id", but a repeated setting id is folded into the
`bad` test and returned as `InvalidSetting`. Fix: either return `DuplicateId(setting.id)` for the repeat check
(clearer message) or correct the doc comment.

Not covered (context): none left in the assigned list.

## Resolution

Both fixed: a failed plugin state save is reported as SaveFailed (GGS-PLG-0051); repeated setting ids return DuplicateId.

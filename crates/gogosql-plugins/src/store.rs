//! Installed plugins on disk: `<dir>/<id>.wasm` and `<dir>/plugins.json` with the state the
//! user chose (enabled, and the connections the plugin may query).

use crate::errors::PluginError;
use crate::manifest::{MANIFEST_SECTION, Manifest, custom_section};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginState {
    pub id: String,
    pub enabled: bool,
    /// Ids of the saved connections the user allowed this plugin to query.
    pub query_consents: Vec<String>,
    /// Connections the user refused (not asked again until revoked in the manager).
    pub query_refusals: Vec<String>,
    /// The largest file one export of this plugin may write, in MiB; 0 for no limit. (Each
    /// call into the plugin is still capped by `Limits::output`.)
    pub export_limit_mib: u64,
    /// The fingerprint ([`fingerprint`]) of the module and manifest the user enabled and gave
    /// consents to. A module whose fingerprint differs is a new plugin to the store: it loads
    /// disabled, with no consents, whatever permissions it asks for.
    pub module_hash: String,
}

impl PluginState {
    /// The state a plugin starts from: disabled, no consents, bound to `hash`.
    fn fresh(id: &str, hash: &str) -> Self {
        Self {
            id: id.to_string(),
            module_hash: hash.to_string(),
            ..Default::default()
        }
    }

    /// The one rule for a stored state meeting a module: kept when it was given to this very
    /// module and manifest, otherwise replaced by a fresh one (disabled, no consents), so an
    /// upgraded or swapped module never runs on the consents of another.
    fn for_module(stored: Option<&PluginState>, id: &str, hash: &str) -> Self {
        match stored {
            Some(state) if state.module_hash == hash => state.clone(),
            // The size limit is a setting, not a consent: it carries over.
            Some(state) => Self {
                export_limit_mib: state.export_limit_mib,
                ..Self::fresh(id, hash)
            },
            None => Self::fresh(id, hash),
        }
    }

    /// The export size limit in bytes, `None` for none.
    pub fn export_limit(&self) -> Option<u64> {
        (self.export_limit_mib > 0).then(|| self.export_limit_mib.saturating_mul(1024 * 1024))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct StateFile {
    plugins: Vec<PluginState>,
}

/// **Memento** (GoF) of the store's state file: every plugin's state at one moment, written
/// by [`StateSnapshot::write`] wherever the caller likes (a background writer).
#[derive(Debug, Clone)]
pub struct StateSnapshot {
    dir: PathBuf,
    path: PathBuf,
    file: StateFile,
}

impl StateSnapshot {
    pub fn write(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        // Atomic: a crash mid-write must not leave invalid JSON, which would read back as every
        // plugin disabled and every consent lost.
        gogosql_persistence::write_atomic(
            &self.path,
            &serde_json::to_vec_pretty(&self.file).unwrap_or_default(),
        )
    }
}

/// One installed plugin.
#[derive(Debug, Clone)]
pub struct Installed {
    pub manifest: Manifest,
    pub state: PluginState,
    pub path: PathBuf,
}

/// A module copied into the plugin folder under a staged name, not yet in the store: it is
/// swapped in by [`PluginStore::register`].
#[derive(Debug, Clone)]
pub struct PreparedInstall {
    pub manifest: Manifest,
    /// Where the module goes.
    pub target: PathBuf,
    /// The staged copies of the module and its manifest.
    staged_module: PathBuf,
    staged_manifest: PathBuf,
    /// The fingerprint of the new build.
    hash: String,
}

#[derive(Debug, Clone, Default)]
pub struct PluginStore {
    dir: PathBuf,
    pub plugins: Vec<Installed>,
    /// Plugins that failed to load, with the reason.
    pub broken: Vec<(String, PluginError)>,
    /// Stored states no loaded module claimed (a module that failed to load, or whose files are
    /// briefly missing): written back unchanged by [`Self::snapshot`], so saving another
    /// plugin's state never drops their consents and limits. Removing or reinstalling the
    /// plugin by id discards its entry.
    orphans: Vec<PluginState>,
}

/// The name (without `.json`) of the store's state file; no plugin may take it as its id.
pub const STATE_STEM: &str = "plugins";

/// The extension of a module or manifest copied into the folder but not yet swapped in.
const STAGED_EXTENSION: &str = "staged";

/// What identifies a plugin build: SHA-256 over the module's bytes and its manifest (which may
/// come from a file beside the module, so a hand-edited manifest is a different build too).
pub fn fingerprint(wasm: &[u8], manifest: &Manifest) -> String {
    let mut hasher = Sha256::new();
    hasher.update(wasm);
    hasher.update(serde_json::to_vec(manifest).unwrap_or_default());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether two plugin ids name the same plugin. Ids are compared ignoring case: the module is
/// stored as `<id>.wasm`, and on a file system that ignores case `Foo` and `foo` are one file,
/// so two such ids would share a module and one would run under the other's consents.
pub fn same_id(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Reads the module of an installed plugin for a run, refusing it when its bytes are not the
/// build the store recorded (`hash`, its [`fingerprint`] with `manifest`): a file replaced on
/// disk after the store was read must not run under the consents given to another build.
pub fn read_verified(path: &Path, manifest: &Manifest, hash: &str) -> Result<Vec<u8>, PluginError> {
    let wasm =
        std::fs::read(path).map_err(|e| PluginError::Io(format!("{}: {e}", path.display())))?;
    if fingerprint(&wasm, manifest) != hash {
        return Err(PluginError::ModuleChanged(manifest.id.clone()));
    }
    Ok(wasm)
}

/// The manifest of a module: its custom section, else a `.json` file beside it
/// (`plugin.wasm` + `plugin.json`).
pub fn read_manifest(wasm: &[u8], path: Option<&Path>) -> Result<Manifest, PluginError> {
    if let Some(bytes) = custom_section(wasm, MANIFEST_SECTION) {
        return Manifest::parse(&String::from_utf8_lossy(bytes));
    }
    if let Some(side) = path.map(|p| p.with_extension("json"))
        && let Ok(text) = std::fs::read_to_string(&side)
    {
        return Manifest::parse(&text);
    }
    Err(PluginError::ManifestMissing)
}

impl PluginStore {
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let mut store = Self {
            dir: dir.into(),
            ..Default::default()
        };
        store.reload();
        store
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn state_path(&self) -> PathBuf {
        self.dir.join(format!("{STATE_STEM}.json"))
    }

    pub fn reload(&mut self) {
        self.plugins.clear();
        self.broken.clear();
        self.orphans.clear();
        let states: StateFile = std::fs::read_to_string(self.state_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            self.orphans = states.plugins;
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "wasm"))
            .collect();
        paths.sort();
        for path in paths {
            let loaded = std::fs::read(&path)
                .map_err(PluginError::from)
                .and_then(|wasm| {
                    read_manifest(&wasm, Some(&path)).map(|m| {
                        let hash = fingerprint(&wasm, &m);
                        (m, hash)
                    })
                });
            match loaded {
                // Two modules with one id would give duplicate menu entries and commands; the
                // first (in file-name order) is kept, the other is listed as broken.
                Ok((manifest, _))
                    if self
                        .plugins
                        .iter()
                        .any(|p| same_id(&p.manifest.id, &manifest.id)) =>
                {
                    let first = self
                        .plugins
                        .iter()
                        .find(|p| same_id(&p.manifest.id, &manifest.id))
                        .map(|p| {
                            p.path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned()
                        })
                        .unwrap_or_default();
                    self.broken.push((
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into(),
                        PluginError::IdTaken {
                            id: manifest.id.clone(),
                            kept: first,
                        },
                    ));
                }
                Ok((manifest, hash)) => {
                    let stored = states.plugins.iter().find(|s| same_id(&s.id, &manifest.id));
                    let state = PluginState::for_module(stored, &manifest.id, &hash);
                    self.plugins.push(Installed {
                        manifest,
                        state,
                        path,
                    });
                }
                Err(e) => self.broken.push((
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into(),
                    e,
                )),
            }
        }
        self.orphans = states
            .plugins
            .into_iter()
            .filter(|s| !self.plugins.iter().any(|p| same_id(&p.manifest.id, &s.id)))
            .collect();
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.snapshot().write()
    }

    /// [`Self::save`] for the store's own operations: a failure is the coded
    /// [`PluginError::SaveFailed`], not a bare I/O error.
    fn save_state(&self) -> Result<(), PluginError> {
        self.save()
            .map_err(|e| PluginError::SaveFailed(e.to_string()))
    }

    /// The user's choices as they are now, to be written later (off the interface thread).
    pub fn snapshot(&self) -> StateSnapshot {
        StateSnapshot {
            dir: self.dir.clone(),
            path: self.state_path(),
            file: StateFile {
                plugins: self
                    .plugins
                    .iter()
                    .map(|p| &p.state)
                    .chain(&self.orphans)
                    .cloned()
                    .collect(),
            },
        }
    }

    /// Installs (or replaces) a module, validated first; it starts disabled so the user reviews
    /// its permissions before it runs. A different build of an installed plugin is a new
    /// plugin: its consents are asked again.
    pub fn install(&mut self, source: &Path) -> Result<Manifest, PluginError> {
        let prepared = Self::prepare_install(&self.dir, source)?;
        self.register(prepared)
    }

    /// The file work of an install (read, validate, copy beside its manifest under staged
    /// names), done without the store so it can run off the interface thread;
    /// [`Self::register`] swaps the copies in.
    pub fn prepare_install(dir: &Path, source: &Path) -> Result<PreparedInstall, PluginError> {
        let wasm = std::fs::read(source).map_err(PluginError::from)?;
        let manifest = read_manifest(&wasm, Some(source))?;
        crate::host::validate(&wasm, &manifest)?;
        std::fs::create_dir_all(dir).map_err(PluginError::from)?;
        let target = dir.join(format!("{}.wasm", manifest.id));
        let staged_module = dir.join(format!("{}.wasm.{STAGED_EXTENSION}", manifest.id));
        let staged_manifest = dir.join(format!("{}.json.{STAGED_EXTENSION}", manifest.id));
        // The manifest is written beside the copy too, so a sidecar manifest survives.
        gogosql_persistence::write_atomic(&staged_module, &wasm).map_err(PluginError::from)?;
        gogosql_persistence::write_atomic(
            &staged_manifest,
            &serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
        )
        .map_err(PluginError::from)?;
        let hash = fingerprint(&wasm, &manifest);
        Ok(PreparedInstall {
            manifest,
            target,
            staged_module,
            staged_manifest,
            hash,
        })
    }

    /// Swaps a prepared module in. The plugin is disabled and the store saved **before** any
    /// file is replaced, then each file is renamed into place (an atomic replace): whatever
    /// moment the app stops at, the next start finds either the old build with its state or a
    /// build whose fingerprint does not match the saved one, which loads disabled without
    /// consents.
    pub fn register(&mut self, prepared: PreparedInstall) -> Result<Manifest, PluginError> {
        let PreparedInstall {
            manifest,
            target,
            staged_module,
            staged_manifest,
            hash,
        } = prepared;
        let previous = self.get(&manifest.id).cloned();
        // Disabled first, and saved, while the old files are still in place.
        if let Some(old) = self.get_mut(&manifest.id) {
            old.state.enabled = false;
            self.save_state()?;
        }
        let mut state =
            PluginState::for_module(previous.as_ref().map(|p| &p.state), &manifest.id, &hash);
        state.enabled = false;
        // The new state goes to disk before the new files: it names the new fingerprint, which
        // the old module does not have.
        self.plugins
            .retain(|p| !same_id(&p.manifest.id, &manifest.id));
        self.orphans.retain(|s| !same_id(&s.id, &manifest.id));
        self.plugins.push(Installed {
            manifest: manifest.clone(),
            state,
            path: target.clone(),
        });
        self.save_state()?;
        // A previous copy of the same plugin under another file name (dropped in by hand, or
        // `Foo.wasm` for `foo`) would otherwise be loaded first at the next start and the new
        // one listed as broken. It goes before the rename: on a file system that ignores case it
        // may be the very file the new module takes, and removing it afterwards would remove
        // the new module.
        if let Some(old) = previous
            && old.path != target
        {
            let _ = std::fs::remove_file(&old.path);
            let _ = std::fs::remove_file(old.path.with_extension("json"));
        }
        std::fs::rename(&staged_manifest, target.with_extension("json"))
            .map_err(PluginError::from)?;
        std::fs::rename(&staged_module, &target).map_err(PluginError::from)?;
        Ok(manifest)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), PluginError> {
        if let Some(p) = self.get(id) {
            let _ = std::fs::remove_file(&p.path);
            let _ = std::fs::remove_file(p.path.with_extension("json"));
        }
        self.plugins.retain(|p| !same_id(&p.manifest.id, id));
        self.orphans.retain(|s| !same_id(&s.id, id));
        self.save_state()
    }

    pub fn get(&self, id: &str) -> Option<&Installed> {
        self.plugins.iter().find(|p| same_id(&p.manifest.id, id))
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Installed> {
        self.plugins
            .iter_mut()
            .find(|p| same_id(&p.manifest.id, id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODULE: &str = r#"(module (memory (export "memory") 1)
        (func (export "gogosql_alloc") (param i32) (result i32) (i32.const 0))
        (func (export "gogosql_command") (param i32 i32) (result i32) (i32.const 0)))"#;

    #[test]
    fn plugins_install_disabled_with_a_sidecar_manifest_and_are_removed() {
        let src = tempfile::tempdir().unwrap();
        let wasm = src.path().join("hello.wasm");
        std::fs::write(&wasm, wat::parse_str(MODULE).unwrap()).unwrap();
        std::fs::write(
            src.path().join("hello.json"),
            r#"{"id":"demo.hello","name":"Hello","permissions":["commands"],"commands":[{"id":"hi","title":"Hi"}]}"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open(dir.path());
        assert!(store.plugins.is_empty());
        store.install(&wasm).unwrap();
        store.get_mut("demo.hello").unwrap().state.enabled = true;
        store
            .get_mut("demo.hello")
            .unwrap()
            .state
            .query_consents
            .push("c1".into());
        store.save().unwrap();
        let again = PluginStore::open(dir.path());
        let p = again.get("demo.hello").unwrap();
        assert!(p.state.enabled && p.state.query_consents == ["c1"]);
        // Reinstalling asks to be enabled again.
        let mut store = again;
        store.install(&wasm).unwrap();
        assert!(!store.get("demo.hello").unwrap().state.enabled);
        store.remove("demo.hello").unwrap();
        assert!(PluginStore::open(dir.path()).plugins.is_empty());
    }

    const OTHER: &str = r#"(module (memory (export "memory") 1)
        (func (export "gogosql_alloc") (param i32) (result i32) (i32.const 8))
        (func (export "gogosql_command") (param i32 i32) (result i32) (i32.const 0)))"#;

    #[test]
    fn a_different_build_loads_disabled_without_its_consents() {
        let manifest = r#"{"id":"demo.swap","name":"Swap","permissions":["commands","query"],"commands":[{"id":"hi","title":"Hi"}]}"#;
        let src = tempfile::tempdir().unwrap();
        let wasm = src.path().join("swap.wasm");
        std::fs::write(&wasm, wat::parse_str(MODULE).unwrap()).unwrap();
        std::fs::write(src.path().join("swap.json"), manifest).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open(dir.path());
        store.install(&wasm).unwrap();
        let state = &mut store.get_mut("demo.swap").unwrap().state;
        state.enabled = true;
        state.query_consents.push("c1".into());
        store.save().unwrap();
        assert!(
            PluginStore::open(dir.path())
                .get("demo.swap")
                .unwrap()
                .state
                .enabled
        );
        // Another module dropped over the installed one by hand: a new plugin to the store.
        std::fs::write(
            dir.path().join("demo.swap.wasm"),
            wat::parse_str(OTHER).unwrap(),
        )
        .unwrap();
        let again = PluginStore::open(dir.path());
        let p = again.get("demo.swap").unwrap();
        assert!(!p.state.enabled && p.state.query_consents.is_empty());
        // So is a hand-edited manifest beside the same module.
        std::fs::write(
            dir.path().join("demo.swap.wasm"),
            wat::parse_str(MODULE).unwrap(),
        )
        .unwrap();
        let mut store = PluginStore::open(dir.path());
        let state = &mut store.get_mut("demo.swap").unwrap().state;
        state.enabled = true;
        state.query_consents.push("c1".into());
        store.save().unwrap();
        std::fs::write(
            dir.path().join("demo.swap.json"),
            manifest.replace("Swap", "Swapped"),
        )
        .unwrap();
        assert!(
            !PluginStore::open(dir.path())
                .get("demo.swap")
                .unwrap()
                .state
                .enabled
        );
    }

    #[test]
    fn an_upgrade_is_disabled_before_its_files_are_swapped_in() {
        let manifest = r#"{"id":"demo.up","name":"Up","permissions":["commands"],"commands":[{"id":"hi","title":"Hi"}]}"#;
        let src = tempfile::tempdir().unwrap();
        let wasm = src.path().join("up.wasm");
        std::fs::write(&wasm, wat::parse_str(MODULE).unwrap()).unwrap();
        std::fs::write(src.path().join("up.json"), manifest).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open(dir.path());
        store.install(&wasm).unwrap();
        store.get_mut("demo.up").unwrap().state.enabled = true;
        store.save().unwrap();
        // The new build is staged: nothing the app loads has changed yet.
        std::fs::write(&wasm, wat::parse_str(OTHER).unwrap()).unwrap();
        let prepared = PluginStore::prepare_install(dir.path(), &wasm).unwrap();
        assert!(
            PluginStore::open(dir.path())
                .get("demo.up")
                .unwrap()
                .state
                .enabled
        );
        store.register(prepared).unwrap();
        let after = PluginStore::open(dir.path());
        let p = after.get("demo.up").unwrap();
        assert!(!p.state.enabled);
        assert_eq!(
            p.state.module_hash,
            fingerprint(&std::fs::read(&p.path).unwrap(), &p.manifest)
        );
        let staged = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == STAGED_EXTENSION));
        assert!(!staged);
    }

    #[test]
    fn a_module_without_a_manifest_is_refused() {
        let src = tempfile::tempdir().unwrap();
        let wasm = src.path().join("bare.wasm");
        std::fs::write(&wasm, wat::parse_str(MODULE).unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            PluginStore::open(dir.path()).install(&wasm).unwrap_err(),
            crate::PluginError::ManifestMissing
        );
    }

    #[test]
    fn a_second_module_with_the_same_id_is_listed_as_broken() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = r#"{"id":"demo.twin","name":"Twin","permissions":["commands"],"commands":[{"id":"hi","title":"Hi"}]}"#;
        for name in ["a", "b"] {
            std::fs::write(
                dir.path().join(format!("{name}.wasm")),
                wat::parse_str(MODULE).unwrap(),
            )
            .unwrap();
            std::fs::write(dir.path().join(format!("{name}.json")), manifest).unwrap();
        }
        let store = PluginStore::open(dir.path());
        assert_eq!(store.plugins.len(), 1);
        assert!(store.plugins[0].path.ends_with("a.wasm"));
        assert_eq!(store.broken.len(), 1);
        assert_eq!(store.broken[0].0, "b.wasm");
        assert!(
            store.broken[0].1.to_string().contains("demo.twin"),
            "{:?}",
            store.broken
        );
    }

    #[test]
    fn the_state_of_a_module_that_fails_to_load_survives_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let wasm = wat::parse_str(MODULE).unwrap();
        for id in ["demo.a", "demo.b"] {
            std::fs::write(dir.path().join(format!("{id}.wasm")), &wasm).unwrap();
            std::fs::write(
                dir.path().join(format!("{id}.json")),
                format!(r#"{{"id":"{id}","name":"N","permissions":["commands"],"commands":[{{"id":"hi","title":"Hi"}}]}}"#),
            )
            .unwrap();
        }
        let mut store = PluginStore::open(dir.path());
        for id in ["demo.a", "demo.b"] {
            let state = &mut store.get_mut(id).unwrap().state;
            state.enabled = true;
            state.query_consents.push("c1".into());
            state.export_limit_mib = 7;
        }
        store.save().unwrap();
        // The sidecar manifest of b is briefly unreadable: b is broken, a's state is saved.
        let side = dir.path().join("demo.b.json");
        let text = std::fs::read(&side).unwrap();
        std::fs::remove_file(&side).unwrap();
        let mut store = PluginStore::open(dir.path());
        assert_eq!(store.broken.len(), 1);
        store.get_mut("demo.a").unwrap().state.enabled = false;
        store.save().unwrap();
        std::fs::write(&side, text).unwrap();
        let mut again = PluginStore::open(dir.path());
        let b = &again.get("demo.b").unwrap().state;
        assert!(b.enabled && b.query_consents == ["c1"] && b.export_limit_mib == 7);
        assert!(!again.get("demo.a").unwrap().state.enabled);
        // Removing a plugin drops its state, broken or not.
        std::fs::remove_file(dir.path().join("demo.b.json")).unwrap();
        again.reload();
        again.remove("demo.b").unwrap();
        assert!(
            again
                .snapshot()
                .file
                .plugins
                .iter()
                .all(|s| s.id != "demo.b")
        );
    }

    #[test]
    fn a_state_that_cannot_be_written_is_a_save_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open(dir.path());
        // A folder where the state file goes: the write cannot replace it.
        std::fs::create_dir(store.state_path()).unwrap();
        assert!(matches!(
            store.remove("demo.none"),
            Err(PluginError::SaveFailed(_))
        ));
    }

    #[test]
    fn saving_the_state_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        PluginStore::open(dir.path()).save().unwrap();
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["plugins.json"]);
    }

    #[test]
    fn reinstalling_replaces_a_copy_under_another_name() {
        let manifest = r#"{"id":"demo.moved","name":"Moved","permissions":["commands"],"commands":[{"id":"hi","title":"Hi"}]}"#;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.wasm"), wat::parse_str(MODULE).unwrap()).unwrap();
        std::fs::write(dir.path().join("a.json"), manifest).unwrap();
        let src = tempfile::tempdir().unwrap();
        let wasm = src.path().join("moved.wasm");
        std::fs::write(&wasm, wat::parse_str(MODULE).unwrap()).unwrap();
        std::fs::write(src.path().join("moved.json"), manifest).unwrap();
        let mut store = PluginStore::open(dir.path());
        assert!(store.get("demo.moved").unwrap().path.ends_with("a.wasm"));
        store.install(&wasm).unwrap();
        assert!(!dir.path().join("a.wasm").exists() && !dir.path().join("a.json").exists());
        let again = PluginStore::open(dir.path());
        assert!(again.broken.is_empty(), "{:?}", again.broken);
        assert!(
            again
                .get("demo.moved")
                .unwrap()
                .path
                .ends_with("demo.moved.wasm")
        );
    }

    /// A module beside its manifest in `dir`, as `<file>.wasm` + `<file>.json`.
    fn module(dir: &Path, file: &str, id: &str) -> PathBuf {
        let wasm = dir.join(format!("{file}.wasm"));
        std::fs::write(&wasm, wat::parse_str(MODULE).unwrap()).unwrap();
        std::fs::write(
            dir.join(format!("{file}.json")),
            format!(r#"{{"id":"{id}","name":"{file}","permissions":["commands"],"commands":[{{"id":"hi","title":"Hi"}}]}}"#),
        )
        .unwrap();
        wasm
    }

    #[test]
    fn ids_differing_only_in_case_are_one_plugin() {
        let src = tempfile::tempdir().unwrap();
        let upper = module(src.path(), "upper", "Demo");
        let lower = module(src.path(), "lower", "demo");
        let dir = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open(dir.path());
        store.install(&upper).unwrap();
        let first = store.get("Demo").unwrap();
        assert!(same_id(&first.manifest.id, "demo"));
        store.get_mut("demo").unwrap().state.enabled = true;
        store
            .get_mut("demo")
            .unwrap()
            .state
            .query_consents
            .push("c1".into());
        // The second id replaces the first, consents and all, and keeps its own module.
        store.install(&lower).unwrap();
        assert_eq!(store.plugins.len(), 1);
        let p = &store.plugins[0];
        assert_eq!(p.manifest.id, "demo");
        assert!(!p.state.enabled && p.state.query_consents.is_empty());
        assert!(p.path.exists(), "the new module is in place");
        let again = PluginStore::open(dir.path());
        assert_eq!(again.plugins.len(), 1, "{:?}", again.broken);
        assert!(again.broken.is_empty(), "{:?}", again.broken);
    }

    #[test]
    fn a_module_replaced_on_disk_is_not_run() {
        let src = tempfile::tempdir().unwrap();
        let wasm = module(src.path(), "m", "demo.m");
        let dir = tempfile::tempdir().unwrap();
        let mut store = PluginStore::open(dir.path());
        store.install(&wasm).unwrap();
        let p = store.get("demo.m").unwrap().clone();
        assert!(read_verified(&p.path, &p.manifest, &p.state.module_hash).is_ok());
        // Another build swapped in after the store was read.
        let mut other = std::fs::read(&p.path).unwrap();
        other.extend_from_slice(&[0, 4, 1, b'x', 0]);
        std::fs::write(&p.path, other).unwrap();
        let error = read_verified(&p.path, &p.manifest, &p.state.module_hash).unwrap_err();
        assert!(matches!(error, PluginError::ModuleChanged(ref id) if id == "demo.m"));
    }
}

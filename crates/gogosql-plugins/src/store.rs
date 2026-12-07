//! Installed plugins on disk: `<dir>/<id>.wasm` and `<dir>/plugins.json` with the state the
//! user chose (enabled, and the connections the plugin may query).

use crate::manifest::{MANIFEST_SECTION, Manifest, custom_section};
use serde::{Deserialize, Serialize};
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
}

impl PluginState {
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

/// One installed plugin.
#[derive(Debug, Clone)]
pub struct Installed {
    pub manifest: Manifest,
    pub state: PluginState,
    pub path: PathBuf,
}

/// A module copied into the plugin folder, not yet in the store.
#[derive(Debug, Clone)]
pub struct PreparedInstall {
    pub manifest: Manifest,
    /// The installed copy.
    pub target: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct PluginStore {
    dir: PathBuf,
    pub plugins: Vec<Installed>,
    /// Plugins that failed to load, with the reason.
    pub broken: Vec<(String, String)>,
}

/// The name (without `.json`) of the store's state file; no plugin may take it as its id.
pub const STATE_STEM: &str = "plugins";

/// The manifest of a module: its custom section, else a `.json` file beside it
/// (`plugin.wasm` + `plugin.json`).
pub fn read_manifest(wasm: &[u8], path: Option<&Path>) -> Result<Manifest, String> {
    if let Some(bytes) = custom_section(wasm, MANIFEST_SECTION) {
        return Manifest::parse(&String::from_utf8_lossy(bytes));
    }
    if let Some(side) = path.map(|p| p.with_extension("json"))
        && let Ok(text) = std::fs::read_to_string(&side)
    {
        return Manifest::parse(&text);
    }
    Err(format!(
        "no manifest: neither a '{MANIFEST_SECTION}' custom section nor a .json file beside the module"
    ))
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
        let states: StateFile = std::fs::read_to_string(self.state_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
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
                .map_err(|e| e.to_string())
                .and_then(|wasm| read_manifest(&wasm, Some(&path)));
            match loaded {
                // Two modules with one id would give duplicate menu entries and commands; the
                // first (in file-name order) is kept, the other is listed as broken.
                Ok(manifest) if self.plugins.iter().any(|p| p.manifest.id == manifest.id) => {
                    let first = self
                        .plugins
                        .iter()
                        .find(|p| p.manifest.id == manifest.id)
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
                        format!(
                            "the id '{}' is already used by {first}; this module is not loaded",
                            manifest.id
                        ),
                    ));
                }
                Ok(manifest) => {
                    let state = states
                        .plugins
                        .iter()
                        .find(|s| s.id == manifest.id)
                        .cloned()
                        .unwrap_or(PluginState {
                            id: manifest.id.clone(),
                            ..Default::default()
                        });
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
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let file = StateFile {
            plugins: self.plugins.iter().map(|p| p.state.clone()).collect(),
        };
        // Atomic: a crash mid-write must not leave invalid JSON, which would read back as every
        // plugin disabled and every consent lost.
        gogosql_persistence::write_atomic(
            &self.state_path(),
            &serde_json::to_vec_pretty(&file).unwrap_or_default(),
        )
    }

    /// Installs (or replaces) a module, validated first; it starts disabled so the user reviews
    /// its permissions before it runs. Consents of an earlier version are kept only when the
    /// new version asks for no more than the old one did.
    pub fn install(&mut self, source: &Path) -> Result<Manifest, String> {
        let prepared = Self::prepare_install(&self.dir, source)?;
        self.register(prepared)
    }

    /// The file work of an install (read, validate, copy beside its manifest), done without
    /// the store so it can run off the interface thread; [`Self::register`] finishes it.
    pub fn prepare_install(dir: &Path, source: &Path) -> Result<PreparedInstall, String> {
        let wasm = std::fs::read(source).map_err(|e| e.to_string())?;
        let manifest = read_manifest(&wasm, Some(source))?;
        crate::host::validate(&wasm, &manifest)?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let target = dir.join(format!("{}.wasm", manifest.id));
        // The manifest is written beside the copy too, so a sidecar manifest survives.
        gogosql_persistence::write_atomic(&target, &wasm).map_err(|e| e.to_string())?;
        gogosql_persistence::write_atomic(
            &target.with_extension("json"),
            &serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(PreparedInstall { manifest, target })
    }

    /// Adds a prepared module to the store (it starts disabled) and saves the store.
    pub fn register(&mut self, prepared: PreparedInstall) -> Result<Manifest, String> {
        let PreparedInstall { manifest, target } = prepared;
        let previous = self
            .plugins
            .iter()
            .find(|p| p.manifest.id == manifest.id)
            .cloned();
        let mut state = PluginState {
            id: manifest.id.clone(),
            ..Default::default()
        };
        if let Some(old) = previous
            && manifest
                .permissions
                .iter()
                .all(|p| old.manifest.permissions.contains(p))
        {
            state = old.state;
            state.enabled = false;
        }
        // A previous copy of the same plugin under another file name (dropped in by hand) would
        // otherwise be loaded first at the next start and the new one listed as broken.
        if let Some(old) = self.plugins.iter().find(|p| p.manifest.id == manifest.id)
            && old.path != target
        {
            let _ = std::fs::remove_file(&old.path);
            let _ = std::fs::remove_file(old.path.with_extension("json"));
        }
        self.plugins.retain(|p| p.manifest.id != manifest.id);
        self.plugins.push(Installed {
            manifest: manifest.clone(),
            state,
            path: target,
        });
        self.save().map_err(|e| e.to_string())?;
        Ok(manifest)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        if let Some(p) = self.plugins.iter().find(|p| p.manifest.id == id) {
            let _ = std::fs::remove_file(&p.path);
            let _ = std::fs::remove_file(p.path.with_extension("json"));
        }
        self.plugins.retain(|p| p.manifest.id != id);
        self.save().map_err(|e| e.to_string())
    }

    pub fn get(&self, id: &str) -> Option<&Installed> {
        self.plugins.iter().find(|p| p.manifest.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Installed> {
        self.plugins.iter_mut().find(|p| p.manifest.id == id)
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

    #[test]
    fn a_module_without_a_manifest_is_refused() {
        let src = tempfile::tempdir().unwrap();
        let wasm = src.path().join("bare.wasm");
        std::fs::write(&wasm, wat::parse_str(MODULE).unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(
            PluginStore::open(dir.path())
                .install(&wasm)
                .unwrap_err()
                .contains("no manifest")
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
            store.broken[0].1.contains("demo.twin"),
            "{:?}",
            store.broken
        );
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
}

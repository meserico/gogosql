//! User preferences in `settings.json`.

use std::sync::{Arc, Weak};

use gogosql_abstractions::{GgsResult, UserSettings};
use parking_lot::{Mutex, RwLock};

use crate::connections::strip_bom;
use crate::json::{JsonFile, to_camel_case};

pub const FILE_NAME: &str = "settings.json";

type Listener = Arc<dyn Fn(&UserSettings) + Send + Sync>;

#[derive(Default)]
struct Listeners {
    next_id: u64,
    list: Vec<(u64, Listener)>,
}

/// Loads and saves the preferences and tells subscribers when they change (**Observer**).
pub struct SettingsStore {
    /// Serialises the reads and writes (two saves close together, a quick double language
    /// switch, used to collide on the same temporary file), and never saves over a file that
    /// could not be read.
    file: JsonFile,
    current: RwLock<UserSettings>,
    /// Held for a whole [`Self::load`] or [`Self::save`], subscribers' calls included, and
    /// counting the changes: the changes are ordered, so the settings made current last are the
    /// ones written last and the ones subscribers hear last. Two saves at once never leave the
    /// file, [`Self::current`] and the subscribers disagreeing. A listener must therefore not
    /// load or save the settings itself.
    save_gate: Mutex<u64>,
    listeners: Arc<Mutex<Listeners>>,
}

impl SettingsStore {
    pub fn new(paths: &gogosql_core::AppPaths) -> Self {
        Self {
            file: JsonFile::new(paths.user_data_dir().join(FILE_NAME)),
            current: RwLock::new(UserSettings::default()),
            save_gate: Mutex::new(0),
            listeners: Arc::new(Mutex::new(Listeners::default())),
        }
    }

    /// Reads the file. Everything here is a preference, so a file that cannot be read leaves the
    /// defaults in place instead of stopping the application from starting; a damaged one is set
    /// aside, and one that could not be opened is not saved over (see [`JsonFile`]).
    pub fn load(&self) -> UserSettings {
        let mut sequence = self.save_gate.lock();
        let loaded = match self.file.read() {
            Some(bytes) => match serde_json::from_slice::<serde_json::Value>(strip_bom(&bytes))
                .and_then(|value| {
                    serde_json::from_value::<Option<UserSettings>>(to_camel_case(value, &[]))
                }) {
                Ok(settings) => settings.unwrap_or_default(),
                Err(error) => {
                    self.file.set_aside(&error);
                    UserSettings::default()
                }
            },
            None if !self.file.path().exists() => self.current(),
            None => UserSettings::default(),
        };
        *self.current.write() = loaded.clone();
        *sequence += 1;
        self.raise(&loaded);
        loaded
    }

    /// The settings last loaded or saved.
    pub fn current(&self) -> UserSettings {
        self.current.read().clone()
    }

    /// Reads the current settings in place, without copying them (one flag on a hot path).
    pub fn with_current<R>(&self, read: impl FnOnce(&UserSettings) -> R) -> R {
        read(&self.current.read())
    }

    /// Makes `settings` current and writes them. The new settings are current even when the
    /// write fails; subscribers hear only of a save that landed.
    pub fn save(&self, settings: UserSettings) -> GgsResult<()> {
        let mut sequence = self.save_gate.lock();
        *self.current.write() = settings.clone();
        *sequence += 1;
        self.file.save_pascal(&settings, &[])?;
        // Still under the gate: a later save cannot be heard before this one.
        self.raise(&settings);
        Ok(())
    }

    /// Calls `listener` after every load and save until the returned guard is dropped.
    #[must_use = "dropping the subscription unsubscribes immediately"]
    pub fn subscribe(
        &self,
        listener: impl Fn(&UserSettings) + Send + Sync + 'static,
    ) -> SettingsSubscription {
        let mut listeners = self.listeners.lock();
        listeners.next_id += 1;
        let id = listeners.next_id;
        listeners.list.push((id, Arc::new(listener)));
        SettingsSubscription {
            listeners: Arc::downgrade(&self.listeners),
            id,
        }
    }

    fn raise(&self, settings: &UserSettings) {
        let listeners: Vec<Listener> = self
            .listeners
            .lock()
            .list
            .iter()
            .map(|(_, l)| l.clone())
            .collect();
        for listener in listeners {
            listener(settings);
        }
    }
}

/// Keeps a settings subscription alive; dropping it unsubscribes.
pub struct SettingsSubscription {
    listeners: Weak<Mutex<Listeners>>,
    id: u64,
}

impl Drop for SettingsSubscription {
    fn drop(&mut self) {
        if let Some(listeners) = self.listeners.upgrade() {
            listeners.lock().list.retain(|(id, _)| *id != self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_core::AppPaths;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_damaged_file_is_set_aside_before_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        std::fs::write(dir.path().join(FILE_NAME), b"{ not json").unwrap();
        let store = SettingsStore::new(&paths);
        store.load();
        store.save(UserSettings::default()).unwrap();
        let aside = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".unreadable-"))
            .count();
        assert_eq!(aside, 1);
    }

    #[test]
    fn saves_close_together_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        let store = Arc::new(SettingsStore::new(&paths));
        let threads: Vec<_> = (0..20)
            .map(|index| {
                let store = store.clone();
                std::thread::spawn(move || {
                    store
                        .save(UserSettings {
                            editor_font_size: 10.0 + index as f32,
                            ..UserSettings::default()
                        })
                        .unwrap()
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        store
            .save(UserSettings {
                editor_font_size: 29.0,
                ..UserSettings::default()
            })
            .unwrap();
        let reread = SettingsStore::new(&paths);
        assert_eq!(reread.load().editor_font_size, 29.0);
    }

    /// Audit cycle 17: with saves racing, the last value subscribers hear is the one current
    /// and on disk.
    #[test]
    fn subscribers_hear_the_last_save_last() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::new(&AppPaths::with_user_data_dir(
            dir.path(),
        )));
        let heard = Arc::new(Mutex::new(0.0f32));
        let h = heard.clone();
        let _subscription = store.subscribe(move |s| *h.lock() = s.editor_font_size);
        let threads: Vec<_> = (0..16)
            .map(|index| {
                let store = store.clone();
                std::thread::spawn(move || {
                    store
                        .save(UserSettings {
                            editor_font_size: 10.0 + index as f32,
                            ..UserSettings::default()
                        })
                        .unwrap()
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let current = store.current().editor_font_size;
        assert_eq!(*heard.lock(), current);
        let reread = SettingsStore::new(&AppPaths::with_user_data_dir(dir.path()));
        assert_eq!(reread.load().editor_font_size, current);
    }

    #[test]
    fn the_file_uses_the_0_1_names_and_a_0_1_file_loads() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        let store = SettingsStore::new(&paths);
        store
            .save(UserSettings {
                culture: Some("it".into()),
                ..UserSettings::default()
            })
            .unwrap();
        let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert!(text.contains("\"Culture\": \"it\""));
        assert!(text.contains("\"RememberPasswords\""));

        std::fs::write(
            dir.path().join(FILE_NAME),
            "{\n  \"Culture\": \"de\",\n  \"ResultRowLimit\": 500,\n  \"ShowLineNumbers\": false,\n  \"RememberPasswords\": true,\n  \"EditorFontSize\": 15\n}",
        )
        .unwrap();
        let loaded = SettingsStore::new(&paths).load();
        assert_eq!(loaded.culture.as_deref(), Some("de"));
        assert_eq!(loaded.result_row_limit, 500);
        assert!(!loaded.show_line_numbers);
        assert_eq!(loaded.editor_font_size, 15.0);
    }

    #[test]
    fn an_unreadable_file_leaves_the_defaults_and_subscribers_hear_changes() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        std::fs::write(dir.path().join(FILE_NAME), "{ nope").unwrap();
        let store = SettingsStore::new(&paths);
        let heard = Arc::new(AtomicUsize::new(0));
        let h = heard.clone();
        let subscription = store.subscribe(move |_| {
            h.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(store.load(), UserSettings::default());
        store.save(UserSettings::default()).unwrap();
        assert_eq!(heard.load(Ordering::SeqCst), 2);
        drop(subscription);
        store.save(UserSettings::default()).unwrap();
        assert_eq!(heard.load(Ordering::SeqCst), 2);
    }
}

//! Saved connections as a readable JSON file, with their secrets kept elsewhere (port of
//! `JsonConnectionStore`).
//!
//! Which parameters are secret is not a guess: the provider declares each one's kind, and every
//! parameter it marks as a password is stripped from the file and handed to the
//! [`SecretStore`] instead. A parameter holding a whole connection string keeps its password
//! pairs (`Pwd`, `Password`) in the secret store too: they are split out of the text on save and
//! put back when the connection is read, and a file written before that rule is rewritten on
//! the first load. A provider that is not installed keeps its connections in the file untouched
//! rather than having them silently dropped on the next save.

use std::collections::BTreeMap;
use std::sync::Arc;

use gogosql_abstractions::{
    ConnectionDescriptor, ConnectionEnvironment, GgsError, GgsResult, ProviderId,
    WHOLE_CONNECTION_STRING, append_connection_string_pair, is_connection_string_name,
    is_unparsed_secret_connection_string, split_connection_string_secrets,
};
use parking_lot::Mutex;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::json::JsonFile;
use crate::{PersistenceError, SecretStore, SettingsStore};

/// Names the password-kind parameters of a provider (from its `ConnectionParameter` list); an
/// empty list for a provider that is not installed.
pub type SecretParameterResolver = Arc<dyn Fn(&ProviderId) -> Vec<String> + Send + Sync>;

/// The old and new id of each connection a copy made.
pub type CopiedIds = Vec<(uuid::Uuid, uuid::Uuid)>;

/// The file name, in the user data folder (the connections of the session that owned every
/// connection before work sessions had their own) and in each session's folder.
pub const FILE_NAME: &str = "connections.json";

/// The folder of a work session's own files, `sessions/<id>` in the user data folder.
pub fn session_dir(paths: &gogosql_core::AppPaths, session: uuid::Uuid) -> std::path::PathBuf {
    paths
        .user_data_dir()
        .join("sessions")
        .join(session.simple().to_string())
}

pub struct ConnectionStore {
    file: JsonFile,
    gate: Mutex<()>,
    secret_parameters: SecretParameterResolver,
    secrets: Arc<dyn SecretStore>,
    settings: Arc<SettingsStore>,
}

impl ConnectionStore {
    pub fn new(
        paths: &gogosql_core::AppPaths,
        secret_parameters: SecretParameterResolver,
        secrets: Arc<dyn SecretStore>,
        settings: Arc<SettingsStore>,
    ) -> Self {
        Self {
            file: JsonFile::new(paths.user_data_dir().join(FILE_NAME)),
            gate: Mutex::new(()),
            secret_parameters,
            secrets,
            settings,
        }
    }

    /// The same store (secrets, settings, parameter rules) over another connections file: the
    /// list of one work session. Each store locks its own file.
    pub fn with_file(&self, path: std::path::PathBuf) -> Self {
        Self {
            file: JsonFile::new(path),
            gate: Mutex::new(()),
            secret_parameters: self.secret_parameters.clone(),
            secrets: self.secrets.clone(),
            settings: self.settings.clone(),
        }
    }

    /// The file this store reads and writes.
    pub fn path(&self) -> &std::path::Path {
        self.file.path()
    }

    /// The ids and names of the saved connections, read from the file alone: no secret is
    /// touched, so it is cheap enough to list every session's connections.
    pub fn listing(&self) -> GgsResult<Vec<(uuid::Uuid, String)>> {
        let _gate = self.gate.lock();
        Ok(self
            .read_file()?
            .into_iter()
            .map(|entry| (entry.id, entry.display_name))
            .collect())
    }

    /// Copies every connection into `target` under a new id, each password going through the
    /// secret store (never a plain file). Returns the old and new id of each copy, and the
    /// secret store's refusal when a password could not be copied (the connection still was).
    pub fn copy_to(
        &self,
        target: &ConnectionStore,
    ) -> GgsResult<(CopiedIds, Option<PersistenceError>)> {
        let mut map = Vec::new();
        let mut refused = None;
        for mut descriptor in self.load()? {
            let old = descriptor.id;
            descriptor.id = uuid::Uuid::new_v4();
            match target.save(&descriptor) {
                Ok(()) => {}
                Err(PersistenceError::Other(error)) => return Err(error),
                Err(error) => {
                    refused.get_or_insert(error);
                }
            }
            map.push((old, descriptor.id));
        }
        Ok((map, refused))
    }

    /// Moves connection `id` into `target` (another work session's file) as it is: same id, so
    /// its passwords, kept in the secret store by connection, follow without being touched. It
    /// is written into `target` before it leaves this file, so a failure never loses it; a
    /// connection `target` already holds is only removed here. `false` when this file does not
    /// hold it.
    pub fn move_to(&self, target: &ConnectionStore, id: uuid::Uuid) -> GgsResult<bool> {
        let Some(entry) = ({
            let _gate = self.gate.lock();
            self.read_file()?.into_iter().find(|e| e.id == id)
        }) else {
            return Ok(false);
        };
        {
            let _gate = target.gate.lock();
            let mut stored = target.read_file()?;
            if !stored.iter().any(|e| e.id == id) {
                stored.push(entry);
                target.write_file(&stored)?;
            }
        }
        let _gate = self.gate.lock();
        let mut stored = self.read_file()?;
        stored.retain(|e| e.id != id);
        self.write_file(&stored)?;
        Ok(true)
    }

    /// Forgets every connection with its secrets and removes the file (a deleted work
    /// session); returns how many there were.
    pub fn delete_all(&self) -> GgsResult<usize> {
        let ids: Vec<uuid::Uuid> = self.listing()?.into_iter().map(|(id, _)| id).collect();
        for id in &ids {
            self.delete(*id)?;
        }
        let _gate = self.gate.lock();
        match std::fs::remove_file(self.file.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(crate::errors::file_failed(self.file.path(), error)),
        }
        if let Some(dir) = self.file.path().parent() {
            // Only an empty session folder goes; anything else in it stays.
            let _ = std::fs::remove_dir(dir);
        }
        Ok(ids.len())
    }

    /// Where secrets go, as a localization key.
    pub fn secret_location_key(&self) -> String {
        self.secrets.location_key().to_owned()
    }

    /// Every saved connection, with its secrets restored from the secret store.
    ///
    /// A file from before connection-string passwords were kept apart still holds them; they
    /// are moved to the secret store here, under the same lock as a save (so no save in between
    /// is overwritten), and only once the store has taken every one of them: when passwords are
    /// not remembered, or the store refuses, the entry stays in the file as it was.
    pub fn load(&self) -> GgsResult<Vec<ConnectionDescriptor>> {
        let stored = {
            let _gate = self.gate.lock();
            let mut stored = self.read_file()?;
            let keep = self.settings.current().remember_passwords && self.secrets.is_available();
            let mut migrated = false;
            if keep {
                for entry in &mut stored {
                    migrated |= self.migrate_string_secrets(entry);
                }
            }
            if migrated && let Err(error) = self.write_file(&stored) {
                tracing::warn!(target: "gogosql_persistence", "A connection string password could not be moved out of the connections file: {error}");
            }
            stored
        };
        Ok(stored
            .into_iter()
            .map(|entry| self.restore_secrets(entry))
            .collect())
    }

    /// Moves the connection-string passwords still in `entry` to the secret store. The entry
    /// changes only when the store took every one; `true` when it changed.
    fn migrate_string_secrets(&self, entry: &mut StoredConnection) -> bool {
        let mut parameters = entry.parameters.clone();
        let taken = take_string_secrets(&mut parameters);
        if taken.is_empty() {
            return false;
        }
        for (name, secret) in &taken {
            if let Err(error) = self.secrets.set(&secret_key(entry.id, name), secret) {
                tracing::warn!(target: "gogosql_persistence", "A connection string password stays in the connections file: the secret store refused it: {error}");
                return false;
            }
        }
        entry.parameters = parameters;
        for (name, _) in taken {
            if !entry.connection_string_secrets.contains(&name) {
                entry.connection_string_secrets.push(name);
            }
        }
        true
    }

    /// Saves (adds or replaces) a connection.
    ///
    /// When the secret store refuses the password the connection is still saved and
    /// [`PersistenceError::SecretNotStored`] says precisely what did not happen.
    pub fn save(&self, descriptor: &ConnectionDescriptor) -> Result<(), PersistenceError> {
        let secret_names = (self.secret_parameters)(&descriptor.provider_id);
        let keep = self.settings.current().remember_passwords && self.secrets.is_available();
        let mut secret_failure: Option<GgsError> = None;
        let mut keep_secret = |key: &str, value: Option<&str>| {
            // The keychain can exist and still refuse — locked, denied, no keyring daemon. The
            // connection itself is saved regardless: losing the whole entry over its password
            // would be worse than asking for the password again next time.
            let outcome = match value {
                Some(value) if keep && !value.is_empty() => self.secrets.set(key, value),
                // Turning the preference off has to take the stored password with it, or it
                // would stay in the keychain after the user asked for it not to be kept.
                _ => self.secrets.delete(key),
            };
            if let Err(error) = outcome {
                tracing::warn!(target: "gogosql_persistence", "The secret store refused the password of {}: {error}", descriptor.display_name);
                secret_failure.get_or_insert(error);
            }
        };

        for name in &secret_names {
            let value = descriptor.parameters.get(name).map(String::as_str);
            keep_secret(&secret_key(descriptor.id, name), value);
        }

        // The password pairs of a connection string, each under `<parameter>#<key>`.
        let mut parameters = descriptor.parameters.clone();
        let mut string_secrets = Vec::new();
        for (entry, secret) in take_string_secrets(&mut parameters) {
            keep_secret(&secret_key(descriptor.id, &entry), Some(&secret));
            if keep {
                string_secrets.push(entry);
            }
        }

        {
            let _gate = self.gate.lock();
            let mut stored = self.read_file()?;
            // A provider that is not installed names no secrets: the names the entry had are
            // kept, so forgetting the connection later still clears its keychain entries.
            let old = stored.iter().find(|entry| entry.id == descriptor.id);
            let names = match old {
                Some(old) if secret_names.is_empty() => old.secret_parameters.clone(),
                _ => secret_names,
            };
            // Connection-string passwords the entry no longer has leave the keychain too.
            let dropped: Vec<String> = old
                .map(|old| {
                    old.connection_string_secrets
                        .iter()
                        .filter(|e| !string_secrets.contains(e))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            stored.retain(|entry| entry.id != descriptor.id);
            stored.push(StoredConnection::from_descriptor(
                descriptor,
                parameters,
                &names,
                string_secrets,
            ));
            self.write_file(&stored)?;
            for entry in dropped {
                keep_secret(&secret_key(descriptor.id, &entry), None);
            }
        }

        match secret_failure {
            // Said once the entry is safely written, so the caller can tell the user precisely
            // what did not happen: the connection is there, its password is not.
            Some(error) => Err(PersistenceError::SecretNotStored {
                store_location_key: self.secrets.location_key().to_owned(),
                reason: error.to_string(),
            }),
            None => Ok(()),
        }
    }

    /// Forgets a connection and its secrets.
    pub fn delete(&self, id: uuid::Uuid) -> GgsResult<()> {
        let removed = {
            let _gate = self.gate.lock();
            let mut stored = self.read_file()?;
            let removed = stored.iter().find(|entry| entry.id == id).cloned();
            stored.retain(|entry| entry.id != id);
            self.write_file(&stored)?;
            removed
        };
        // Forgetting a connection has to forget its password too; a secret nothing refers to
        // would sit in the keychain with no way for the user to find it again.
        for name in removed
            .map(|entry| {
                let mut names = entry.secret_parameters;
                names.extend(entry.connection_string_secrets);
                names
            })
            .unwrap_or_default()
        {
            if let Err(error) = self.secrets.delete(&secret_key(id, &name)) {
                // The connection is already gone; a keychain that refuses to drop the orphaned
                // password is worth a log entry, not a failure of the forget itself.
                tracing::warn!(target: "gogosql_persistence", "The secret store kept the password of a forgotten connection: {error}");
            }
        }
        Ok(())
    }

    fn restore_secrets(&self, entry: StoredConnection) -> ConnectionDescriptor {
        let string_secrets = entry.connection_string_secrets.clone();
        let mut descriptor = entry.into_descriptor();
        for entry in string_secrets {
            let Some((name, key)) = entry.split_once('#') else {
                continue;
            };
            match self.secrets.get(&secret_key(descriptor.id, &entry)) {
                Ok(Some(secret)) if !secret.is_empty() => {
                    let text = descriptor.parameters.entry(name.to_string()).or_default();
                    if key == WHOLE_CONNECTION_STRING {
                        *text = secret;
                    } else {
                        append_connection_string_pair(text, key, &secret);
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(target: "gogosql_persistence", "A saved password could not be read: {error}")
                }
            }
        }
        for name in (self.secret_parameters)(&descriptor.provider_id) {
            match self.secrets.get(&secret_key(descriptor.id, &name)) {
                Ok(Some(secret)) if !secret.is_empty() => {
                    descriptor.parameters.insert(name, secret);
                }
                Ok(_) => {}
                // A store that cannot answer now means the password is asked for again, not
                // that the connection list fails to load.
                Err(error) => {
                    tracing::warn!(target: "gogosql_persistence", "A saved password could not be read: {error}")
                }
            }
        }
        descriptor
    }

    fn read_file(&self) -> GgsResult<Vec<StoredConnection>> {
        // One that cannot be opened right now (a sharing violation, an antivirus or a sync
        // client holding it) gives the error to the caller and is never saved over; a damaged
        // one is set aside: see [`JsonFile`].
        Ok(self.file.try_load()?.unwrap_or_default())
    }

    fn write_file(&self, connections: &[StoredConnection]) -> GgsResult<()> {
        self.file.save(connections)
    }
}

pub(crate) fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

fn secret_key(id: uuid::Uuid, parameter: &str) -> String {
    format!("connection/{}/{parameter}", id.simple())
}

/// Takes the passwords out of every connection-string parameter of `parameters`: each pair
/// (`Pwd`, `Password`) is cut out of the text, and a string that cannot be parsed but names a
/// password is taken whole (the text is left empty). Returns `(<parameter>#<key>, secret)` per
/// password taken; the one rule save and the load-time migration share.
fn take_string_secrets(parameters: &mut BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut taken = Vec::new();
    for (name, value) in parameters
        .iter_mut()
        .filter(|(name, _)| is_connection_string_name(name))
    {
        if is_unparsed_secret_connection_string(value) {
            taken.push((
                format!("{name}#{WHOLE_CONNECTION_STRING}"),
                std::mem::take(value),
            ));
        } else if let Some((kept, pairs)) = split_connection_string_secrets(value) {
            *value = kept;
            taken.extend(
                pairs
                    .into_iter()
                    .map(|(key, secret)| (format!("{name}#{key}"), secret)),
            );
        }
    }
    taken
}

/// One connection as it appears in the file: PascalCase names and the environment as a number,
/// exactly as earlier versions wrote it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StoredConnection {
    #[serde(default)]
    id: uuid::Uuid,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    provider_id: String,
    #[serde(default)]
    parameters: BTreeMap<String, String>,
    #[serde(
        default,
        serialize_with = "write_environment",
        deserialize_with = "read_environment"
    )]
    environment: ConnectionEnvironment,
    #[serde(default)]
    is_read_only: bool,
    /// The parameters whose values live in the secret store, not in this file.
    #[serde(default)]
    secret_parameters: Vec<String>,
    /// The password pairs taken out of a connection string, as `<parameter>#<key>`; their
    /// values live in the secret store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    connection_string_secrets: Vec<String>,
    /// The folder, as its names outermost first (empty at the top level). Files written before
    /// folders nested kept a `/`-separated path in the `Ui.Folder` parameter instead: it is read
    /// from there when this is empty, and written here (the parameter dropped) on the next save.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    folder: Vec<String>,
}

impl StoredConnection {
    /// `parameters` are the descriptor's with the connection-string passwords already taken
    /// out; the secret parameters are left out here.
    fn from_descriptor(
        descriptor: &ConnectionDescriptor,
        mut parameters: BTreeMap<String, String>,
        secret_names: &[String],
        connection_string_secrets: Vec<String>,
    ) -> Self {
        parameters.retain(|name, _| !secret_names.contains(name));
        let folder = gogosql_abstractions::connection_options::connection_folder(descriptor);
        parameters.remove(gogosql_abstractions::connection_options::FOLDER);
        Self {
            id: descriptor.id,
            display_name: descriptor.display_name.clone(),
            provider_id: descriptor.provider_id.0.clone(),
            parameters,
            environment: descriptor.environment,
            is_read_only: descriptor.is_read_only,
            secret_parameters: secret_names.to_vec(),
            connection_string_secrets,
            folder,
        }
    }

    fn into_descriptor(self) -> ConnectionDescriptor {
        let mut descriptor = ConnectionDescriptor {
            id: self.id,
            display_name: self.display_name,
            provider_id: ProviderId(self.provider_id),
            parameters: self.parameters,
            environment: self.environment,
            is_read_only: self.is_read_only,
        };
        // An earlier file's `Ui.Folder` parameter stands as it is (already a path).
        if !self.folder.is_empty() {
            gogosql_abstractions::connection_options::set_connection_folder(
                &mut descriptor,
                &self.folder,
            );
        }
        descriptor
    }
}

fn write_environment<S: Serializer>(
    environment: &ConnectionEnvironment,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u8(match environment {
        ConnectionEnvironment::Development => 0,
        ConnectionEnvironment::Staging => 1,
        ConnectionEnvironment::Production => 2,
    })
}

fn read_environment<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<ConnectionEnvironment, D::Error> {
    // Accept the number earlier versions wrote and, leniently, the name.
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match &value {
        serde_json::Value::Number(n) => match n.as_u64() {
            Some(1) => ConnectionEnvironment::Staging,
            Some(2) => ConnectionEnvironment::Production,
            _ => ConnectionEnvironment::Development,
        },
        serde_json::Value::String(s) if s.eq_ignore_ascii_case("staging") => {
            ConnectionEnvironment::Staging
        }
        serde_json::Value::String(s) if s.eq_ignore_ascii_case("production") => {
            ConnectionEnvironment::Production
        }
        _ => ConnectionEnvironment::Development,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemorySecretStore;
    use gogosql_core::AppPaths;
    use std::path::PathBuf;

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: AppPaths,
        secrets: Arc<MemorySecretStore>,
        settings: Arc<SettingsStore>,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path().join("GoGoSql"));
        Fixture {
            settings: Arc::new(SettingsStore::new(&paths)),
            secrets: Arc::new(MemorySecretStore::new("Secrets_Test")),
            paths,
            _dir: dir,
        }
    }

    fn postgres_secrets() -> SecretParameterResolver {
        Arc::new(|provider: &ProviderId| {
            if provider == &ProviderId::new("postgresql") {
                vec!["Password".to_owned()]
            } else {
                Vec::new()
            }
        })
    }

    fn store(f: &Fixture, secrets: Arc<dyn SecretStore>) -> ConnectionStore {
        ConnectionStore::new(&f.paths, postgres_secrets(), secrets, f.settings.clone())
    }

    fn descriptor() -> ConnectionDescriptor {
        ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "staging".into(),
            provider_id: ProviderId::new("postgresql"),
            parameters: [
                ("Host", "db.example"),
                ("Database", "app"),
                ("Username", "app"),
                ("Password", "hunter2"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
            environment: ConnectionEnvironment::Production,
            is_read_only: true,
        }
    }

    fn file(f: &Fixture) -> PathBuf {
        f.paths.user_data_dir().join(FILE_NAME)
    }

    /// Audit cycle 10: renaming a connection whose provider is not installed keeps the names of
    /// its secrets, so forgetting it later still clears the keychain.
    #[test]
    fn an_uninstalled_provider_keeps_its_secret_names() {
        let f = fixture();
        let s = store(&f, f.secrets.clone());
        let mut d = descriptor();
        s.save(&d).unwrap();
        let key = secret_key(d.id, "Password");
        assert!(f.secrets.get(&key).unwrap().is_some());
        let uninstalled = ConnectionStore::new(
            &f.paths,
            Arc::new(|_: &ProviderId| Vec::new()),
            f.secrets.clone(),
            f.settings.clone(),
        );
        d.parameters.remove("Password");
        d.display_name = "renamed".into();
        uninstalled.save(&d).unwrap();
        uninstalled.delete(d.id).unwrap();
        assert!(
            f.secrets.get(&key).unwrap().is_none(),
            "the password went with it"
        );
    }

    fn odbc(connection_string: &str) -> ConnectionDescriptor {
        ConnectionDescriptor {
            provider_id: ProviderId::new("odbc"),
            parameters: [(
                "ConnectionString".to_string(),
                connection_string.to_string(),
            )]
            .into_iter()
            .collect(),
            ..descriptor()
        }
    }

    /// Audit cycle 17: a password inside a connection string goes to the secret store, comes
    /// back on load, and leaves the keychain with the connection.
    #[test]
    fn a_connection_string_password_never_reaches_the_file() {
        let f = fixture();
        let s = store(&f, f.secrets.clone());
        let d = odbc("Driver={X};Server=s;PWD={p;w}}d};Uid=u");
        s.save(&d).unwrap();
        let text = std::fs::read_to_string(file(&f)).unwrap();
        assert!(!text.contains("p;w"), "{text}");
        assert!(text.contains("Driver={X};Server=s;Uid=u"), "{text}");
        let loaded = s.load().unwrap();
        let back = gogosql_abstractions::parse_connection_string(
            &loaded[0].parameters["ConnectionString"],
        )
        .unwrap();
        assert!(back.iter().any(|p| p.key == "PWD" && p.value == "p;w}d"));
        // The password taken out of the string leaves the keychain once the string drops it.
        s.save(&ConnectionDescriptor {
            id: d.id,
            ..odbc("Driver={X};Server=s")
        })
        .unwrap();
        assert!(f.secrets.keys().is_empty(), "{:?}", f.secrets.keys());
        s.save(&d).unwrap();
        s.delete(d.id).unwrap();
        assert!(f.secrets.keys().is_empty());
    }

    /// An unparsable string that names a password is kept whole in the secret store.
    #[test]
    fn an_unparsable_connection_string_with_a_password_is_kept_whole() {
        let f = fixture();
        let s = store(&f, f.secrets.clone());
        let d = odbc("Dsn=x;Pwd={hunter2");
        s.save(&d).unwrap();
        let text = std::fs::read_to_string(file(&f)).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert_eq!(
            s.load().unwrap()[0].parameters["ConnectionString"],
            "Dsn=x;Pwd={hunter2"
        );
        s.delete(d.id).unwrap();
        assert!(f.secrets.keys().is_empty());
    }

    /// A file written before the rule is rewritten on the first load.
    #[test]
    fn an_earlier_file_with_a_connection_string_password_is_migrated_on_load() {
        let f = fixture();
        f.paths.ensure_created().unwrap();
        let id = uuid::Uuid::new_v4();
        std::fs::write(
            file(&f),
            format!(
                "[{{\"Id\": \"{id}\", \"ProviderId\": \"odbc\", \"Parameters\": {{ \"ConnectionString\": \"Dsn=d;Pwd=hunter2\" }} }}]"
            ),
        )
        .unwrap();
        let s = store(&f, f.secrets.clone());
        let loaded = s.load().unwrap();
        assert!(loaded[0].parameters["ConnectionString"].contains("hunter2"));
        let text = std::fs::read_to_string(file(&f)).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert!(s.load().unwrap()[0].parameters["ConnectionString"].contains("hunter2"));
    }

    fn write_earlier_file(f: &Fixture) {
        f.paths.ensure_created().unwrap();
        let id = uuid::Uuid::new_v4();
        std::fs::write(
            file(f),
            format!(
                "[{{\"Id\": \"{id}\", \"ProviderId\": \"odbc\", \"Parameters\": {{ \"ConnectionString\": \"Dsn=d;Pwd=hunter2\" }} }}]"
            ),
        )
        .unwrap();
    }

    /// Audit cycle 18: with passwords not remembered, the migration leaves the file alone.
    #[test]
    fn the_migration_keeps_the_password_when_passwords_are_not_remembered() {
        let f = fixture();
        write_earlier_file(&f);
        let mut settings = f.settings.current();
        settings.remember_passwords = false;
        f.settings.save(settings).unwrap();
        let s = store(&f, f.secrets.clone());
        assert!(s.load().unwrap()[0].parameters["ConnectionString"].contains("hunter2"));
        assert!(
            std::fs::read_to_string(file(&f))
                .unwrap()
                .contains("hunter2")
        );
        assert!(f.secrets.keys().is_empty());
    }

    /// Audit cycle 18: a secret store that refuses leaves the password in the file.
    #[test]
    fn the_migration_keeps_the_password_when_the_store_refuses() {
        let f = fixture();
        write_earlier_file(&f);
        let s = store(&f, Arc::new(Refusing));
        assert!(s.load().unwrap()[0].parameters["ConnectionString"].contains("hunter2"));
        assert!(
            std::fs::read_to_string(file(&f))
                .unwrap()
                .contains("hunter2")
        );
    }

    #[test]
    fn a_saved_connection_comes_back() {
        let f = fixture();
        let store = store(&f, f.secrets.clone());
        let d = descriptor();
        store.save(&d).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], d);
    }

    #[test]
    fn the_password_is_never_in_the_file() {
        let f = fixture();
        store(&f, f.secrets.clone()).save(&descriptor()).unwrap();
        let text = std::fs::read_to_string(file(&f)).unwrap();
        assert!(!text.contains("hunter2"));
        assert!(text.contains("db.example"));
        assert!(text.contains("\"Environment\": 2"));
        assert!(text.contains("\"SecretParameters\""));
    }

    #[test]
    fn the_password_comes_back_from_the_secret_store() {
        let f = fixture();
        let store = store(&f, f.secrets.clone());
        store.save(&descriptor()).unwrap();
        assert_eq!(store.load().unwrap()[0].parameters["Password"], "hunter2");
    }

    #[test]
    fn saving_twice_replaces_rather_than_duplicates() {
        let f = fixture();
        let store = store(&f, f.secrets.clone());
        let mut d = descriptor();
        store.save(&d).unwrap();
        d.display_name = "renamed".into();
        store.save(&d).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].display_name, "renamed");
    }

    #[test]
    fn forgetting_a_connection_forgets_its_password_too() {
        let f = fixture();
        let store = store(&f, f.secrets.clone());
        let d = descriptor();
        store.save(&d).unwrap();
        store.delete(d.id).unwrap();
        assert!(store.load().unwrap().is_empty());
        assert!(f.secrets.keys().is_empty());
    }

    #[test]
    fn a_session_copy_gets_new_ids_and_its_own_passwords() {
        let f = fixture();
        let source = store(&f, f.secrets.clone());
        let d = descriptor();
        source.save(&d).unwrap();
        let target = source.with_file(session_dir(&f.paths, uuid::Uuid::new_v4()).join(FILE_NAME));
        let (map, refused) = source.copy_to(&target).unwrap();
        assert!(refused.is_none());
        assert_eq!(map.len(), 1);
        assert_eq!(map[0].0, d.id);
        let copied = target.load().unwrap();
        assert_eq!(copied[0].id, map[0].1);
        assert_ne!(copied[0].id, d.id);
        assert_eq!(copied[0].parameters.get("Password").unwrap(), "hunter2");
        assert!(
            !std::fs::read_to_string(target.path())
                .unwrap()
                .contains("hunter2")
        );
        // Deleting the copy's session leaves the source and its password alone.
        assert_eq!(target.delete_all().unwrap(), 1);
        assert!(!target.path().exists());
        assert!(target.listing().unwrap().is_empty());
        assert_eq!(
            source.load().unwrap()[0]
                .parameters
                .get("Password")
                .unwrap(),
            "hunter2"
        );
        assert_eq!(
            source.listing().unwrap(),
            vec![(d.id, "staging".to_string())]
        );
    }

    #[test]
    fn a_moved_connection_keeps_its_id_and_password() {
        let f = fixture();
        let source = store(&f, f.secrets.clone());
        let d = descriptor();
        source.save(&d).unwrap();
        let target = source.with_file(session_dir(&f.paths, uuid::Uuid::new_v4()).join(FILE_NAME));
        assert!(source.move_to(&target, d.id).unwrap());
        assert!(source.listing().unwrap().is_empty());
        let moved = target.load().unwrap();
        assert_eq!(moved[0].id, d.id);
        assert_eq!(moved[0].parameters.get("Password").unwrap(), "hunter2");
        // Moving it again (or one the file does not hold) changes nothing.
        assert!(!source.move_to(&target, d.id).unwrap());
        assert_eq!(target.listing().unwrap().len(), 1);
    }

    #[test]
    fn turning_off_remember_passwords_removes_the_one_already_stored() {
        let f = fixture();
        let store = store(&f, f.secrets.clone());
        let d = descriptor();
        store.save(&d).unwrap();
        assert!(!f.secrets.keys().is_empty());
        let mut settings = f.settings.current();
        settings.remember_passwords = false;
        f.settings.save(settings).unwrap();
        store.save(&d).unwrap();
        assert!(f.secrets.keys().is_empty());
        assert!(!store.load().unwrap()[0].parameters.contains_key("Password"));
    }

    #[test]
    fn nothing_is_stored_when_the_platform_has_nowhere_to_keep_it() {
        let f = fixture();
        let store = store(&f, Arc::new(crate::UnavailableSecretStore));
        store.save(&descriptor()).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded[0].display_name, "staging");
        assert!(!loaded[0].parameters.contains_key("Password"));
    }

    #[test]
    fn a_damaged_file_is_kept_aside_rather_than_overwritten_by_the_next_save() {
        let f = fixture();
        f.paths.ensure_created().unwrap();
        std::fs::write(file(&f), "{ this is not json").unwrap();
        let store = store(&f, f.secrets.clone());
        assert!(store.load().unwrap().is_empty());
        store.save(&descriptor()).unwrap();
        let aside: Vec<_> = std::fs::read_dir(f.paths.user_data_dir())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("connections.json.unreadable-")
            })
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(
            std::fs::read_to_string(aside[0].path()).unwrap(),
            "{ this is not json"
        );
        assert_eq!(store.load().unwrap().len(), 1);
    }

    struct Refusing;
    impl SecretStore for Refusing {
        fn is_available(&self) -> bool {
            true
        }
        fn location_key(&self) -> &str {
            "Secrets_Test"
        }
        fn get(&self, _: &str) -> GgsResult<Option<String>> {
            Ok(None)
        }
        fn set(&self, _: &str, _: &str) -> GgsResult<()> {
            Err(GgsError::other("The keychain is locked."))
        }
        fn delete(&self, _: &str) -> GgsResult<()> {
            Ok(())
        }
    }

    #[test]
    fn a_keychain_that_refuses_the_secret_still_lets_the_connection_be_saved() {
        let f = fixture();
        let store = store(&f, Arc::new(Refusing));
        match store.save(&descriptor()) {
            Err(PersistenceError::SecretNotStored {
                store_location_key,
                reason,
            }) => {
                assert_eq!(store_location_key, "Secrets_Test");
                assert_eq!(reason, "The keychain is locked.");
            }
            other => panic!("expected SecretNotStored, got {other:?}"),
        }
        assert_eq!(store.load().unwrap()[0].display_name, "staging");
    }

    #[test]
    fn a_file_written_by_0_1_loads() {
        let f = fixture();
        f.paths.ensure_created().unwrap();
        let id = uuid::Uuid::new_v4();
        let earlier_file = format!(
            "\u{feff}[\n  {{\n    \"Id\": \"{id}\",\n    \"DisplayName\": \"prod\",\n    \"ProviderId\": \"sqlserver\",\n    \"Parameters\": {{ \"Server\": \"db\" }},\n    \"Environment\": 1,\n    \"IsReadOnly\": false,\n    \"SecretParameters\": []\n  }}\n]"
        );
        std::fs::write(file(&f), earlier_file).unwrap();
        let loaded = store(&f, f.secrets.clone()).load().unwrap();
        assert_eq!(loaded[0].id, id);
        assert_eq!(loaded[0].environment, ConnectionEnvironment::Staging);
        assert_eq!(loaded[0].parameters["Server"], "db");
    }

    #[test]
    fn a_single_folder_of_an_earlier_file_becomes_a_path_and_nested_ones_round_trip() {
        use gogosql_abstractions::connection_options::{self as opts, connection_folder};
        let f = fixture();
        f.paths.ensure_created().unwrap();
        let id = uuid::Uuid::new_v4();
        let earlier_file = format!(
            "[{{\"Id\": \"{id}\", \"DisplayName\": \"prod\", \"ProviderId\": \"sqlite\", \"Parameters\": {{ \"Ui.Folder\": \"Clients\" }}}}]"
        );
        std::fs::write(file(&f), earlier_file).unwrap();
        let store = store(&f, f.secrets.clone());
        let mut loaded = store.load().unwrap();
        assert_eq!(connection_folder(&loaded[0]), ["Clients"]);
        // Saved again: the path is written as its names, the parameter dropped.
        opts::set_connection_folder(&mut loaded[0], &["Clients".into(), "ACME".into()]);
        store.save(&loaded[0]).unwrap();
        let text = std::fs::read_to_string(file(&f)).unwrap();
        assert!(!text.contains("Ui.Folder"), "{text}");
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json[0]["Folder"], serde_json::json!(["Clients", "ACME"]));
        assert_eq!(
            connection_folder(&store.load().unwrap()[0]),
            ["Clients", "ACME"]
        );
        // Back to the top level: no folder at all.
        opts::set_connection_folder(&mut loaded[0], &[]);
        store.save(&loaded[0]).unwrap();
        assert!(connection_folder(&store.load().unwrap()[0]).is_empty());
        assert!(
            !std::fs::read_to_string(file(&f))
                .unwrap()
                .contains("Folder")
        );
    }
}

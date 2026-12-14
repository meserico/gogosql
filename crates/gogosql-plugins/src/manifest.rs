//! The plugin manifest: who the plugin is, what it offers and the capabilities it asks for. A
//! capability not declared here is refused at run time, whatever the module imports.

use crate::errors::PluginError;
use serde::{Deserialize, Serialize};

/// The name of the WebAssembly custom section that carries the manifest JSON.
pub const MANIFEST_SECTION: &str = "gogosql.manifest";

/// What a plugin may do. Nothing else is reachable: no file system, no network, no clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Permission {
    /// Read the columns and rows of the current result grid.
    #[serde(rename = "grid.read")]
    GridRead,
    /// Read the text and the selection of the active SQL editor.
    #[serde(rename = "editor.read")]
    EditorRead,
    /// Insert text into the active SQL editor (at the caret / over the selection).
    #[serde(rename = "editor.write")]
    EditorWrite,
    /// Run queries on the active connection. Needs the user's consent for each connection.
    #[serde(rename = "query")]
    Query,
    /// Add commands to the Plugins menu and the command palette.
    #[serde(rename = "commands")]
    Commands,
    /// Add result export formats.
    #[serde(rename = "export")]
    Export,
    /// Show dialogs the host draws from a JSON description (`ui_show`).
    #[serde(rename = "ui")]
    Ui,
}

impl Permission {
    pub const ALL: [Self; 7] = [
        Self::GridRead,
        Self::EditorRead,
        Self::EditorWrite,
        Self::Query,
        Self::Commands,
        Self::Export,
        Self::Ui,
    ];

    /// Localization key describing the permission to the user.
    pub fn key(self) -> &'static str {
        match self {
            Self::GridRead => "Plugins_Perm_GridRead",
            Self::EditorRead => "Plugins_Perm_EditorRead",
            Self::EditorWrite => "Plugins_Perm_EditorWrite",
            Self::Query => "Plugins_Perm_Query",
            Self::Commands => "Plugins_Perm_Commands",
            Self::Export => "Plugins_Perm_Export",
            Self::Ui => "Plugins_Perm_Ui",
        }
    }
}

/// A command the plugin adds; run through the guest export `gogosql_command`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct CommandSpec {
    pub id: String,
    pub title: String,
}

/// An export format the plugin adds; run through the guest export `gogosql_export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportFormatSpec {
    pub id: String,
    pub title: String,
    /// File extension without the dot.
    pub extension: String,
    /// Settings shown in the export wizard and handed to the plugin.
    pub settings: Vec<SettingSpec>,
}

/// The kind of an export format setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SettingKind {
    #[default]
    Text,
    Bool,
    Choice,
}

/// One setting of an export format. The plugin receives it as a JSON string (text, choice) or
/// boolean (bool), keyed by `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SettingSpec {
    pub id: String,
    pub title: String,
    #[serde(rename = "type")]
    pub kind: SettingKind,
    /// The initial value: text, `"true"`/`"false"` or one of `choices`.
    pub default: String,
    /// The values of a choice.
    pub choices: Vec<String>,
}

impl SettingSpec {
    /// The value as the plugin receives it, from the text the wizard edits.
    pub fn json_value(&self, text: &str) -> serde_json::Value {
        match self.kind {
            SettingKind::Bool => serde_json::Value::Bool(matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on"
            )),
            SettingKind::Choice if !self.choices.iter().any(|c| c == text) => {
                serde_json::Value::String(self.choices.first().cloned().unwrap_or_default())
            }
            _ => serde_json::Value::String(text.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub permissions: Vec<Permission>,
    pub commands: Vec<CommandSpec>,
    pub export_formats: Vec<ExportFormatSpec>,
}

impl Manifest {
    pub fn parse(json: &str) -> Result<Self, PluginError> {
        let m: Manifest =
            serde_json::from_str(json).map_err(|e| PluginError::ManifestJson(e.to_string()))?;
        m.validate()?;
        Ok(m)
    }

    pub fn has(&self, p: Permission) -> bool {
        self.permissions.contains(&p)
    }

    /// Ids are file names and menu keys: kept to a safe alphabet.
    pub fn validate(&self) -> Result<(), PluginError> {
        let ok_id = |s: &str| {
            !s.is_empty()
                && s.len() <= 64
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        };
        if !ok_id(&self.id) {
            return Err(PluginError::InvalidId(self.id.clone()));
        }
        // The module is stored as `<id>.wasm` beside `<id>.json`: the id the store's own state
        // file takes is reserved (in any case, for case-insensitive file systems).
        // A Windows device name (`con`, `aux.tools`…) would make `<id>.wasm` the device.
        if self.id.eq_ignore_ascii_case(crate::store::STATE_STEM)
            || gogosql_abstractions::file_names::is_reserved_device_name(&self.id)
        {
            return Err(PluginError::ReservedId(self.id.clone()));
        }
        if self.name.trim().is_empty() {
            return Err(PluginError::NameMissing);
        }
        if !self.commands.is_empty() && !self.has(Permission::Commands) {
            return Err(PluginError::PermissionMissing("commands"));
        }
        if !self.export_formats.is_empty() && !self.has(Permission::Export) {
            return Err(PluginError::PermissionMissing("export"));
        }
        // Two commands or formats with one id would collide in the menus and the palette.
        for (i, c) in self.commands.iter().enumerate() {
            if !ok_id(&c.id) {
                return Err(PluginError::InvalidId(c.id.clone()));
            }
            if c.title.trim().is_empty() {
                return Err(PluginError::TitleMissing(c.id.clone()));
            }
            if self.commands[..i].iter().any(|o| o.id == c.id) {
                return Err(PluginError::DuplicateId(c.id.clone()));
            }
        }
        for (i, f) in self.export_formats.iter().enumerate() {
            if self.export_formats[..i].iter().any(|o| o.id == f.id) {
                return Err(PluginError::DuplicateId(f.id.clone()));
            }
            if !ok_id(&f.id) {
                return Err(PluginError::InvalidId(f.id.clone()));
            }
            // The extension names the exported file: without one the file has none.
            if f.extension.is_empty() || !f.extension.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(PluginError::InvalidExtension(f.id.clone()));
            }
            if f.title.trim().is_empty() {
                return Err(PluginError::TitleMissing(f.id.clone()));
            }
            for (i, setting) in f.settings.iter().enumerate() {
                if f.settings[..i].iter().any(|o| o.id == setting.id) {
                    return Err(PluginError::DuplicateId(setting.id.clone()));
                }
                let bad = !ok_id(&setting.id)
                    || match setting.kind {
                        SettingKind::Choice => {
                            setting.choices.is_empty()
                                || (!setting.default.is_empty()
                                    && !setting.choices.contains(&setting.default))
                        }
                        SettingKind::Bool => !matches!(
                            setting.default.to_ascii_lowercase().as_str(),
                            "" | "true" | "false"
                        ),
                        SettingKind::Text => false,
                    };
                if bad {
                    return Err(PluginError::InvalidSetting {
                        format: f.id.clone(),
                        setting: setting.id.clone(),
                    });
                }
            }
        }
        Ok(())
    }
}

fn leb128(bytes: &[u8], at: &mut usize) -> Option<usize> {
    let mut result = 0usize;
    let mut shift = 0;
    loop {
        let b = *bytes.get(*at)?;
        *at += 1;
        result |= ((b & 0x7f) as usize).checked_shl(shift)?;
        if b & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
        if shift > 35 {
            return None;
        }
    }
}

/// The payload of the custom section `name` of a WebAssembly binary, if it has one.
pub fn custom_section<'a>(wasm: &'a [u8], name: &str) -> Option<&'a [u8]> {
    if wasm.len() < 8 || &wasm[..4] != b"\0asm" {
        return None;
    }
    let mut at = 8;
    while at < wasm.len() {
        let id = wasm[at];
        at += 1;
        let size = leb128(wasm, &mut at)?;
        let end = at.checked_add(size)?;
        if end > wasm.len() {
            return None;
        }
        if id == 0 {
            let mut p = at;
            let len = leb128(wasm, &mut p)?;
            let name_end = p.checked_add(len)?;
            if name_end <= end && &wasm[p..name_end] == name.as_bytes() {
                return Some(&wasm[name_end..end]);
            }
        }
        at = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn module_with_section(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![name.len() as u8];
        body.extend_from_slice(name.as_bytes());
        body.extend_from_slice(payload);
        let mut wasm = b"\0asm\x01\0\0\0".to_vec();
        wasm.push(0);
        let mut size = body.len();
        loop {
            let mut b = (size & 0x7f) as u8;
            size >>= 7;
            if size != 0 {
                b |= 0x80;
            }
            wasm.push(b);
            if size == 0 {
                break;
            }
        }
        wasm.extend(body);
        wasm
    }

    #[test]
    fn the_manifest_is_read_from_its_custom_section() {
        let payload = vec![b'x'; 300];
        let wasm = module_with_section(MANIFEST_SECTION, &payload);
        assert_eq!(custom_section(&wasm, MANIFEST_SECTION), Some(&payload[..]));
        assert_eq!(custom_section(&wasm, "other"), None);
        assert_eq!(custom_section(b"nope", MANIFEST_SECTION), None);
    }

    #[test]
    fn manifests_are_validated() {
        let ok = r#"{"id":"demo.upper","name":"Upper","permissions":["editor.read","editor.write","commands"],
                     "commands":[{"id":"upper","title":"Uppercase"}]}"#;
        let m = Manifest::parse(ok).unwrap();
        assert!(m.has(Permission::EditorWrite) && !m.has(Permission::Query));
        assert!(Manifest::parse(r#"{"id":"../x","name":"n"}"#).is_err());
        // Titles and an extension are required: they name menu entries and the exported file.
        assert!(
            Manifest::parse(r#"{"id":"a","name":"n","permissions":["commands"],"commands":[{"id":"c","title":" "}]}"#)
                .is_err()
        );
        assert!(
            Manifest::parse(r#"{"id":"a","name":"n","permissions":["export"],"exportFormats":[{"id":"f","title":"F","extension":""}]}"#)
                .is_err()
        );
        assert!(
            Manifest::parse(r#"{"id":"a","name":"n","permissions":["export"],"exportFormats":[{"id":"f","title":"","extension":"txt"}]}"#)
                .is_err()
        );
        assert_eq!(
            Manifest::parse(r#"{"id":"a","name":"n","permissions":["export"],"exportFormats":[{"id":"f","title":"F","extension":"txt","settings":[{"id":"s","type":"text"},{"id":"s","type":"text"}]}]}"#)
                .unwrap_err(),
            PluginError::DuplicateId("s".into())
        );
        assert!(Manifest::parse(r#"{"id":"Plugins","name":"n"}"#).is_err());
        assert!(
            Manifest::parse(r#"{"id":"a","name":"n","commands":[{"id":"c","title":"t"}]}"#)
                .is_err()
        );
        assert!(Manifest::parse(r#"{"id":"a","name":"n","permissions":["fs.write"]}"#).is_err());
        // Windows device names, and ids repeated in the menus.
        for id in ["con", "aux.tools", "LPT1"] {
            assert!(
                Manifest::parse(&format!(r#"{{"id":"{id}","name":"n"}}"#)).is_err(),
                "{id}"
            );
        }
        assert!(
            Manifest::parse(
                r#"{"id":"a","name":"n","permissions":["commands"],
                    "commands":[{"id":"c","title":"t"},{"id":"c","title":"u"}]}"#
            )
            .is_err()
        );
        assert!(
            Manifest::parse(
                r#"{"id":"a","name":"n","permissions":["export"],
                    "exportFormats":[{"id":"f","title":"F","extension":"x"},
                                     {"id":"f","title":"G","extension":"y"}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn export_settings_are_parsed_validated_and_converted() {
        let base = |settings: &str| {
            format!(
                r#"{{"id":"a","name":"n","permissions":["export"],
                    "exportFormats":[{{"id":"f","title":"F","extension":"x","settings":{settings}}}]}}"#
            )
        };
        let m = Manifest::parse(&base(
            r#"[{"id":"title","title":"Title","type":"text","default":"T"},
                {"id":"nulls","title":"Show NULL","type":"bool","default":"true"},
                {"id":"align","title":"Align","type":"choice","choices":["left","right"]}]"#,
        ))
        .unwrap();
        let s = &m.export_formats[0].settings;
        assert_eq!(s[1].kind, SettingKind::Bool);
        assert_eq!(s[1].json_value("False"), serde_json::json!(false));
        assert_eq!(s[0].json_value("x"), serde_json::json!("x"));
        assert_eq!(s[2].json_value("right"), serde_json::json!("right"));
        assert_eq!(s[2].json_value("bogus"), serde_json::json!("left"));
        // A choice without choices, a default outside them, duplicate ids: refused.
        assert!(Manifest::parse(&base(r#"[{"id":"c","type":"choice"}]"#)).is_err());
        assert!(
            Manifest::parse(&base(
                r#"[{"id":"c","type":"choice","choices":["a"],"default":"b"}]"#
            ))
            .is_err()
        );
        assert!(Manifest::parse(&base(r#"[{"id":"c"},{"id":"c"}]"#)).is_err());
        assert!(Manifest::parse(&base(r#"[{"id":"b","type":"bool","default":"maybe"}]"#)).is_err());
        // A format without settings still parses.
        assert!(Manifest::parse(&base("[]")).is_ok());
    }
}

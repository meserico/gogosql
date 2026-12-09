//! The failures of plugins that reach the user: one place owns each one's code (`GGS-PLG-nnnn`)
//! and localization key, so no plugin error is shown as a bare English sentence.
//!
//! **Factory Method** (GoF): every variant builds its own [`GgsError`] through
//! [`From<PluginError>`]; call sites name what went wrong, never how it is rendered. The
//! [`Display`](std::fmt::Display) text is the technical detail, in English, kept for logs.

use gogosql_abstractions::{ErrorDetail, GgsError};

/// What went wrong with a plugin: its manifest, its module, a run or the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginError {
    /// The manifest is not valid JSON of the expected shape.
    ManifestJson(String),
    /// Neither a custom section nor a `.json` file beside the module holds a manifest.
    ManifestMissing,
    /// An id (of the plugin, a command, a format or a setting) outside the safe alphabet.
    InvalidId(String),
    /// The plugin id is reserved (the store's own file, a Windows device name).
    ReservedId(String),
    /// The manifest has no name.
    NameMissing,
    /// Commands or export formats without the permission they need (its manifest name).
    PermissionMissing(&'static str),
    /// A command or an export format without a title.
    TitleMissing(String),
    /// Two commands, formats or settings share an id.
    DuplicateId(String),
    /// An export format with no extension, or one that is not letters and digits.
    InvalidExtension(String),
    /// A setting of an export format that cannot be used (format, setting).
    InvalidSetting { format: String, setting: String },
    /// Another module already has this id (the module file kept, the id).
    IdTaken { id: String, kept: String },
    /// The module file of a plugin is no longer the build the user enabled (the plugin id): it
    /// was replaced on disk after the store read it.
    ModuleChanged(String),
    /// The module does not compile.
    ModuleInvalid(String),
    /// The module imports a function the host does not offer.
    ForbiddenImport(String),
    /// The module lacks an export the manifest needs.
    MissingExport(String),
    /// The user stopped the run.
    Stopped,
    /// The run passed its time limit.
    TimeLimit,
    /// The run used up its fuel.
    OutOfFuel,
    /// The run wrote more than it may.
    OutputLimit,
    /// The run asked for more queries than one call may run.
    TooManyQueries(u32),
    /// The plugin answered a failure status; the last line it logged, if any.
    Failed { status: i32, log: String },
    /// The module trapped or broke the ABI (a bad pointer, a missing memory…).
    Trap(String),
    /// An export was asked of a plugin without a grid to export.
    NoGrid,
    /// An export needs the `grid.read` permission.
    GridReadMissing,
    /// The exported file passed its size limit, in MiB.
    ExportTooLarge(u64),
    /// The dialog description passes its size limit.
    DialogTooLarge,
    /// The dialog description is not valid.
    DialogInvalid(String),
    /// A file of the store or of an export could not be read or written.
    Io(String),
    /// The store's state (enabled plugins, consents) could not be saved.
    SaveFailed(String),
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use PluginError as E;
        match self {
            E::ManifestJson(d) => write!(f, "manifest: {d}"),
            E::ManifestMissing => f.write_str(
                "no manifest: neither a custom section nor a .json file beside the module",
            ),
            E::InvalidId(id) => write!(f, "manifest: invalid id '{id}'"),
            E::ReservedId(id) => write!(f, "manifest: the id '{id}' is reserved"),
            E::NameMissing => f.write_str("manifest: the name is missing"),
            E::PermissionMissing(p) => write!(f, "manifest: the '{p}' permission is missing"),
            E::TitleMissing(id) => write!(f, "manifest: '{id}' has no title"),
            E::DuplicateId(id) => write!(f, "manifest: the id '{id}' is repeated"),
            E::InvalidExtension(id) => {
                write!(
                    f,
                    "manifest: the export format '{id}' has an invalid extension"
                )
            }
            E::InvalidSetting { format, setting } => write!(
                f,
                "manifest: invalid setting '{setting}' of export format '{format}'"
            ),
            E::ModuleChanged(id) => write!(
                f,
                "the module of '{id}' changed on disk since it was enabled; it is not run"
            ),
            E::IdTaken { id, kept } => {
                write!(
                    f,
                    "the id '{id}' is already used by {kept}; this module is not loaded"
                )
            }
            E::ModuleInvalid(d) => write!(f, "the module is not valid WebAssembly: {d}"),
            E::ForbiddenImport(name) => {
                write!(f, "the module imports {name}, which GoGoSql does not offer")
            }
            E::MissingExport(name) => write!(f, "the module does not export {name}"),
            E::Stopped => f.write_str(crate::host::STOPPED),
            E::TimeLimit => f.write_str("time limit exceeded"),
            E::OutOfFuel => f.write_str("the plugin ran out of its computation budget (fuel)"),
            E::OutputLimit => f.write_str("output limit exceeded"),
            E::TooManyQueries(n) => write!(f, "the plugin ran more than {n} queries in one call"),
            E::Failed { status, log } if log.is_empty() => {
                write!(f, "the plugin failed (status {status})")
            }
            E::Failed { status, log } => write!(f, "the plugin failed (status {status}): {log}"),
            E::Trap(d) => write!(f, "the plugin stopped with an error: {d}"),
            E::NoGrid => f.write_str("no grid to export"),
            E::GridReadMissing => {
                f.write_str("the plugin does not declare the grid.read permission")
            }
            E::ExportTooLarge(mib) => write!(f, "the export exceeds its size limit of {mib} MiB"),
            E::DialogTooLarge => f.write_str("the dialog description is too large"),
            E::DialogInvalid(d) => write!(f, "the dialog description is not valid: {d}"),
            E::Io(d) => f.write_str(d),
            E::SaveFailed(d) => write!(f, "the plugin settings could not be saved: {d}"),
        }
    }
}

impl std::error::Error for PluginError {}

impl From<std::io::Error> for PluginError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<PluginError> for GgsError {
    fn from(error: PluginError) -> Self {
        use PluginError as E;
        let detail = |code: &str, key: &str| ErrorDetail::new(key).code(code);
        let technical = error.to_string();
        let built = match error {
            E::ManifestJson(d) => detail("GGS-PLG-0001", "Error_PluginManifestJson").arg(d),
            E::ManifestMissing => detail("GGS-PLG-0002", "Error_PluginManifestMissing"),
            E::InvalidId(id) => detail("GGS-PLG-0003", "Error_PluginInvalidId").arg(id),
            E::ReservedId(id) => detail("GGS-PLG-0004", "Error_PluginReservedId").arg(id),
            E::NameMissing => detail("GGS-PLG-0005", "Error_PluginNameMissing"),
            E::PermissionMissing(p) => {
                detail("GGS-PLG-0006", "Error_PluginPermissionMissing").arg(p)
            }
            E::TitleMissing(id) => detail("GGS-PLG-0007", "Error_PluginTitleMissing").arg(id),
            E::DuplicateId(id) => detail("GGS-PLG-0008", "Error_PluginDuplicateId").arg(id),
            E::InvalidExtension(id) => {
                detail("GGS-PLG-0009", "Error_PluginInvalidExtension").arg(id)
            }
            E::InvalidSetting { format, setting } => {
                detail("GGS-PLG-0010", "Error_PluginInvalidSetting")
                    .arg(setting)
                    .arg(format)
            }
            E::IdTaken { id, kept } => detail("GGS-PLG-0011", "Error_PluginIdTaken")
                .arg(id)
                .arg(kept),
            E::ModuleChanged(id) => detail("GGS-PLG-0012", "Error_PluginModuleChanged").arg(id),
            E::ModuleInvalid(d) => detail("GGS-PLG-0020", "Error_PluginModuleInvalid").arg(d),
            E::ForbiddenImport(n) => detail("GGS-PLG-0021", "Error_PluginForbiddenImport").arg(n),
            E::MissingExport(n) => detail("GGS-PLG-0022", "Error_PluginMissingExport").arg(n),
            E::Stopped => detail("GGS-PLG-0030", "Error_PluginStopped"),
            E::TimeLimit => detail("GGS-PLG-0031", "Error_PluginTimeLimit"),
            E::OutOfFuel => detail("GGS-PLG-0032", "Error_PluginOutOfFuel"),
            E::OutputLimit => detail("GGS-PLG-0033", "Error_PluginOutputLimit"),
            E::TooManyQueries(n) => detail("GGS-PLG-0034", "Error_PluginTooManyQueries").arg(n),
            E::Failed { status, log } => detail("GGS-PLG-0035", "Error_PluginFailed")
                .arg(status)
                .arg(log),
            E::Trap(d) => detail("GGS-PLG-0036", "Error_PluginTrap").arg(d),
            E::NoGrid => detail("GGS-PLG-0037", "Error_PluginNoGrid"),
            E::GridReadMissing => detail("GGS-PLG-0038", "Error_PluginGridReadMissing"),
            E::ExportTooLarge(mib) => detail("GGS-PLG-0039", "Error_PluginExportTooLarge").arg(mib),
            E::DialogTooLarge => detail("GGS-PLG-0040", "Error_PluginDialogTooLarge"),
            E::DialogInvalid(d) => detail("GGS-PLG-0041", "Error_PluginDialogInvalid").arg(d),
            E::Io(d) => detail("GGS-PLG-0050", "Error_PluginIo").arg(d),
            E::SaveFailed(_) => detail("GGS-PLG-0051", "Plugins_SaveFailed"),
        };
        GgsError::detailed(built.technical(technical))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of each variant.
    fn every() -> Vec<PluginError> {
        use PluginError as E;
        let s = || "x".to_string();
        vec![
            E::ManifestJson(s()),
            E::ManifestMissing,
            E::InvalidId(s()),
            E::ReservedId(s()),
            E::NameMissing,
            E::PermissionMissing("export"),
            E::TitleMissing(s()),
            E::DuplicateId(s()),
            E::InvalidExtension(s()),
            E::InvalidSetting {
                format: s(),
                setting: s(),
            },
            E::IdTaken { id: s(), kept: s() },
            E::ModuleInvalid(s()),
            E::ForbiddenImport(s()),
            E::MissingExport(s()),
            E::Stopped,
            E::TimeLimit,
            E::OutOfFuel,
            E::OutputLimit,
            E::TooManyQueries(1),
            E::Failed {
                status: 1,
                log: s(),
            },
            E::Trap(s()),
            E::NoGrid,
            E::GridReadMissing,
            E::ExportTooLarge(1),
            E::DialogTooLarge,
            E::DialogInvalid(s()),
            E::Io(s()),
            E::SaveFailed(s()),
        ]
    }

    #[test]
    fn every_error_has_its_own_code_and_a_translated_key() {
        let files = [
            include_str!("../../gogosql-localization/resources/en.json"),
            include_str!("../../gogosql-localization/resources/it.json"),
            include_str!("../../gogosql-localization/resources/es.json"),
            include_str!("../../gogosql-localization/resources/fr.json"),
            include_str!("../../gogosql-localization/resources/de.json"),
        ];
        let mut codes = std::collections::HashSet::new();
        for error in every() {
            let GgsError::Detailed(d) = GgsError::from(error.clone()) else {
                panic!("{error:?} is not detailed");
            };
            let code = d.code.clone().unwrap_or_default();
            assert!(code.starts_with("GGS-PLG-"), "{error:?}");
            assert!(codes.insert(code), "{error:?} shares its code");
            for file in files {
                assert!(
                    file.contains(&format!("\"{}\":", d.message_key)),
                    "{} is not translated",
                    d.message_key
                );
            }
        }
    }
}

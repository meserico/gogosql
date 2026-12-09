//! Sandboxed WebAssembly plugins: manifest, capability-checked host and on-disk store.
//! See docs/development/plugin-api.md.

pub mod errors;
pub mod host;
pub mod manifest;
pub mod store;
pub mod ui;

pub use errors::PluginError;
pub use host::{
    Effects, Entry, ExportStream, Invocation, LimitedWriter, Limits, QueryFn, UiFn, export_grid,
};
pub use manifest::{CommandSpec, ExportFormatSpec, Manifest, Permission, SettingKind, SettingSpec};
pub use store::{
    Installed, PluginState, PluginStore, PreparedInstall, StateSnapshot, read_verified, same_id,
};

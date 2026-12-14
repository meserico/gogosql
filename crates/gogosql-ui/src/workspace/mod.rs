//! The workbench features: connection options and
//! safety, preferences and appearance, work sessions, Open Anything, data and source search,
//! bookmarks, local history, the lock screen and the optional assistant.
//!
//! **Command** pattern: everything here is reached through one [`AppCommand::Workbench`] variant
//! carrying a [`WorkbenchCommand`], dispatched by `crate::app::work` (which can reach the dock).

pub mod ai;
pub mod connection_form;
pub mod extensions;
pub mod file_job;
pub mod keyboard;
pub mod keymap;
pub mod mcp;
pub mod mcp_settings;
pub mod mcp_stdio;
pub mod mcp_tools;
pub mod menus;
pub mod plugins;
pub mod pref_sections;
pub mod prefs;
pub mod safety;
pub mod sessions_view;
pub mod url;

use crate::commands::AppCommand;
use crate::documents::DocumentId;
use gogosql_abstractions::{ConnectionDescriptor, MetadataNode};
use gogosql_data::Session;
use std::sync::Arc;

/// Every workbench action.
pub enum WorkbenchCommand {
    // ---- navigation (phase 10)
    OpenAnything,
    ReopenClosedTab,
    GoToTab(usize),
    NextPanel,
    FocusDocument(DocumentId),
    ToggleBookmark,
    BookmarkObject {
        session: Arc<Session>,
        node: MetadataNode,
    },
    OpenBookmark(gogosql_persistence::Bookmark),
    SearchData,
    SearchSource,
    LocalHistory,
    /// Replaces the text of an open SQL editor (local history restore).
    ReplaceEditorText(DocumentId, String),
    /// Opens a table's data with a WHERE filter (search in data).
    OpenDataFiltered {
        session: Arc<Session>,
        node: MetadataNode,
        filter: String,
    },
    /// Opens a `.sql` file (recent files of the palette, bookmarks).
    OpenPath(std::path::PathBuf, Option<usize>),

    // ---- connections (phase 1)
    /// Opens a saved connection with a password typed for this time only.
    ConnectWithPassword(ConnectionDescriptor),
    /// A connect of this saved connection will not happen (prompt cancelled, connect failed):
    /// what a restore was waiting on it for is dropped.
    ConnectAbandoned(uuid::Uuid),
    ExportConnections,
    ImportConnections,
    CopyConnectionUrl(uuid::Uuid),
    /// Puts a saved connection in a folder (the top level when empty).
    MoveConnection {
        id: uuid::Uuid,
        folder: Vec<String>,
    },
    /// Moves a saved connection into another work session (`to`), with its password; it is
    /// closed first when open.
    MoveConnectionToSession {
        id: uuid::Uuid,
        to: uuid::Uuid,
    },
    RenameConnection {
        id: uuid::Uuid,
        name: String,
    },
    /// Adds a folder (kept while empty), a subfolder when its path is nested.
    CreateFolder(Vec<String>),
    /// Renames or moves a folder: it and everything inside it (connections and folders, at
    /// any depth) go from `from` to `to`.
    MoveFolder {
        from: Vec<String>,
        to: Vec<String>,
    },
    /// Deletes a folder: at once when empty, otherwise after asking what happens to the
    /// contents ([`Self::DeleteFolderWith`]).
    DeleteFolder(Vec<String>),
    /// Deletes a folder with its contents: forgotten (`forget`) or moved to the top level, each
    /// keeping its own nesting.
    DeleteFolderWith {
        path: Vec<String>,
        forget: bool,
    },
    /// Opens or closes a folder in the trees.
    ToggleFolder(Vec<String>),
    TogglePrivacy,
    /// Lets the run with this approval key through once (see `safety::approval_key`).
    ApproveNextRun(u64),
    /// The deployment cart's "Copy to" this session (checked against its safety rules first).
    CartCopyTo(uuid::Uuid),

    // ---- work sessions
    /// Shows the work sessions page in the main area.
    ShowWorkSessions,
    /// Leaves the work sessions page for the session in front.
    HideWorkSessions,
    /// Shows the work sessions page with a session's name being edited.
    StartRenameWorkSession(uuid::Uuid),
    /// Shows the work sessions page with the "New session" card open.
    StartNewWorkSession,
    /// Shows the work sessions page asking whether to delete a session.
    ConfirmDeleteWorkSession(uuid::Uuid),
    /// Opens a work session (switching to it, or loading it when the start page was shown).
    SwitchWorkSession(uuid::Uuid),
    /// Creates a work session (an empty name picks one; no colour picks the next unused one)
    /// and opens it. A new session starts with no connections unless it copies another's.
    NewWorkSession {
        name: String,
        color: Option<crate::theme::SessionColor>,
        /// The session whose saved connections and folders the new one starts with (copied,
        /// passwords through the secret store); `None` starts empty.
        copy_from: Option<uuid::Uuid>,
    },
    SetWorkSessionColor(uuid::Uuid, crate::theme::SessionColor),
    /// Opens a work session and brings one of its tabs to the front.
    FocusWorkSessionTab(uuid::Uuid, sessions_view::TabRef),
    RenameWorkSession(uuid::Uuid, String),
    DuplicateWorkSession(uuid::Uuid),
    /// Deletes a work session; `true` once the user agreed to lose its unsaved documents.
    DeleteWorkSession(uuid::Uuid, bool),
    /// The answer to "reconnect the session's connections?".
    Reconnect {
        connections: Vec<ConnectionDescriptor>,
        remember: Option<&'static str>,
    },
    /// Quitting with open transactions: commit (true) or roll back (false) them, then quit.
    QuitResolving(bool),
    /// Quitting with unapplied grid edits: forget them, then go on quitting.
    QuitDiscardEdits,
    /// Quitting with unapplied grid edits: stop and bring this document to the front.
    QuitReviewEdits(crate::documents::DocumentId),

    // ---- lock (phase 11)
    Lock,
    Unlocked,

    // ---- assistant (phase 12)
    ShowAssistant,

    // ---- extensions
    /// Runs the external tool at this index of the preferences.
    RunExternalTool(usize),
    /// Runs a command or export format of an enabled plugin.
    RunPlugin {
        plugin: String,
        entry: gogosql_plugins::Entry,
    },
    /// The user's answer to a plugin asking to query a connection; `then` runs once allowed.
    PluginConsent {
        plugin: String,
        connection: String,
        allow: bool,
        then: Option<gogosql_plugins::Entry>,
    },

    // ---- preferences
    SettingsChanged,
}

impl WorkbenchCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::OpenAnything => "OpenAnything",
            Self::ReopenClosedTab => "ReopenClosedTab",
            Self::GoToTab(_) => "GoToTab",
            Self::NextPanel => "NextPanel",
            Self::FocusDocument(_) => "FocusDocument",
            Self::ToggleBookmark => "ToggleBookmark",
            Self::BookmarkObject { .. } => "BookmarkObject",
            Self::OpenBookmark(_) => "OpenBookmark",
            Self::SearchData => "SearchData",
            Self::SearchSource => "SearchSource",
            Self::LocalHistory => "LocalHistory",
            Self::ReplaceEditorText(..) => "ReplaceEditorText",
            Self::OpenPath(..) => "OpenPath",
            Self::OpenDataFiltered { .. } => "OpenDataFiltered",
            Self::ConnectWithPassword(_) => "ConnectWithPassword",
            Self::ConnectAbandoned(_) => "ConnectAbandoned",
            Self::ExportConnections => "ExportConnections",
            Self::ImportConnections => "ImportConnections",
            Self::CopyConnectionUrl(_) => "CopyConnectionUrl",
            Self::MoveConnection { .. } => "MoveConnection",
            Self::MoveConnectionToSession { .. } => "MoveConnectionToSession",
            Self::RenameConnection { .. } => "RenameConnection",
            Self::CreateFolder(_) => "CreateFolder",
            Self::MoveFolder { .. } => "MoveFolder",
            Self::DeleteFolder(_) => "DeleteFolder",
            Self::DeleteFolderWith { .. } => "DeleteFolderWith",
            Self::ToggleFolder(_) => "ToggleFolder",
            Self::TogglePrivacy => "TogglePrivacy",
            Self::ApproveNextRun(_) => "ApproveNextRun",
            Self::CartCopyTo(_) => "CartCopyTo",
            Self::ShowWorkSessions => "ShowWorkSessions",
            Self::HideWorkSessions => "HideWorkSessions",
            Self::StartRenameWorkSession(_) => "StartRenameWorkSession",
            Self::StartNewWorkSession => "StartNewWorkSession",
            Self::ConfirmDeleteWorkSession(_) => "ConfirmDeleteWorkSession",
            Self::SetWorkSessionColor(..) => "SetWorkSessionColor",
            Self::FocusWorkSessionTab(..) => "FocusWorkSessionTab",
            Self::SwitchWorkSession(_) => "SwitchWorkSession",
            Self::NewWorkSession { .. } => "NewWorkSession",
            Self::RenameWorkSession(..) => "RenameWorkSession",
            Self::DuplicateWorkSession(_) => "DuplicateWorkSession",
            Self::DeleteWorkSession(..) => "DeleteWorkSession",
            Self::Reconnect { .. } => "Reconnect",
            Self::QuitResolving(_) => "QuitResolving",
            Self::QuitDiscardEdits => "QuitDiscardEdits",
            Self::QuitReviewEdits(_) => "QuitReviewEdits",
            Self::Lock => "Lock",
            Self::Unlocked => "Unlocked",
            Self::ShowAssistant => "ShowAssistant",
            Self::RunExternalTool(_) => "RunExternalTool",
            Self::RunPlugin { .. } => "RunPlugin",
            Self::PluginConsent { .. } => "PluginConsent",
            Self::SettingsChanged => "SettingsChanged",
        }
    }

    pub fn into_command(self) -> AppCommand {
        AppCommand::Workbench(self)
    }
}

/// Shorthand: `wb(WorkbenchCommand::Lock)`.
pub fn wb(command: WorkbenchCommand) -> AppCommand {
    AppCommand::Workbench(command)
}

/// Whether the interface hides hosts, ports, user names and connection names right now.
pub fn privacy(state: &crate::state::AppState) -> bool {
    state.settings.ext.privacy_mode || prefs::privacy()
}

/// The mask shown in place of a hidden value.
pub const PRIVACY_MASK: &str = "•••••";

/// The connection parameters privacy mode hides: where the server is and who logs in.
pub const PRIVATE_PARAMETERS: &[&str] = &[
    "Host",
    "Port",
    "Username",
    "User",
    "Server",
    "DataSource",
    "Dsn",
    "ServiceName",
    "Database",
];

/// `text` as the interface may show it.
pub fn private_text(state: &crate::state::AppState, text: &str) -> String {
    if privacy(state) && !text.is_empty() {
        PRIVACY_MASK.into()
    } else {
        text.to_string()
    }
}

/// A bookmark's label and connection name as the interface may show them (both masked in
/// privacy mode, the connection with its id tag like [`connection_name`]): the one rule the
/// bookmarks panel and Open Anything share.
pub fn bookmark_names(
    state: &crate::state::AppState,
    bookmark: &gogosql_persistence::Bookmark,
) -> (String, String) {
    (
        private_text(state, &bookmark.label),
        // The mask with the connection's id tag, as every other list shows it.
        match bookmark.connection_id {
            Some(id) => masked_name(&bookmark.connection_name, &id, privacy(state)),
            None => private_text(state, &bookmark.connection_name),
        },
    )
}

/// A connection's name as the interface may show it: in privacy mode the name is replaced by
/// the mask followed by a short tag taken from the connection's id, so connections stay
/// distinguishable in lists without revealing anything.
pub fn connection_name(descriptor: &gogosql_abstractions::ConnectionDescriptor) -> String {
    stored_connection_name(&descriptor.display_name, &descriptor.id)
}

/// [`connection_name`] for a name stored apart from its descriptor (history entries).
pub fn stored_connection_name(name: &str, id: &uuid::Uuid) -> String {
    masked_name(name, id, prefs::privacy())
}

fn masked_name(name: &str, id: &uuid::Uuid, privacy: bool) -> String {
    if !privacy {
        return name.to_string();
    }
    let tag = id.simple().to_string();
    format!("{PRIVACY_MASK} {}", &tag[..4])
}

/// `text` with the connection's host, port, user name and target replaced by the mask when
/// privacy mode is on (used on server messages, titles and tooltips that quote them).
pub fn redact(descriptor: &gogosql_abstractions::ConnectionDescriptor, text: &str) -> String {
    redact_with(descriptor, text, prefs::privacy())
}

fn redact_with(
    descriptor: &gogosql_abstractions::ConnectionDescriptor,
    text: &str,
    privacy: bool,
) -> String {
    if !privacy {
        return text.to_string();
    }
    let mut values: Vec<&str> = PRIVATE_PARAMETERS
        .iter()
        .filter_map(|k| descriptor.parameters.get(*k))
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .collect();
    if !descriptor.display_name.is_empty() {
        values.push(&descriptor.display_name);
    }
    // Longest first, so a host is not half-replaced by a port that is a substring of it.
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let mut out = text.to_string();
    for v in values {
        if out.contains(v) {
            out = replace_whole(&out, v, PRIVACY_MASK);
        }
    }
    out
}

/// `text` with each occurrence of `value` that stands on its own (no letter, digit or `_` right
/// before or after it) replaced: a port "1" or a database "db" is masked where it is quoted,
/// not inside every word that contains it.
fn replace_whole(text: &str, value: &str, mask: &str) -> String {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in text.match_indices(value) {
        if at < last {
            continue;
        }
        let before = text[..at].chars().next_back();
        let after = text[at + value.len()..].chars().next();
        if word(before) || word(after) {
            continue;
        }
        out.push_str(&text[last..at]);
        out.push_str(mask);
        last = at + value.len();
    }
    out.push_str(&text[last..]);
    out
}

/// `text` with the hosts, ports, user names and names of every open connection masked when
/// privacy mode is on (server messages quote them).
pub fn redact_sessions(state: &crate::state::AppState, text: &str) -> String {
    if !privacy(state) {
        return text.to_string();
    }
    state.sessions().iter().fold(text.to_string(), |acc, s| {
        redact_with(s.descriptor(), &acc, true)
    })
}

/// A parameter value as the interface may show it.
pub fn private_parameter(name: &str, value: &str) -> String {
    if prefs::privacy() && !value.is_empty() && PRIVATE_PARAMETERS.contains(&name) {
        PRIVACY_MASK.into()
    } else {
        value.to_string()
    }
}

/// Where the frame publishes the unbounded writes of the editor in front (one-based lines).
pub const UNBOUNDED_KEY: &str = "gogosql_unbounded_writes";

#[cfg(test)]
mod privacy_tests {
    use super::*;

    fn descriptor() -> gogosql_abstractions::ConnectionDescriptor {
        let mut d = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::nil(),
            display_name: "prod".into(),
            provider_id: gogosql_abstractions::ProviderId::new("PostgreSql"),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        d.parameters.insert("Host".into(), "db.example.com".into());
        d.parameters.insert("Port".into(), "5432".into());
        d.parameters.insert("Username".into(), "alice".into());
        d
    }

    #[test]
    fn masked_name_hides_the_name_but_keeps_a_tag() {
        let id = uuid::Uuid::nil();
        assert_eq!(masked_name("prod", &id, false), "prod");
        assert_eq!(
            masked_name("prod", &id, true),
            format!("{PRIVACY_MASK} 0000")
        );
    }

    #[test]
    fn bookmark_connections_keep_their_tag_in_privacy_mode() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = crate::documents::test_support::state(dir.path());
        state.settings.ext.privacy_mode = true;
        let id = uuid::Uuid::nil();
        let bookmark = gogosql_persistence::Bookmark {
            label: "orders".into(),
            connection_id: Some(id),
            connection_name: "prod".into(),
            ..Default::default()
        };
        let (label, connection) = bookmark_names(&state, &bookmark);
        assert_eq!(label, PRIVACY_MASK);
        assert_eq!(connection, masked_name("prod", &id, true));
        let without_id = gogosql_persistence::Bookmark {
            connection_id: None,
            ..bookmark
        };
        assert_eq!(bookmark_names(&state, &without_id).1, PRIVACY_MASK);
    }

    #[test]
    fn redact_hides_host_port_and_user() {
        let d = descriptor();
        let text = "alice@db.example.com:5432 (prod)";
        assert_eq!(redact_with(&d, text, false), text);
        let out = redact_with(&d, text, true);
        assert!(!out.contains("alice") && !out.contains("example") && !out.contains("5432"));
        assert!(!out.contains("prod"));
    }

    #[test]
    fn short_values_are_masked_only_as_whole_words() {
        let mut d = descriptor();
        d.display_name = "db".into();
        d.parameters.insert("Port".into(), "1".into());
        let out = redact_with(&d, "database db on port 1 (v1.15)", true);
        assert_eq!(
            out,
            format!("database {PRIVACY_MASK} on port {PRIVACY_MASK} (v1.15)")
        );
    }
}

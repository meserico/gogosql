//! The preferences beyond the original five, kept in one nested object of the settings file so
//! the original five keep their place and an older build ignores the rest.

use crate::connection_options::EnvironmentRules;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A named arrangement of the tool panels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelLayout {
    pub name: String,
    /// The dock as the interface writes it (the same text as the layout file).
    pub dock: String,
}

/// Which theme the window paints with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [Self; 3] = [Self::Dark, Self::Light, Self::System];
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "Settings_ThemeSystem",
            Self::Light => "Settings_ThemeLight",
            Self::Dark => "Settings_ThemeDark",
        }
    }
}

/// How the side panel arranges connections and their catalogue (the Strategy the explorer
/// draws with; every layout shows the same shared tree model).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ExplorerLayout {
    /// Separate Connections and Object explorer panels.
    #[default]
    Default,
    /// One tree: user folders, connections, then each connection's objects.
    Unified,
    /// One collapsible header per connection with its tree inside.
    Grouped,
    /// A drop-down of the active connection above its tree.
    Selector,
    /// Miller columns: connection, then each level, with the object's details below.
    Columns,
    /// One tab per open connection above its tree.
    Tabs,
}

impl ExplorerLayout {
    pub const ALL: [Self; 6] = [
        Self::Default,
        Self::Unified,
        Self::Grouped,
        Self::Selector,
        Self::Columns,
        Self::Tabs,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Self::Default => "ExplorerLayout_Default",
            Self::Unified => "ExplorerLayout_Unified",
            Self::Grouped => "ExplorerLayout_Grouped",
            Self::Selector => "ExplorerLayout_Selector",
            Self::Columns => "ExplorerLayout_Columns",
            Self::Tabs => "ExplorerLayout_Tabs",
        }
    }
}

/// The AI service the assistant talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AiProvider {
    #[default]
    Anthropic,
    OpenAiCompatible,
    Ollama,
}

impl AiProvider {
    pub const ALL: [Self; 3] = [Self::Anthropic, Self::OpenAiCompatible, Self::Ollama];
    pub fn label(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic",
            Self::OpenAiCompatible => "OpenAI-compatible",
            Self::Ollama => "Ollama",
        }
    }
    pub fn default_url(self) -> &'static str {
        match self {
            Self::Anthropic => "https://api.anthropic.com",
            Self::OpenAiCompatible => "https://api.openai.com/v1",
            Self::Ollama => "http://localhost:11434",
        }
    }
}

/// The optional assistant. The API key is never here: it lives in the system keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AiSettings {
    pub enabled: bool,
    pub provider: AiProvider,
    pub base_url: String,
    pub model: String,
    /// Table and column names are sent with a question only when this is on.
    pub send_schema: bool,
    /// Generated statements that only read run without asking.
    pub auto_run_reads: bool,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: AiProvider::Anthropic,
            base_url: String::new(),
            model: String::new(),
            send_schema: false,
            auto_run_reads: false,
        }
    }
}

/// The built-in MCP server (Model Context Protocol), off by default. The access token is never
/// here: it lives in the system keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct McpSettings {
    /// What MCP clients may do; `Disabled` (the default) keeps the server off.
    pub mode: crate::McpMode,
    /// The powers of the Custom mode (a preset's powers when Custom was picked).
    pub custom_powers: crate::McpPowers,
    /// Lets clients run stored procedures (and anonymous blocks, dynamic SQL) when they hold
    /// the powers those need. Off: procedures are refused in every mode, Administrator included.
    pub allow_procedures: bool,
    pub port: u16,
    /// Listen on every interface instead of 127.0.0.1 only.
    pub allow_remote: bool,
    /// Rows returned by one query at most.
    pub max_rows: usize,
    /// Connections (names or ids) MCP clients may use; empty allows every connection.
    pub allowed_connections: Vec<String>,
}

impl McpSettings {
    /// Whether the server may run at all.
    pub fn enabled(&self) -> bool {
        self.mode != crate::McpMode::Disabled
    }
    /// The powers in force.
    pub fn powers(&self) -> crate::McpPowers {
        match self.mode {
            crate::McpMode::Custom => self.custom_powers,
            m => m.preset(),
        }
    }
    /// Switches the mode; picking Custom starts from the powers in force.
    pub fn set_mode(&mut self, mode: crate::McpMode) {
        if mode == crate::McpMode::Custom && self.mode != crate::McpMode::Custom {
            self.custom_powers = self.powers();
        }
        self.mode = mode;
    }
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            mode: crate::McpMode::Disabled,
            custom_powers: crate::McpPowers::EMPTY,
            allow_procedures: false,
            port: 7431,
            allow_remote: false,
            max_rows: 500,
            allowed_connections: Vec::new(),
        }
    }
}

/// Where an external tool's output goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ToolOutput {
    /// A new SQL editor holding the text.
    #[default]
    Editor,
    /// A grid: the output read as CSV (first line = header).
    Grid,
    /// A notification only.
    Notification,
}

impl ToolOutput {
    pub const ALL: [Self; 3] = [Self::Editor, Self::Grid, Self::Notification];
    pub fn key(self) -> &'static str {
        match self {
            Self::Editor => "Tools_OutputEditor",
            Self::Grid => "Tools_OutputGrid",
            Self::Notification => "Tools_OutputNotification",
        }
    }
}

/// A user-defined tool: an external program run with arguments in which `${connection}`,
/// `${database}`, `${host}`, `${user}`, `${selection}`, `${file}` and `${text}` are replaced.
/// No shell is involved: the program is started directly with the argument list, so values
/// cannot inject further commands.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExternalTool {
    pub name: String,
    pub program: String,
    /// One argument per line.
    pub arguments: String,
    pub working_directory: String,
    /// The editor's selection (or whole text) is written to the program's standard input.
    pub selection_to_stdin: bool,
    pub output: ToolOutput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExtendedSettings {
    // ---- appearance
    pub theme: ThemeChoice,
    pub high_contrast: bool,
    /// Every interface animation takes no time (dialogs, toasts, hovers, reveals).
    pub reduce_motion: bool,
    /// Zoom of the whole interface (1.0 = 100 %).
    pub ui_scale: f32,
    /// A TTF/OTF file used for SQL text instead of the bundled monospace font; empty for that one.
    pub editor_font_file: String,
    /// How the explorer panel arranges connections and objects.
    pub explorer_layout: ExplorerLayout,
    /// The Welcome dialog (choosing the explorer layout) was shown once. Absent from settings
    /// saved before it existed, so existing profiles see it once too.
    pub welcome_shown: bool,
    /// The colours last chosen in the colour picker, newest first (at most a row of them).
    pub recent_colors: Vec<[u8; 3]>,
    // ---- editor
    pub tab_width: usize,
    pub insert_spaces: bool,
    pub word_wrap: bool,
    pub auto_complete: bool,
    /// Tables and qualified columns the connection's catalogue does not know are underlined
    /// while typing.
    pub flag_unknown_names: bool,
    // ---- results
    /// chrono format of date-times in the grid; empty keeps the engine's text.
    pub date_format: String,
    pub thousands_separator: bool,
    pub null_text: String,
    pub zebra_rows: bool,
    /// Every result of a run one under the other, instead of a tab each.
    pub stack_results: bool,
    /// The arrangements of the tool panels the user saved, by name.
    pub panel_layouts: Vec<PanelLayout>,
    pub color_by_type: bool,
    // ---- execution
    /// 0 = no timeout.
    pub statement_timeout_seconds: u32,
    /// Warn about UPDATE / DELETE without WHERE while typing and before running.
    pub warn_unbounded_writes: bool,
    // ---- keyboard: command id -> shortcut text ("Ctrl+Shift+P"); empty text = unbound.
    pub shortcuts: BTreeMap<String, String>,
    // ---- safety defaults per environment
    pub environments: EnvironmentRules,
    // ---- history and privacy
    /// Statements carrying a password are not kept in the history at all.
    pub history_skip_secrets: bool,
    /// Hides hosts, ports and user names in the interface (presentations).
    pub privacy_mode: bool,
    // ---- work sessions
    /// Remembered answer to "reconnect the session's connections?": "", "all", "none".
    pub reconnect_answer: String,
    // ---- lock
    /// Salted SHA-256 of the PIN, `salt$hex`; empty = no PIN.
    pub lock_pin_hash: String,
    /// Lock after this many idle minutes (0 = never; needs a PIN).
    pub lock_after_minutes: u32,
    /// Disconnect every session after this many idle minutes (0 = never).
    pub disconnect_after_minutes: u32,
    // ---- assistant
    pub ai: AiSettings,
    // ---- built-in MCP server
    pub mcp: McpSettings,
    // ---- extensions: external tools
    pub external_tools: Vec<ExternalTool>,
    // ---- updates
    pub updates: UpdateSettings,
}

/// Updates from the application's releases.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateSettings {
    /// Look for a newer release when the app starts.
    pub check_on_start: bool,
    /// A version the user chose to skip: the start-up check does not offer it.
    pub skipped_version: String,
    /// The version that ran last, so the first start of a new one says it was updated.
    pub last_run_version: String,
    /// A version whose update failed: the next start offers to retry it.
    pub failed_version: String,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check_on_start: true,
            skipped_version: String::new(),
            last_run_version: String::new(),
            failed_version: String::new(),
        }
    }
}

impl Default for ExtendedSettings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            high_contrast: false,
            reduce_motion: false,
            ui_scale: 1.0,
            editor_font_file: String::new(),
            explorer_layout: ExplorerLayout::Default,
            welcome_shown: false,
            recent_colors: Vec::new(),
            tab_width: 4,
            insert_spaces: true,
            word_wrap: false,
            auto_complete: true,
            flag_unknown_names: true,
            date_format: String::new(),
            thousands_separator: false,
            null_text: "NULL".into(),
            zebra_rows: true,
            stack_results: false,
            panel_layouts: Vec::new(),
            color_by_type: false,
            statement_timeout_seconds: 60,
            warn_unbounded_writes: true,
            shortcuts: BTreeMap::new(),
            environments: EnvironmentRules::default(),
            history_skip_secrets: true,
            privacy_mode: false,
            reconnect_answer: String::new(),
            lock_pin_hash: String::new(),
            lock_after_minutes: 0,
            disconnect_after_minutes: 0,
            ai: AiSettings::default(),
            mcp: McpSettings::default(),
            external_tools: Vec::new(),
            updates: UpdateSettings::default(),
        }
    }
}

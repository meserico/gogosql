//! The permission model of the built-in MCP server: a mode (a preset, or Custom) decides which
//! powers an MCP client holds; each statement and each tool needs a set of powers. Powers are a
//! 64-bit set so checking one statement costs a mask, not an allocation.

use serde::{Deserialize, Serialize};

/// How much an MCP client may do. `Disabled` keeps both transports from starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum McpMode {
    #[default]
    Disabled,
    ReadOnly,
    ReadWrite,
    Administrator,
    Custom,
}

impl McpMode {
    pub const ALL: [Self; 5] = [
        Self::Disabled,
        Self::ReadOnly,
        Self::ReadWrite,
        Self::Administrator,
        Self::Custom,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Disabled => "Mcp_ModeDisabled",
            Self::ReadOnly => "Mcp_ModeReadOnly",
            Self::ReadWrite => "Mcp_ModeReadWrite",
            Self::Administrator => "Mcp_ModeAdministrator",
            Self::Custom => "Mcp_ModeCustom",
        }
    }

    /// The powers of a preset; `Custom` has none of its own (its powers are stored).
    pub fn preset(self) -> McpPowers {
        use McpPower::*;
        match self {
            Self::Disabled | Self::Custom => McpPowers::EMPTY,
            Self::ReadOnly => McpPowers::of(&[ReadData, ReadMetadata]),
            Self::ReadWrite => McpPowers::of(&[
                ReadData,
                ReadMetadata,
                Insert,
                Update,
                Delete,
                Merge,
                Truncate,
                Create,
                Alter,
                Drop,
                ExecuteFunctions,
                Transactions,
                RowLocking,
            ]),
            Self::Administrator => McpPowers::ALL,
        }
    }
}

/// The engines whose destructive operations have their own powers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpEngineGroup {
    PostgreSql,
    SqlServer,
    MySql,
    Oracle,
    Sqlite,
    DuckDb,
    Odbc,
}

impl McpEngineGroup {
    pub const ALL: [Self; 7] = [
        Self::PostgreSql,
        Self::SqlServer,
        Self::MySql,
        Self::Oracle,
        Self::Sqlite,
        Self::DuckDb,
        Self::Odbc,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::PostgreSql => "PostgreSQL",
            Self::SqlServer => "SQL Server",
            Self::MySql => "MySQL / MariaDB",
            Self::Oracle => "Oracle",
            Self::Sqlite => "SQLite",
            Self::DuckDb => "DuckDB",
            Self::Odbc => "ODBC",
        }
    }
}

macro_rules! powers {
    ($( $name:ident = $bit:literal, $key:literal, $group:expr ;)*) => {
        /// One thing an MCP client may be allowed to do.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum McpPower { $($name),* }

        impl McpPower {
            pub const ALL: &'static [Self] = &[$(Self::$name),*];
            const fn bit(self) -> u8 { match self { $(Self::$name => $bit),* } }
            /// The localization key of its label.
            pub fn key(self) -> &'static str { match self { $(Self::$name => $key),* } }
            /// The engine an engine-specific power belongs to; `None` for the general ones.
            pub fn engine(self) -> Option<McpEngineGroup> { match self { $(Self::$name => $group),* } }
        }
    };
}

use McpEngineGroup as G;
powers! {
    ReadData = 0, "Mcp_PowerReadData", None;
    ReadMetadata = 1, "Mcp_PowerReadMetadata", None;
    Insert = 2, "Mcp_PowerInsert", None;
    Update = 3, "Mcp_PowerUpdate", None;
    Delete = 4, "Mcp_PowerDelete", None;
    Merge = 5, "Mcp_PowerMerge", None;
    Truncate = 6, "Mcp_PowerTruncate", None;
    Create = 7, "Mcp_PowerCreate", None;
    Alter = 8, "Mcp_PowerAlter", None;
    Drop = 9, "Mcp_PowerDrop", None;
    Security = 10, "Mcp_PowerSecurity", None;
    ExecuteFunctions = 11, "Mcp_PowerFunctions", None;
    Transactions = 12, "Mcp_PowerTransactions", None;
    Files = 13, "Mcp_PowerFiles", None;
    BackupRestore = 14, "Mcp_PowerBackup", None;
    Sessions = 15, "Mcp_PowerSessions", None;
    Maintenance = 16, "Mcp_PowerMaintenance", None;
    ServerConfig = 17, "Mcp_PowerServerConfig", None;
    RowLocking = 18, "Mcp_PowerRowLocking", None;
    PgDropDatabase = 20, "Mcp_EpDropDatabase", Some(G::PostgreSql);
    PgAlterSystem = 21, "Mcp_EpAlterSystem", Some(G::PostgreSql);
    PgTerminateBackend = 22, "Mcp_EpPgTerminate", Some(G::PostgreSql);
    PgCopyProgram = 23, "Mcp_EpPgCopyProgram", Some(G::PostgreSql);
    MsDropDatabase = 24, "Mcp_EpDropDatabase", Some(G::SqlServer);
    MsShutdown = 25, "Mcp_EpShutdown", Some(G::SqlServer);
    MsDbccWrite = 26, "Mcp_EpDbccWrite", Some(G::SqlServer);
    MsXpCmdshell = 27, "Mcp_EpXpCmdshell", Some(G::SqlServer);
    MsSpConfigure = 28, "Mcp_EpSpConfigure", Some(G::SqlServer);
    MsBackupRestore = 29, "Mcp_EpBackupRestore", Some(G::SqlServer);
    MyDropDatabase = 30, "Mcp_EpDropDatabase", Some(G::MySql);
    MySetGlobal = 31, "Mcp_EpSetGlobal", Some(G::MySql);
    MyLoadData = 32, "Mcp_EpLoadData", Some(G::MySql);
    MyFlush = 33, "Mcp_EpFlush", Some(G::MySql);
    MyKill = 34, "Mcp_EpKill", Some(G::MySql);
    OraDropUserCascade = 35, "Mcp_EpDropUserCascade", Some(G::Oracle);
    OraPurge = 36, "Mcp_EpPurge", Some(G::Oracle);
    OraFlashback = 37, "Mcp_EpFlashback", Some(G::Oracle);
    OraAlterSystem = 38, "Mcp_EpAlterSystem", Some(G::Oracle);
    OraShutdown = 39, "Mcp_EpShutdown", Some(G::Oracle);
    LiteAttach = 40, "Mcp_EpAttach", Some(G::Sqlite);
    LiteVacuumInto = 41, "Mcp_EpVacuumInto", Some(G::Sqlite);
    LitePragmaWrite = 42, "Mcp_EpPragmaWrite", Some(G::Sqlite);
    DuckAttach = 43, "Mcp_EpAttach", Some(G::DuckDb);
    DuckCopyTo = 44, "Mcp_EpCopyTo", Some(G::DuckDb);
    DuckExtensions = 45, "Mcp_EpExtensions", Some(G::DuckDb);
    DuckFileWrite = 46, "Mcp_EpFileWrite", Some(G::DuckDb);
    OdbcGeneric = 47, "Mcp_EpOdbcGeneric", Some(G::Odbc);
}

/// A set of powers (a bit set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct McpPowers(pub u64);

impl McpPowers {
    pub const EMPTY: Self = Self(0);
    pub const ALL: Self = Self({
        let mut bits = 0u64;
        let mut i = 0;
        while i < McpPower::ALL.len() {
            bits |= 1 << McpPower::ALL[i].bit();
            i += 1;
        }
        bits
    });
    /// The general powers (no engine-specific ones): what dynamic SQL needs.
    pub const GENERAL: Self = Self((1 << 19) - 1);

    pub fn of(powers: &[McpPower]) -> Self {
        powers.iter().fold(Self::EMPTY, |s, p| s.with(*p))
    }
    pub const fn with(self, p: McpPower) -> Self {
        Self(self.0 | (1 << p.bit()))
    }
    pub fn set(&mut self, p: McpPower, on: bool) {
        if on {
            self.0 |= 1 << p.bit();
        } else {
            self.0 &= !(1 << p.bit());
        }
    }
    pub const fn has(self, p: McpPower) -> bool {
        self.0 & (1 << p.bit()) != 0
    }
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// The powers of `self` that `granted` lacks, in declaration order.
    pub fn missing(self, granted: Self) -> impl Iterator<Item = McpPower> {
        let lacking = self.0 & !granted.0;
        McpPower::ALL
            .iter()
            .copied()
            .filter(move |p| lacking & (1 << p.bit()) != 0)
    }
    pub fn iter(self) -> impl Iterator<Item = McpPower> {
        McpPower::ALL.iter().copied().filter(move |p| self.has(*p))
    }
    /// Whether any power that changes data, schema or the server is in the set.
    pub fn can_write(self) -> bool {
        self.iter().any(McpPower::writes)
    }
}

impl McpPower {
    /// Whether the power lets a statement change something (data, schema, server, files).
    pub fn writes(self) -> bool {
        !matches!(
            self,
            Self::ReadData | Self::ReadMetadata | Self::ExecuteFunctions | Self::RowLocking
        )
    }
}

impl Serialize for McpPowers {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for McpPowers {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Unknown names (a power a newer build added) are dropped: fail closed.
        let names = Vec::<serde_json::Value>::deserialize(d)?;
        Ok(Self::of(
            &names
                .into_iter()
                .filter_map(|v| serde_json::from_value::<McpPower>(v).ok())
                .collect::<Vec<_>>(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_nest() {
        let ro = McpMode::ReadOnly.preset();
        let rw = McpMode::ReadWrite.preset();
        let admin = McpMode::Administrator.preset();
        assert!(McpMode::Disabled.preset().is_empty());
        assert!(rw.contains(ro) && admin.contains(rw));
        assert!(ro.has(McpPower::ReadData) && ro.has(McpPower::ReadMetadata));
        assert!(!ro.can_write());
        assert!(rw.can_write());
        for p in [McpPower::Insert, McpPower::Drop, McpPower::Transactions] {
            assert!(rw.has(p));
        }
        for p in [
            McpPower::Security,
            McpPower::BackupRestore,
            McpPower::PgDropDatabase,
        ] {
            assert!(!rw.has(p) && admin.has(p));
        }
        assert_eq!(admin, McpPowers::ALL);
        assert!(McpPowers::ALL.contains(McpPowers::GENERAL));
        assert!(rw.has(McpPower::RowLocking) && !ro.has(McpPower::RowLocking));
        assert!(McpPowers::GENERAL.has(McpPower::RowLocking));
    }

    #[test]
    fn missing_and_serde() {
        let need = McpPowers::of(&[McpPower::ReadData, McpPower::Drop]);
        let got: Vec<_> = need.missing(McpMode::ReadOnly.preset()).collect();
        assert_eq!(got, vec![McpPower::Drop]);
        let json = serde_json::to_string(&need).unwrap();
        assert_eq!(json, r#"["ReadData","Drop"]"#);
        let back: McpPowers = serde_json::from_str(r#"["Drop","Nope","ReadData"]"#).unwrap();
        assert_eq!(back, need);
    }

    #[test]
    fn custom_starts_from_the_current_preset() {
        let mut s = crate::McpSettings::default();
        assert!(!s.enabled() && s.powers().is_empty());
        s.set_mode(McpMode::ReadWrite);
        s.set_mode(McpMode::Custom);
        assert_eq!(s.powers(), McpMode::ReadWrite.preset());
        s.custom_powers.set(McpPower::Drop, false);
        s.set_mode(McpMode::Custom);
        assert!(
            !s.powers().has(McpPower::Drop),
            "re-picking Custom keeps the edits"
        );
        s.set_mode(McpMode::ReadOnly);
        assert_eq!(s.powers(), McpMode::ReadOnly.preset());
    }

    #[test]
    fn engine_powers_are_grouped() {
        assert_eq!(McpPower::ReadData.engine(), None);
        assert_eq!(
            McpPower::MsXpCmdshell.engine(),
            Some(McpEngineGroup::SqlServer)
        );
        for g in McpEngineGroup::ALL {
            assert!(McpPower::ALL.iter().any(|p| p.engine() == Some(g)));
        }
    }
}

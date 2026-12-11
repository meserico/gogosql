; GoGoSql installer for Windows (Inno Setup 7).
;
; Build the application first, then compile this script:
;   cargo build --release -p gogosql-app
;   "C:\Program Files\Inno Setup 7\ISCC.exe" installer\windows\gogosql.iss
; The installer is written to artifacts\installer\.
;
; Fonts, icons and strings are embedded in the executable. Release builds link DuckDB
; dynamically, so duckdb.dll ships next to it: pass /DDuckDbDll=path\to\duckdb.dll (the CI does).
; Oracle still needs Instant Client at run time, as before.

#define Product    "GoGoSql"
#define Publisher  "GoGoSql"
#define Executable "gogosql.exe"
#define Root       AddBackslash(SourcePath) + "..\.."
; The Rust executable carries no version resource; keep this in step with Cargo.toml's
; workspace version, or pass /DVersion=x.y.z to ISCC.
#ifndef Binary
  #define Binary   Root + "\target\release\" + Executable
#endif
#ifndef Version
  #define Version  "0.10.0"
#endif
; Windows version resources take numbers only: a pre-release suffix (1.2.0-rc.1) is dropped
; there, while the file name and the displayed version keep it.
#if Pos("-", Version) > 0
  #define NumericVersion Copy(Version, 1, Pos("-", Version) - 1)
#else
  #define NumericVersion Version
#endif

[Setup]
; Same uninstall key name as the earlier NSIS installer, so an upgrade replaces it in
; "Installed apps" instead of listing GoGoSql twice.
AppId={#Product}
AppName={#Product}
AppVersion={#Version}
AppVerName={#Product} {#Version}
AppPublisher={#Publisher}
DefaultDirName={autopf}\{#Product}
DefaultGroupName={#Product}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\gogosql.ico
UninstallDisplayName={#Product}
SetupIconFile={#Root}\crates\gogosql-ui\assets\gogosql.ico
LicenseFile={#Root}\LICENSE
OutputDir={#Root}\artifacts\installer
OutputBaseFilename=GoGoSql-{#Version}-x64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
; A running GoGoSql holds its executable open; ask to close it rather than half-replace it.
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#NumericVersion}
VersionInfoProductName={#Product}
VersionInfoDescription={#Product} Setup
ShowLanguageDialog=auto

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Binary}"; DestDir: "{app}"; Flags: ignoreversion
#ifdef DuckDbDll
Source: "{#DuckDbDll}"; DestDir: "{app}"; Flags: ignoreversion
#endif
Source: "{#Root}\crates\gogosql-ui\assets\gogosql.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#Product}"; Filename: "{app}\{#Executable}"; IconFilename: "{app}\gogosql.ico"
Name: "{autodesktop}\{#Product}"; Filename: "{app}\{#Executable}"; IconFilename: "{app}\gogosql.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\{#Executable}"; Description: "{cm:LaunchProgram,{#Product}}"; Flags: nowait postinstall skipifsilent
; The in-app updater runs this installer with /SILENT ... /RELAUNCH=1: GoGoSql starts again at the
; end, as the user who started the update (not elevated).
Filename: "{app}\{#Executable}"; Flags: nowait runasoriginaluser; Check: RelaunchRequested

; User data (connections, settings, history, logs) lives in the user's profile and is kept on
; uninstall, as earlier installers did.

[Code]
// True when the in-app updater started the installer (/RELAUNCH=1).
function RelaunchRequested: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

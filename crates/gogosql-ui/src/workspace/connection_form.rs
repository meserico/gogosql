//! The connection editor's extra sections: appearance and folder, URL, SSH tunnel, SOCKS proxy,
//! SSL files, session options (start-up SQL, default schema, keep-alive, reconnect, password
//! source) and per-connection safety overrides. Everything is a dotted parameter of the
//! descriptor, so the store format does not change; the secrets among them go to the keychain.
//! Each group is one tab of the connection editor's sidebar.

use crate::i18n::t;
use crate::overlays::panes::{LABEL_WIDTH, card};
use egui::Ui;
use gogosql_abstractions::connection_options::{
    self as o, ConfirmStatements, PasswordSource, ReconnectPolicy, SshAuth,
};
use std::collections::BTreeMap;

type Values = BTreeMap<String, String>;

fn get<'a>(v: &'a Values, k: &str) -> &'a str {
    v.get(k).map(String::as_str).unwrap_or("")
}

/// The label column of a form row: left-aligned, as wide as every other label, wrapping onto a
/// second line instead of pushing the row (and the card) wider than the dialog.
fn field_label(ui: &mut Ui, label: &str) {
    ui.allocate_ui_with_layout(
        egui::vec2(LABEL_WIDTH, 20.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_width(LABEL_WIDTH);
            ui.add(egui::Label::new(label).wrap());
        },
    );
}

fn text(ui: &mut Ui, v: &mut Values, k: &str, label: &str, password: bool, hint: &str) {
    ui.horizontal(|ui| {
        field_label(ui, label);
        edit_value(v, k, |s| {
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(s)
                        .password(password)
                        .hint_text(hint)
                        .desired_width(f32::INFINITY),
                ),
                label,
            )
            .changed()
        });
    });
}

/// Edits the value of `k` in place (no copy per frame); a key not yet in the map is added
/// only once `edit` reports a change, so untouched fields never become empty parameters.
fn edit_value(v: &mut Values, k: &str, edit: impl FnOnce(&mut String) -> bool) {
    match v.get_mut(k) {
        Some(value) => {
            edit(value);
        }
        None => {
            let mut value = String::new();
            if edit(&mut value) {
                v.insert(k.to_string(), value);
            }
        }
    }
}

fn flag(ui: &mut Ui, v: &mut Values, k: &str, label: &str) -> bool {
    let mut b = get(v, k).eq_ignore_ascii_case("true");
    if ui.checkbox(&mut b, label).changed() {
        v.insert(k.to_string(), b.to_string());
    }
    b
}

/// A three-state override: inherit the environment's rule, on, or off.
fn tri(ui: &mut Ui, v: &mut Values, k: &str, label: &str) {
    ui.horizontal(|ui| {
        field_label(ui, label);
        const CHOICES: [(&str, &str); 3] = [
            ("", "ConnectionForm_Inherit"),
            ("true", "Common_Yes"),
            ("false", "Common_No"),
        ];
        // Compared in place: no lower-cased copy per row and frame.
        let current = get(v, k).trim();
        let selected = CHOICES
            .iter()
            .position(|(value, _)| current.eq_ignore_ascii_case(value));
        for (i, (value, key)) in CHOICES.into_iter().enumerate() {
            if ui.selectable_label(selected == Some(i), t(key)).clicked() {
                // "Inherit" removes the override, as the Confirm menu does: no empty parameter.
                if value.is_empty() {
                    v.remove(k);
                } else {
                    v.insert(k.to_string(), value.to_string());
                }
            }
        }
    });
}

fn combo<T: Copy + PartialEq>(
    ui: &mut Ui,
    id: &str,
    label: &str,
    all: &[T],
    current: T,
    key: impl Fn(T) -> &'static str,
) -> Option<T> {
    let mut chosen = None;
    ui.horizontal(|ui| {
        field_label(ui, label);
        let named = egui::ComboBox::from_id_salt(id)
            .selected_text(t(key(current)))
            .show_ui(ui, |ui| {
                for x in all {
                    if ui.selectable_label(*x == current, t(key(*x))).clicked() {
                        chosen = Some(*x);
                    }
                }
            });
        crate::widgets::name_combo(&named.response, label);
    });
    chosen
}

/// The jump hosts' authentication method as stored: the agent (and the host's key files) when
/// none is set, as the tunnel reads it.
fn jump_auth_of(v: &Values) -> SshAuth {
    match get(v, o::SSH_JUMP_AUTH) {
        "" => SshAuth::Agent,
        other => SshAuth::parse(other),
    }
}

/// The label of a jump-host method: for a jump host, "agent" also tries its key files.
fn jump_auth_key(auth: SshAuth) -> &'static str {
    match auth {
        SshAuth::Agent => "Ssh_JumpAuthAgent",
        other => other.key(),
    }
}

/// The tabs of the connection editor besides the engine's own fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    General,
    Ssh,
    Proxy,
    Ssl,
    Session,
    Safety,
    Appearance,
}

impl Tab {
    pub const ALL: [Tab; 7] = [
        Self::General,
        Self::Ssh,
        Self::Proxy,
        Self::Ssl,
        Self::Session,
        Self::Safety,
        Self::Appearance,
    ];

    pub fn title_key(self) -> &'static str {
        match self {
            Self::General => "Settings_General",
            Self::Ssh => "ConnectionForm_Ssh",
            Self::Proxy => "ConnectionForm_Proxy",
            Self::Ssl => "ConnectionForm_Ssl",
            Self::Session => "ConnectionForm_Advanced",
            Self::Safety => "ConnectionForm_SafetyEnvironment",
            Self::Appearance => "ConnectionForm_General",
        }
    }

    pub fn icon(self) -> &'static str {
        use crate::icons as i;
        match self {
            Self::General => i::DATABASE,
            Self::Ssh => i::TERMINAL,
            Self::Proxy => i::GLOBE,
            Self::Ssl => i::LOCK,
            Self::Session => i::SESSION_OPTIONS,
            Self::Safety => i::SHIELD,
            Self::Appearance => i::PALETTE,
        }
    }

    /// Whether the tab holds anything besides the defaults (the dot in the sidebar). The
    /// General and Safety tabs also depend on the editor's own fields, which it checks itself.
    pub fn modified(self, v: &Values) -> bool {
        let set = |k: &str| !get(v, k).trim().is_empty();
        match self {
            Self::General => false,
            Self::Ssh => get(v, o::SSH_ENABLED).eq_ignore_ascii_case("true"),
            Self::Proxy => get(v, o::PROXY_ENABLED).eq_ignore_ascii_case("true"),
            Self::Ssl => [
                o::SSL_CA_FILE,
                o::SSL_CERT_FILE,
                o::SSL_KEY_FILE,
                o::SSL_KEY_PASSWORD,
                o::SSL_SERVER_FINGERPRINT,
            ]
            .iter()
            .any(|k| set(k)),
            Self::Session => [
                o::DEFAULT_SCHEMA,
                o::STARTUP_SQL,
                o::KEEP_ALIVE_SECONDS,
                o::RECONNECT_POLICY,
                o::PASSWORD_SOURCE,
                o::PASSWORD_COMMAND,
            ]
            .iter()
            .any(|k| set(k)),
            Self::Safety => [
                o::SAFETY_CONFIRM,
                o::SAFETY_CONFIRM_GRID,
                o::SAFETY_AUTO_COMMIT,
                o::SAFETY_IDLE_TX,
                o::SAFETY_BLOCK_DATA,
                o::SAFETY_BLOCK_STRUCTURE,
                o::SAFETY_BLOCK_SCRIPTS,
                o::SAFETY_BLOCK_IMPORT,
                o::SAFETY_DETECT_CONCURRENT,
            ]
            .iter()
            .any(|k| set(k)),
            Self::Appearance => set(o::COLOR) || set(o::FOLDER),
        }
    }
}

/// Draws one tab's options (the General tab is the editor's own); `provider` is the engine id,
/// for URL copy and the SQL Server certificate fields. Returns a URL that was applied.
pub fn tab(
    ui: &mut Ui,
    tab: Tab,
    v: &mut Values,
    provider: Option<&str>,
    url_paste: &mut String,
) -> Option<super::url::ParsedUrl> {
    let mut parsed = None;
    match tab {
        Tab::General => {}
        Tab::Appearance => card(ui, None, |ui| {
            ui.horizontal(|ui| {
                ui.add_sized(
                    [LABEL_WIDTH, 20.0],
                    egui::Label::new(t("ConnectionForm_Color")),
                );
                let mut rgb = o::parse_hex_color(get(v, o::COLOR))
                    .unwrap_or(crate::theme::DEFAULT_CONNECTION_COLOR);
                let mut on = !get(v, o::COLOR).is_empty();
                if crate::widgets::name_field(ui.checkbox(&mut on, ""), t("ConnectionForm_Color"))
                    .changed()
                    && !on
                {
                    v.remove(o::COLOR);
                }
                if on && ui.color_edit_button_srgb(&mut rgb).changed()
                    || on && get(v, o::COLOR).is_empty()
                {
                    v.insert(
                        o::COLOR.into(),
                        format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]),
                    );
                }
            });
            text(
                ui,
                v,
                o::FOLDER,
                t("ConnectionForm_Folder"),
                false,
                "Team/Prod",
            );
            ui.horizontal(|ui| {
                ui.add_sized(
                    [LABEL_WIDTH, 20.0],
                    egui::Label::new(t("ConnectionForm_Url")),
                );
                crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(url_paste)
                            .hint_text("postgres://user@host:5432/db")
                            .desired_width(260.0),
                    ),
                    t("ConnectionForm_Url"),
                );
                if ui.button(t("ConnectionForm_UrlApply")).clicked() {
                    parsed = super::url::parse(url_paste);
                }
                if let Some(p) = provider
                    && ui.button(t("ConnectionForm_UrlCopy")).clicked()
                    && let Some(url) = super::url::format(p, v, false)
                {
                    ui.ctx().copy_text(url);
                }
            });
        }),
        Tab::Ssh => card(ui, None, |ui| {
            if flag(ui, v, o::SSH_ENABLED, t("ConnectionForm_SshEnabled")) {
                text(
                    ui,
                    v,
                    o::SSH_HOST,
                    t("ConnectionForm_Host"),
                    false,
                    "bastion.example.com",
                );
                text(ui, v, o::SSH_PORT, t("ConnectionForm_Port"), false, "22");
                text(ui, v, o::SSH_USER, t("ConnectionForm_User"), false, "");
                let auth = SshAuth::parse(get(v, o::SSH_AUTH));
                if let Some(a) = combo(
                    ui,
                    "cf_ssh_auth",
                    t("ConnectionForm_Auth"),
                    &SshAuth::ALL,
                    auth,
                    SshAuth::key,
                ) {
                    v.insert(o::SSH_AUTH.into(), a.as_str().into());
                }
                match SshAuth::parse(get(v, o::SSH_AUTH)) {
                    SshAuth::Password => text(
                        ui,
                        v,
                        o::SSH_PASSWORD,
                        t("ConnectionForm_Password"),
                        true,
                        "",
                    ),
                    SshAuth::Key => {
                        text(
                            ui,
                            v,
                            o::SSH_KEY_FILE,
                            t("ConnectionForm_KeyFile"),
                            false,
                            "~/.ssh/id_ed25519",
                        );
                        text(
                            ui,
                            v,
                            o::SSH_KEY_PASSPHRASE,
                            t("ConnectionForm_KeyPassphrase"),
                            true,
                            "",
                        );
                    }
                    SshAuth::Agent => {}
                }
                text(
                    ui,
                    v,
                    o::SSH_JUMP_HOST,
                    t("ConnectionForm_JumpHost"),
                    false,
                    "user@jump:22",
                );
                // A jump host has credentials of its own: the target's are never sent to it.
                if !get(v, o::SSH_JUMP_HOST).trim().is_empty() {
                    let jump_auth = jump_auth_of(v);
                    if let Some(a) = combo(
                        ui,
                        "cf_ssh_jump_auth",
                        t("ConnectionForm_JumpAuth"),
                        &SshAuth::ALL,
                        jump_auth,
                        jump_auth_key,
                    ) {
                        v.insert(o::SSH_JUMP_AUTH.into(), a.as_str().into());
                    }
                    match jump_auth_of(v) {
                        SshAuth::Password => text(
                            ui,
                            v,
                            o::SSH_JUMP_PASSWORD,
                            t("ConnectionForm_JumpPassword"),
                            true,
                            "",
                        ),
                        SshAuth::Key => {
                            text(
                                ui,
                                v,
                                o::SSH_JUMP_KEY_FILE,
                                t("ConnectionForm_JumpKeyFile"),
                                false,
                                "~/.ssh/id_ed25519",
                            );
                            text(
                                ui,
                                v,
                                o::SSH_JUMP_KEY_PASSPHRASE,
                                t("ConnectionForm_JumpKeyPassphrase"),
                                true,
                                "",
                            );
                        }
                        SshAuth::Agent => {}
                    }
                }
                text(
                    ui,
                    v,
                    o::SSH_KEEP_ALIVE,
                    t("ConnectionForm_SshKeepAlive"),
                    false,
                    "30",
                );
                let strict = get(v, o::SSH_HOST_KEY_POLICY).eq_ignore_ascii_case("Strict");
                let mut s = strict;
                if ui
                    .checkbox(&mut s, t("ConnectionForm_StrictHostKey"))
                    .changed()
                {
                    v.insert(
                        o::SSH_HOST_KEY_POLICY.into(),
                        if s { "Strict" } else { "AcceptNew" }.into(),
                    );
                }
                flag(ui, v, o::SSH_USE_CONFIG, t("ConnectionForm_UseSshConfig"));
            }
        }),
        Tab::Proxy => card(ui, None, |ui| {
            if flag(ui, v, o::PROXY_ENABLED, t("ConnectionForm_ProxyEnabled")) {
                text(ui, v, o::PROXY_HOST, t("ConnectionForm_Host"), false, "");
                text(
                    ui,
                    v,
                    o::PROXY_PORT,
                    t("ConnectionForm_Port"),
                    false,
                    "1080",
                );
                text(ui, v, o::PROXY_USER, t("ConnectionForm_User"), false, "");
                text(
                    ui,
                    v,
                    o::PROXY_PASSWORD,
                    t("ConnectionForm_Password"),
                    true,
                    "",
                );
            }
        }),
        Tab::Ssl => card(ui, None, |ui| {
            text(
                ui,
                v,
                o::SSL_CA_FILE,
                t("ConnectionForm_CaFile"),
                false,
                "ca.pem",
            );
            let sql_server = provider == Some("sqlserver");
            text(
                ui,
                v,
                o::SSL_CERT_FILE,
                t("ConnectionForm_CertFile"),
                false,
                if sql_server {
                    "client.pem / client.pfx"
                } else {
                    "client.pem / client.p12"
                },
            );
            text(
                ui,
                v,
                o::SSL_KEY_FILE,
                t("ConnectionForm_KeyFile"),
                false,
                "client.key",
            );
            text(
                ui,
                v,
                o::SSL_KEY_PASSWORD,
                t("ConnectionForm_KeyPassphrase"),
                true,
                "",
            );
            if sql_server {
                // The vendored tiberius checks the server certificate against this pin.
                text(
                    ui,
                    v,
                    o::SSL_SERVER_FINGERPRINT,
                    t("ConnectionForm_ServerFingerprint"),
                    false,
                    "AB:CD:…",
                );
            }
            crate::widgets::hint(
                ui,
                t(if sql_server {
                    "ConnectionForm_SslHintSqlServer"
                } else {
                    "ConnectionForm_SslHint"
                }),
            );
        }),
        Tab::Session => card(ui, None, |ui| {
            text(
                ui,
                v,
                o::DEFAULT_SCHEMA,
                // SQL Server has no session default schema: the option is the database `USE`d.
                t(if provider == Some("sqlserver") {
                    "ConnectionForm_DefaultDatabase"
                } else {
                    "ConnectionForm_DefaultSchema"
                }),
                false,
                "",
            );
            ui.label(t("ConnectionForm_StartupSql"));
            edit_value(v, o::STARTUP_SQL, |sql| {
                crate::widgets::name_field(
                    ui.add(
                        egui::TextEdit::multiline(sql)
                            .code_editor()
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    ),
                    t("ConnectionForm_StartupSql"),
                )
                .changed()
            });
            text(
                ui,
                v,
                o::KEEP_ALIVE_SECONDS,
                t("ConnectionForm_KeepAlive"),
                false,
                "0",
            );
            if let Some(r) = combo(
                ui,
                "cf_reconnect",
                t("ConnectionForm_Reconnect"),
                &ReconnectPolicy::ALL,
                ReconnectPolicy::from_parameters(v),
                ReconnectPolicy::key,
            ) {
                v.insert(o::RECONNECT_POLICY.into(), r.as_str().into());
            }
            if let Some(s) = combo(
                ui,
                "cf_pwsrc",
                t("ConnectionForm_PasswordSource"),
                &PasswordSource::ALL,
                PasswordSource::from_parameters(v),
                PasswordSource::key,
            ) {
                v.insert(o::PASSWORD_SOURCE.into(), s.as_str().into());
            }
            if PasswordSource::from_parameters(v) == PasswordSource::Command {
                text(
                    ui,
                    v,
                    o::PASSWORD_COMMAND,
                    t("ConnectionForm_PasswordCommand"),
                    false,
                    "pass show db/prod",
                );
            }
        }),
        Tab::Safety => card(ui, None, |ui| {
            crate::widgets::hint(ui, t("ConnectionForm_SafetyHint"));
            // A menu, not a row of buttons: four choices do not fit beside the label.
            let current = ConfirmStatements::parse(get(v, o::SAFETY_CONFIRM));
            let name = |c: Option<ConfirmStatements>| {
                c.map_or_else(|| t("ConnectionForm_Inherit"), |c| t(c.key()))
            };
            ui.horizontal(|ui| {
                field_label(ui, t("ConnectionForm_Confirm"));
                let named = egui::ComboBox::from_id_salt("cf_safety_confirm")
                    .selected_text(name(current))
                    .show_ui(ui, |ui| {
                        let choices = std::iter::once(None)
                            .chain(ConfirmStatements::ALL.into_iter().map(Some));
                        for c in choices {
                            if ui.selectable_label(current == c, name(c)).clicked() {
                                match c {
                                    None => v.remove(o::SAFETY_CONFIRM),
                                    Some(c) => {
                                        v.insert(o::SAFETY_CONFIRM.into(), c.as_str().into())
                                    }
                                };
                            }
                        }
                    });
                crate::widgets::name_combo(&named.response, t("ConnectionForm_Confirm"));
            });
            tri(ui, v, o::SAFETY_CONFIRM_GRID, t("Settings_ConfirmGrid"));
            tri(ui, v, o::SAFETY_AUTO_COMMIT, t("Settings_AutoCommit"));
            text(
                ui,
                v,
                o::SAFETY_IDLE_TX,
                t("Settings_IdleTransaction"),
                false,
                "",
            );
            tri(ui, v, o::SAFETY_BLOCK_DATA, t("Settings_BlockData"));
            tri(
                ui,
                v,
                o::SAFETY_BLOCK_STRUCTURE,
                t("Settings_BlockStructure"),
            );
            tri(ui, v, o::SAFETY_BLOCK_SCRIPTS, t("Settings_BlockScripts"));
            tri(ui, v, o::SAFETY_BLOCK_IMPORT, t("Settings_BlockImport"));
            tri(
                ui,
                v,
                o::SAFETY_DETECT_CONCURRENT,
                t("Settings_DetectConcurrent"),
            );
        }),
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untouched_fields_add_no_parameter() {
        let mut v = Values::new();
        edit_value(&mut v, "a", |_| false);
        assert!(v.is_empty());
        edit_value(&mut v, "a", |s| {
            s.push('x');
            true
        });
        assert_eq!(get(&v, "a"), "x");
        edit_value(&mut v, "a", |s| {
            s.push('y');
            true
        });
        assert_eq!(get(&v, "a"), "xy");
    }
}

//! The work sessions as the shell last published them, for the views that cannot reach the shell
//! (the title-bar selector, the start page, the Sessions panel, the status bar, the palette).
//!
//! **Observer** (GoF): the shell rebuilds one immutable [`SessionsView`] only when something it
//! shows changed (a session added, renamed or recoloured, a tab opened, the culture, privacy
//! mode, the day) and publishes it behind an `Arc`; every view reads the same snapshot each frame
//! without formatting or allocating anything.

use crate::documents::DocumentId;
use crate::i18n::{t, tf};
use std::sync::Arc;

const KEY: &str = "gogosql_work_sessions";

/// A tab of a work session, as the Sessions panel lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabRef {
    /// A live document (the session in front, or one parked while the app runs).
    Live(DocumentId),
    /// The n-th saved document of a session not loaded yet.
    Stored(usize),
}

#[derive(Debug, Clone)]
pub struct TabSummary {
    pub tab: TabRef,
    pub caption: String,
    /// The caption after the tab's icon, as the panel shows it.
    pub label: String,
}

impl TabSummary {
    pub fn new(tab: TabRef, icon: &str, caption: String) -> Self {
        Self {
            tab,
            label: format!("{icon}  {caption}"),
            caption,
        }
    }
}

/// One work session, every text already formatted.
#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: uuid::Uuid,
    pub name: String,
    pub color: crate::theme::SessionColor,
    pub active: bool,
    /// The session open now or, before one is opened, the one used last: the start page
    /// selects its card.
    pub last: bool,
    pub tabs: Vec<TabSummary>,
    /// The saved connections' names on one line, masked in privacy mode ("No connections" when
    /// none).
    pub connections_line: String,
    /// "2 connections · 3 tabs".
    pub counts: String,
    /// "Today", "Yesterday", "3 days ago"…
    pub last_used: String,
    /// The session's saved connections (id and name as shown, masked in privacy mode), in the
    /// order they are saved: the card counts them, the delete confirmation states how many, and
    /// the Sessions panel lists them and moves them between sessions.
    pub saved: Vec<(uuid::Uuid, String)>,
}

/// The open connections of a session not in front (the status bar's indicator).
#[derive(Debug, Clone)]
pub struct ParkedConnections {
    pub session: String,
    /// Connection names, masked in privacy mode.
    pub connections: Vec<String>,
}

/// Every work session, the one in front marked.
#[derive(Debug, Clone, Default)]
pub struct SessionsView {
    pub sessions: Vec<SessionSummary>,
    /// "GoGoSql — <session>", the window title.
    pub window_title: String,
    /// The connections other sessions keep open, by session.
    pub parked: Vec<ParkedConnections>,
}

impl SessionsView {
    /// How many connections the sessions not in front keep open.
    pub fn parked_count(&self) -> usize {
        self.parked.iter().map(|p| p.connections.len()).sum()
    }
}

impl SessionsView {
    pub fn active(&self) -> Option<&SessionSummary> {
        self.sessions.iter().find(|s| s.active)
    }
}

pub fn publish(ctx: &egui::Context, view: SessionsView) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(KEY), Arc::new(view)));
}

/// The last published view (an empty one before the first).
pub fn get(ctx: &egui::Context) -> Arc<SessionsView> {
    ctx.data(|d| d.get_temp::<Arc<SessionsView>>(egui::Id::unique(KEY)))
        .unwrap_or_default()
}

/// The colour a session shows: its own, or for sessions saved before colours one by position.
pub fn color_of(stored: Option<u8>, position: usize) -> u8 {
    stored.unwrap_or((position % usize::from(crate::theme::SESSION_COLOR_COUNT)) as u8)
}

/// A stored session's colour: the one the user picked, or its palette colour (see
/// [`color_of`]).
pub fn session_color(
    stored: Option<u8>,
    custom: Option<[u8; 3]>,
    position: usize,
) -> crate::theme::SessionColor {
    match custom {
        Some(c) => crate::theme::SessionColor::Custom(c),
        None => crate::theme::SessionColor::Palette(color_of(stored, position)),
    }
}

/// The colour for a new session: the first no session uses, or the next in turn when all are.
pub fn next_color(used: impl IntoIterator<Item = u8>) -> u8 {
    let count = crate::theme::SESSION_COLOR_COUNT;
    let mut taken = [false; crate::theme::SESSION_COLOR_COUNT as usize];
    let mut total = 0usize;
    for c in used {
        taken[usize::from(c % count)] = true;
        total += 1;
    }
    taken
        .iter()
        .position(|t| !t)
        .map(|i| i as u8)
        .unwrap_or((total % usize::from(count)) as u8)
}

/// When a session was last used, relative to today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastUsed {
    Never,
    Today,
    Yesterday,
    DaysAgo(i64),
    On(chrono::NaiveDate),
}

impl LastUsed {
    pub fn of(today: chrono::NaiveDate, when: Option<chrono::NaiveDate>) -> Self {
        let Some(when) = when else {
            return Self::Never;
        };
        match (today - when).num_days() {
            i64::MIN..=0 => Self::Today,
            1 => Self::Yesterday,
            n @ 2..=30 => Self::DaysAgo(n),
            _ => Self::On(when),
        }
    }

    pub fn text(self) -> String {
        match self {
            Self::Never => t("Sessions_LastUsedNever").to_string(),
            Self::Today => t("Sessions_LastUsedToday").to_string(),
            Self::Yesterday => t("Sessions_LastUsedYesterday").to_string(),
            Self::DaysAgo(n) => tf("Sessions_LastUsedDaysAgo", &[&n]),
            Self::On(date) => tf("Sessions_LastUsedOn", &[&date.format("%Y-%m-%d")]),
        }
    }
}

/// "2 connections · 1 tab": the plural forms come from the string tables.
pub fn counts(connections: usize, tabs: usize) -> String {
    format!(
        "{} · {}",
        tf("Sessions_Connections", &[&connections]),
        tf("Sessions_Tabs", &[&tabs])
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn new_sessions_take_the_first_unused_colour() {
        assert_eq!(next_color([]), 0);
        assert_eq!(next_color([0, 1, 3]), 2);
        assert_eq!(next_color(0..8), 0);
        assert_eq!(next_color((0..8).chain([0, 1])), 2);
    }

    #[test]
    fn old_sessions_get_a_colour_by_position() {
        assert_eq!(color_of(None, 9), 1);
        assert_eq!(color_of(Some(5), 0), 5);
    }

    #[test]
    fn last_used_is_relative_to_today() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let day = |d| NaiveDate::from_ymd_opt(2026, 12, d);
        assert_eq!(LastUsed::of(today, None), LastUsed::Never);
        assert_eq!(LastUsed::of(today, day(7)), LastUsed::Today);
        assert_eq!(LastUsed::of(today, day(6)), LastUsed::Yesterday);
        assert_eq!(LastUsed::of(today, day(4)), LastUsed::DaysAgo(3));
        let old = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        assert_eq!(LastUsed::of(today, Some(old)), LastUsed::On(old));
    }
}

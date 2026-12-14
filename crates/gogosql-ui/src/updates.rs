//! Application updates as the interface shows them: the check at start and from Help, a card
//! offering the new version, the download with its progress, "Restart now", and the card after
//! an update or a failed one. The work itself (releases, verification, install) is
//! `gogosql_update`'s; every step runs as a background task.
//!
//! **State** (GoF): [`Phase`] is where the update stands, and decides what the card shows and
//! which [`UpdateAction`] applies.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use egui::{Align2, Rect, RichText, Ui};
use gogosql_abstractions::{BackgroundTaskDescriptor, GgsError, NotificationSeverity};
use gogosql_update::{InstallKind, Relaunch, Release, ReleaseSource, UpdateError, Updater};

use crate::commands::{AppCommand, UpdateAction};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, AccentButton, IconButton};

/// What a background step hands back: its own failure stays a value, so the controller decides
/// whether it is shown (a manual check, a download) or only logged (the check at start).
type Outcome<T> = Pending<Result<T, UpdateError>>;

enum Phase {
    Idle,
    Checking {
        pending: Outcome<Option<Release>>,
        manual: bool,
        /// Retry: download at once when the release is found.
        then_download: bool,
    },
    Available(Release),
    Downloading {
        release: Release,
        pending: Outcome<PathBuf>,
    },
    Ready {
        release: Release,
        file: PathBuf,
    },
    Installing {
        release: Release,
        pending: Outcome<Relaunch>,
    },
    /// The update is in place or its installer is set to run: the app is quitting.
    Restarting,
    Failed {
        version: String,
    },
    Updated {
        version: String,
    },
}

/// The update state of the running app, owned by [`AppState`].
pub struct UpdateController {
    updater: Arc<Updater>,
    kind: InstallKind,
    phase: Phase,
    /// "Later" or the close button hid the card; Help → Check for updates shows it again.
    hidden: bool,
    /// Bytes received and expected of the download in flight.
    progress: Arc<(AtomicU64, AtomicU64)>,
    /// Started when the app exits: the installer, or the replaced application.
    relaunch: Option<Relaunch>,
    /// The version the app restarts into.
    restarting_into: Option<String>,
    dir: PathBuf,
}

impl UpdateController {
    /// Updates from the real releases, downloaded into `<data>/updates`.
    pub fn new(data_dir: &std::path::Path) -> Self {
        Self::with(
            Updater::new(Arc::new(gogosql_update::GitHubReleases::default())),
            InstallKind::detect(),
            data_dir.join("updates"),
        )
    }

    /// A controller over any updater and install kind (tests use a fixed release source).
    pub fn with(updater: Updater, kind: InstallKind, dir: PathBuf) -> Self {
        Self {
            updater: Arc::new(updater),
            kind,
            phase: Phase::Idle,
            hidden: false,
            progress: Arc::default(),
            relaunch: None,
            restarting_into: None,
            dir,
        }
    }

    /// Shorthand for tests: the updater of `source`.
    pub fn from_source(source: Arc<dyn ReleaseSource>, kind: InstallKind, dir: PathBuf) -> Self {
        Self::with(Updater::new(source), kind, dir)
    }

    /// Whether a card is on screen.
    pub fn card_visible(&self) -> bool {
        !self.hidden && !matches!(self.phase, Phase::Idle | Phase::Checking { .. })
    }

    /// The version being installed, while the app restarts into it.
    pub fn pending_version(&self) -> Option<String> {
        match &self.phase {
            Phase::Ready { release, .. } | Phase::Installing { release, .. } => {
                Some(version_text(release))
            }
            Phase::Restarting => self.restarting_into.clone(),
            _ => None,
        }
    }

    /// Starts what the app exits for (the installer or the new version); called on exit.
    pub fn launch_on_exit(&mut self) -> Result<(), UpdateError> {
        match self.relaunch.take() {
            Some(relaunch) => relaunch.spawn(),
            None => Ok(()),
        }
    }
}

fn version_text(release: &Release) -> String {
    release.version.to_string()
}

/// The first steps of a start: "Updated to X" after an update, "Retry" after a failed one,
/// else the check when it is on.
pub fn on_start(state: &mut AppState) {
    let current = gogosql_update::version::CURRENT_VERSION;
    let updates = &mut state.settings.ext.updates;
    let mut changed = false;
    if !updates.last_run_version.is_empty()
        && gogosql_update::version::is_newer(current, &updates.last_run_version)
    {
        state.updates.phase = Phase::Updated {
            version: current.to_string(),
        };
        // The downloaded package served its purpose.
        let dir = state.updates.dir.clone();
        std::thread::spawn(move || {
            let _ = std::fs::remove_dir_all(dir);
        });
    }
    if updates.last_run_version != current {
        updates.last_run_version = current.to_string();
        changed = true;
    }
    if !updates.failed_version.is_empty() {
        if gogosql_update::version::is_newer(&updates.failed_version, current) {
            if matches!(state.updates.phase, Phase::Idle) {
                state.updates.phase = Phase::Failed {
                    version: updates.failed_version.clone(),
                };
            }
        } else {
            updates.failed_version.clear();
            changed = true;
        }
    }
    let check = updates.check_on_start;
    if changed {
        state.save_settings();
    }
    if check && matches!(state.updates.phase, Phase::Idle) {
        handle(state, UpdateAction::Check { manual: false });
    }
}

/// Applies an update action (dispatched from [`AppCommand::Update`]).
pub fn handle(state: &mut AppState, action: UpdateAction) {
    match action {
        UpdateAction::Check { manual } => check(state, manual, false),
        UpdateAction::Retry => check(state, true, true),
        UpdateAction::Download => {
            if let Phase::Available(release) = &state.updates.phase {
                let release = release.clone();
                download(state, release);
            }
        }
        UpdateAction::ReleaseNotes => {
            let url = match &state.updates.phase {
                Phase::Available(r) | Phase::Ready { release: r, .. } => r.page_url.clone(),
                Phase::Failed { version } | Phase::Updated { version } => {
                    gogosql_update::source::release_page(version)
                }
                _ => gogosql_update::source::releases_page(),
            };
            state.ctx.open_url(egui::OpenUrl::new_tab(url));
        }
        UpdateAction::Skip => {
            if let Phase::Available(release) = &state.updates.phase {
                state.settings.ext.updates.skipped_version = version_text(release);
                state.save_settings();
            }
            state.updates.phase = Phase::Idle;
        }
        UpdateAction::Later => state.updates.hidden = true,
        UpdateAction::Dismiss => {
            if matches!(state.updates.phase, Phase::Failed { .. }) {
                state.settings.ext.updates.failed_version.clear();
                state.save_settings();
            }
            if matches!(state.updates.phase, Phase::Ready { .. }) {
                state.updates.hidden = true;
            } else {
                state.updates.phase = Phase::Idle;
            }
        }
        UpdateAction::RestartNow => restart(state),
    }
}

fn check(state: &mut AppState, manual: bool, then_download: bool) {
    let u = &mut state.updates;
    match &u.phase {
        // A manual check while one is offered, downloading or ready shows that card again.
        Phase::Checking { .. } | Phase::Downloading { .. } | Phase::Installing { .. } => {
            u.hidden = false;
            return;
        }
        Phase::Available(_) | Phase::Ready { .. } if manual && !then_download => {
            u.hidden = false;
            return;
        }
        Phase::Restarting => return,
        _ => {}
    }
    let updater = u.updater.clone();
    let task = BackgroundTaskDescriptor::new("Update_Checking").not_cancellable();
    let pending = state.spawn(task, move |_, _| Ok(updater.check()));
    state.updates.phase = Phase::Checking {
        pending,
        manual,
        then_download,
    };
    state.updates.hidden = false;
}

fn download(state: &mut AppState, release: Release) {
    if !state.updates.kind.installs_in_place() {
        return;
    }
    let updater = state.updates.updater.clone();
    let dir = state.updates.dir.clone();
    let progress = state.updates.progress.clone();
    progress.0.store(0, Ordering::Relaxed);
    progress.1.store(0, Ordering::Relaxed);
    let ctx = state.ctx.clone();
    let task = BackgroundTaskDescriptor::new("Update_Downloading").args(&[&version_text(&release)]);
    let for_task = release.clone();
    let pending = state.spawn(task, move |task, cancel| {
        let mut last_percent = u64::MAX;
        Ok(updater.download(&for_task, &dir, &mut |received, total| {
            progress.0.store(received, Ordering::Relaxed);
            progress.1.store(total, Ordering::Relaxed);
            let percent = (received * 100).checked_div(total).unwrap_or(0);
            if percent != last_percent {
                last_percent = percent;
                task.report_fraction(percent as f64 / 100.0, None, &[]);
                ctx.request_repaint();
            }
            !cancel.is_cancelled()
        }))
    });
    state.updates.phase = Phase::Downloading { release, pending };
    state.updates.hidden = false;
}

fn restart(state: &mut AppState) {
    let Phase::Ready { release, file } = &state.updates.phase else {
        return;
    };
    let (release, file) = (release.clone(), file.clone());
    let kind = state.updates.kind.clone();
    if kind.replaces_before_restart() {
        let task = BackgroundTaskDescriptor::new("Update_Installing").not_cancellable();
        let pending = state.spawn(task, move |_, _| {
            Ok(gogosql_update::install::prepare(&kind, &file))
        });
        state.updates.phase = Phase::Installing { release, pending };
    } else {
        match gogosql_update::install::prepare(&kind, &file) {
            Ok(relaunch) => quit_into(state, version_text(&release), relaunch),
            Err(e) => failed(state, &version_text(&release), e),
        }
    }
}

fn quit_into(state: &mut AppState, version: String, relaunch: Relaunch) {
    state.updates.relaunch = Some(relaunch);
    state.updates.restarting_into = Some(version);
    state.updates.phase = Phase::Restarting;
    state.send(AppCommand::Quit);
}

/// Reports a failed update, keeps the running version and remembers it for "Retry".
fn failed(state: &mut AppState, version: &str, error: UpdateError) {
    state.report(&GgsError::from(error), "Update_FailedTitle");
    state.settings.ext.updates.failed_version = version.to_string();
    state.save_settings();
    state.updates.phase = Phase::Failed {
        version: version.to_string(),
    };
    state.updates.hidden = false;
}

/// Moves the background steps forward; called once per frame.
pub fn poll(state: &mut AppState) {
    match &state.updates.phase {
        Phase::Checking {
            pending,
            manual,
            then_download,
        } => {
            let Some(result) = pending.poll() else { return };
            let (manual, then_download) = (*manual, *then_download);
            state.updates.phase = Phase::Idle;
            match result.unwrap_or_else(|e| Err(UpdateError::Network(e.to_string()))) {
                Ok(Some(release)) => {
                    let skipped =
                        state.settings.ext.updates.skipped_version == version_text(&release);
                    if manual || !skipped {
                        state.updates.phase = Phase::Available(release.clone());
                        if then_download {
                            download(state, release);
                        }
                    }
                }
                Ok(None) if manual => state.notify_simple(
                    NotificationSeverity::Success,
                    "Update_UpToDate",
                    Some("Update_UpToDateMessage"),
                    &[gogosql_update::version::CURRENT_VERSION.to_string()],
                ),
                Ok(None) => {}
                Err(e) if manual => {
                    state.report(&GgsError::from(e), "Update_CheckFailed");
                }
                // The check at start stays quiet: a machine offline is not an error to show.
                Err(e) => tracing::info!("Update check at start: {e}"),
            }
        }
        Phase::Downloading { release, pending } => {
            let Some(result) = pending.poll() else { return };
            let release = release.clone();
            match result.unwrap_or_else(|e| Err(UpdateError::Network(e.to_string()))) {
                Ok(file) => {
                    state.updates.phase = Phase::Ready { release, file };
                    state.updates.hidden = false;
                }
                Err(UpdateError::Cancelled) => state.updates.phase = Phase::Available(release),
                Err(e) => failed(state, &version_text(&release), e),
            }
        }
        Phase::Installing { release, pending } => {
            let Some(result) = pending.poll() else { return };
            let release = release.clone();
            match result.unwrap_or_else(|e| Err(UpdateError::InstallFailed(e.to_string()))) {
                Ok(relaunch) => quit_into(state, version_text(&release), relaunch),
                Err(e) => failed(state, &version_text(&release), e),
            }
        }
        _ => {}
    }
}

/// Draws the update card in the bottom-right corner of `area` and applies its buttons (as
/// commands).
pub fn show(ctx: &egui::Context, area: Rect, state: &mut AppState) {
    poll(state);
    if !state.updates.card_visible() {
        return;
    }
    let p = Palette::of(ctx);
    let width = 360.0_f32.min(area.width() - 24.0).max(200.0);
    egui::Area::new(egui::Id::unique("gogosql-update-card"))
        .order(egui::Order::Middle)
        .pivot(Align2::RIGHT_BOTTOM)
        .fixed_pos(area.right_bottom() - egui::vec2(12.0, 12.0))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .stroke(egui::Stroke::new(1.0, p.border))
                .corner_radius(egui::CornerRadius::same(crate::theme::RADIUS_MD))
                .shadow(p.popup_shadow())
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(width);
                    card(ui, state, p);
                });
        });
}

fn title(ui: &mut Ui, text: &str, state: &mut AppState) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(text).strong().size(14.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(IconButton::new(crate::icons::CLOSE, t("Update_Close")))
                .clicked()
            {
                state.send(AppCommand::Update(UpdateAction::Dismiss));
            }
        });
    });
}

fn action(ui: &mut Ui, state: &mut AppState, label: &str, action: UpdateAction) {
    if widgets::button(ui, None, label).clicked() {
        state.send(AppCommand::Update(action));
    }
}

fn accent(ui: &mut Ui, state: &mut AppState, label: &str, action: UpdateAction) {
    if ui.add(AccentButton::new(label)).clicked() {
        state.send(AppCommand::Update(action));
    }
}

fn card(ui: &mut Ui, state: &mut AppState, p: &Palette) {
    use UpdateAction as A;
    let in_place = state.updates.kind.installs_in_place();
    match &state.updates.phase {
        Phase::Available(release) => {
            let version = version_text(release);
            title(ui, &tf("Update_AvailableTitle", &[&version]), state);
            if !in_place {
                ui.label(RichText::new(t("Update_ManualHint")).color(p.ink_muted));
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if in_place {
                    accent(ui, state, t("Update_Download"), A::Download);
                    action(ui, state, t("Update_ReleaseNotes"), A::ReleaseNotes);
                } else {
                    accent(ui, state, t("Update_DownloadPage"), A::ReleaseNotes);
                }
                action(ui, state, t("Update_Skip"), A::Skip);
            });
        }
        Phase::Downloading { release, .. } => {
            let version = version_text(release);
            ui.label(RichText::new(tf("Update_Downloading", &[&version])).strong());
            let (received, total) = (
                state.updates.progress.0.load(Ordering::Relaxed),
                state.updates.progress.1.load(Ordering::Relaxed),
            );
            let width = ui.available_width();
            if total > 0 {
                widgets::progress_bar(ui, width, 6.0, received as f32 / total as f32);
            } else {
                widgets::indeterminate_bar(ui, width, 6.0);
            }
            ui.label(
                RichText::new(format!("{:.1} MB", received as f64 / 1_048_576.0))
                    .color(p.ink_muted)
                    .size(12.0),
            );
        }
        Phase::Ready { release, .. } => {
            let version = version_text(release);
            title(ui, t("Update_ReadyTitle"), state);
            ui.label(tf("Update_ReadyMessage", &[&version]));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                accent(ui, state, t("Update_RestartNow"), A::RestartNow);
                action(ui, state, t("Update_Later"), A::Later);
            });
        }
        Phase::Installing { .. } | Phase::Restarting => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(t("Update_Installing")).strong());
            });
        }
        Phase::Failed { version } => {
            let version = version.clone();
            title(ui, &tf("Update_FailedTitle", &[&version]), state);
            ui.label(RichText::new(t("Update_FailedMessage")).color(p.ink_muted));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                accent(ui, state, t("Update_Retry"), A::Retry);
                action(ui, state, t("Update_DownloadPage"), A::ReleaseNotes);
            });
        }
        Phase::Updated { version } => {
            let version = version.clone();
            title(ui, &tf("Update_UpdatedTitle", &[&version]), state);
            ui.add_space(4.0);
            action(ui, state, t("Update_ReleaseNotes"), A::ReleaseNotes);
        }
        Phase::Idle | Phase::Checking { .. } => {}
    }
}

#![forbid(unsafe_code)]
//! Settings → System → Software Update screen.
//!
//! Checks public stable GitHub releases (`q2-nova/q2-player`), downloads and
//! verifies either an app-only overlay (`q2-app.squashfs`) or a full system
//! archive (`update.tar`), stages it via the OS helper, and prompts before
//! restarting or rebooting into stock recovery.

use super::controls::Confirm;
use crate::gfx::{Rect, Weight};
use crate::input::Event;
use crate::ota::{
    self, CheckOutcome, DeviceCapabilities, DownloadProgress, OtaConfig, StagePhase, StagedUpdate,
    UpdateKind, MIN_SYSTEM_UPDATE_BATTERY,
};
use crate::ui::list::{ListView, Row, RowAction};
use crate::ui::{Action, Ctx, Draw, Request, Screen};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CMD_CHECK: u32 = 1;
const CMD_DOWNLOAD: u32 = 2;
const CMD_CANCEL: u32 = 3;
const CMD_INSTALL: u32 = 4;
const CMD_DISCARD: u32 = 5;
const CMD_ROLLBACK: u32 = 6;

const TOK_CAPS: u64 = 1;
const TOK_CHECK: u64 = 2;
const TOK_STAGE: u64 = 3;

enum Phase {
    Idle,
    Checking,
    UpToDate {
        latest_tag: String,
    },
    Available(UpdateKind),
    Downloading {
        update: UpdateKind,
        progress: Arc<DownloadProgress>,
    },
    Staged {
        update: UpdateKind,
        staged: StagedUpdate,
    },
    Error(String),
}

struct CapsLoaded(DeviceCapabilities);
struct CheckLoaded(Result<CheckOutcome, String>);
struct StageLoaded(Result<StagedUpdate, String>);

pub struct SoftwareUpdate {
    cfg: OtaConfig,
    caps: Option<DeviceCapabilities>,
    phase: Phase,
    list: ListView,
    entered: bool,
    token: u64,
    last_draw: Instant,
    last_pct: u64,
}

impl SoftwareUpdate {
    pub fn new() -> Self {
        Self::with_config(OtaConfig::default())
    }

    pub fn with_config(cfg: OtaConfig) -> Self {
        Self {
            cfg,
            caps: None,
            phase: Phase::Idle,
            list: ListView::settings(true),
            entered: false,
            token: 0,
            last_draw: Instant::now(),
            last_pct: u64::MAX,
        }
    }

    fn next_token(&mut self, kind: u64) -> u64 {
        self.token = self.token.wrapping_add(1);
        (self.token << 4) | (kind & 0xf)
    }

    fn token_matches(&self, token: u64, kind: u64) -> bool {
        (token >> 4) == self.token && (token & 0xf) == (kind & 0xf)
    }

    fn fmt_size(bytes: u64) -> String {
        if bytes >= 1024 * 1024 {
            format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
        } else {
            format!("{} KB", (bytes + 1023) / 1024)
        }
    }

    fn can_install_here(&self, update: &UpdateKind) -> bool {
        let Some(caps) = &self.caps else { return false };
        match update {
            UpdateKind::System { .. } => caps.system_ota,
            UpdateKind::App { .. } => caps.app_ota,
        }
    }

    fn refresh_rows(&mut self, ctx: &Ctx) {
        self.list.set_rows(self.rows(ctx));
        if self.list.selected_row().is_some_and(|r| matches!(r.action, RowAction::None)) {
            if let Some(idx) = self.list.rows.iter().position(|r| !matches!(r.action, RowAction::None)) {
                self.list.select(idx);
            }
        }
    }

    fn rows(&self, ctx: &Ctx) -> Vec<Row> {
        let os_ver = crate::sysinfo::installed_os_version().unwrap_or("Unavailable");
        let app_overlay = self
            .caps
            .as_ref()
            .and_then(|c| c.app_status.as_ref())
            .is_some_and(|s| s.is_overlay_active());
        let app_ver = if app_overlay {
            format!("{} (Updated)", env!("CARGO_PKG_VERSION"))
        } else {
            env!("CARGO_PKG_VERSION").to_string()
        };

        let mut rows = vec![
            Row::new("OS Version", RowAction::None).value(os_ver),
            Row::new("App Version", RowAction::None).value(app_ver),
        ];

        match &self.phase {
            Phase::Idle => {
                let detail = if ctx.lib.offline_mode() {
                    "Turn off Offline Mode to check"
                } else if !ctx.net.state().enabled || ctx.net.state().ip.is_none() {
                    "Connect to Wi-Fi to check"
                } else {
                    "Checks GitHub for stable OS and app releases"
                };
                rows.push(
                    Row::new("Check for Updates", RowAction::Cmd(CMD_CHECK))
                        .key("ota-check")
                        .detail(detail)
                        .separated(),
                );
            }
            Phase::Checking => {
                rows.push(
                    Row::new("Checking GitHub…", RowAction::None)
                        .detail("Looking for stable releases")
                        .separated(),
                );
                rows.push(Row::new("Cancel", RowAction::Cmd(CMD_CANCEL)).key("ota-cancel"));
            }
            Phase::UpToDate { latest_tag } => {
                rows.push(
                    Row::new("Up to date", RowAction::None)
                        .detail(format!("Latest stable release: {latest_tag}"))
                        .separated(),
                );
                rows.push(Row::new("Check Again", RowAction::Cmd(CMD_CHECK)).key("ota-check"));
            }
            Phase::Available(update) => {
                let kind_detail = match update {
                    UpdateKind::App { .. } => {
                        format!("{} · Restarts player", Self::fmt_size(update.size_bytes()))
                    }
                    UpdateKind::System { .. } => {
                        format!("{} · Reboots into recovery", Self::fmt_size(update.size_bytes()))
                    }
                };
                rows.push(
                    Row::new(update.label(), RowAction::None)
                        .detail(kind_detail)
                        .separated(),
                );
                if self.can_install_here(update) {
                    rows.push(
                        Row::new("Download Update", RowAction::Cmd(CMD_DOWNLOAD))
                            .key("ota-download")
                            .detail("Verifies checksum before installing"),
                    );
                } else {
                    rows.push(
                        Row::new("Install on Q2 Only", RowAction::None)
                            .detail("Updater helpers are only on the Q2 device"),
                    );
                }
                rows.push(Row::new("Check Again", RowAction::Cmd(CMD_CHECK)).key("ota-check"));
            }
            Phase::Downloading { update, progress } => {
                let (done, total, stage) = progress.snapshot();
                let status = match stage {
                    StagePhase::Downloading => {
                        if total > 0 {
                            format!(
                                "Downloading… {} / {}",
                                Self::fmt_size(done),
                                Self::fmt_size(total)
                            )
                        } else {
                            format!("Downloading… {}", Self::fmt_size(done))
                        }
                    }
                    StagePhase::Verifying => "Verifying checksum…".into(),
                    StagePhase::Staging => "Staging update…".into(),
                };
                rows.push(
                    Row::new(update.label(), RowAction::None)
                        .detail(status)
                        .separated(),
                );
                rows.push(Row::new("Cancel", RowAction::Cmd(CMD_CANCEL)).key("ota-cancel"));
            }
            Phase::Staged { update, .. } => {
                let install_label = if update.is_system() {
                    "Install & Reboot…"
                } else {
                    "Install & Restart…"
                };
                rows.push(
                    Row::new("Ready to Install", RowAction::None)
                        .detail(format!("{} verified and staged", update.label()))
                        .separated(),
                );
                rows.push(Row::screen(install_label, CMD_INSTALL).key("ota-install"));
                rows.push(Row::new("Discard Staged Update", RowAction::Cmd(CMD_DISCARD)).key("ota-discard"));
            }
            Phase::Error(message) => {
                rows.push(
                    Row::new("Update Check Failed", RowAction::None)
                        .detail(message.as_str())
                        .separated(),
                );
                rows.push(Row::new("Try Again", RowAction::Cmd(CMD_CHECK)).key("ota-check"));
            }
        }

        if self
            .caps
            .as_ref()
            .and_then(|c| c.app_status.as_ref())
            .is_some_and(|s| s.can_rollback())
            && !matches!(self.phase, Phase::Downloading { .. })
        {
            rows.push(
                Row::screen("Rollback App Update…", CMD_ROLLBACK)
                    .key("ota-rollback")
                    .detail("Revert to previous app version")
                    .separated(),
            );
        }

        rows
    }

    fn start_check(&mut self, ctx: &mut Ctx) -> Action {
        if ctx.lib.offline_mode() {
            return Action::Toast("Turn off Offline Mode first".into());
        }
        let net = ctx.net.state();
        if !net.enabled || net.ip.is_none() {
            return Action::Toast("Connect to Wi-Fi first".into());
        }
        self.phase = Phase::Checking;
        let token = self.next_token(TOK_CHECK);
        let cfg = self.cfg.clone();
        let installed = crate::sysinfo::installed_release().cloned();
        let caps = self.caps.clone().unwrap_or(DeviceCapabilities {
            system_ota: false,
            app_ota: false,
            app_status: None,
        });
        ctx.task(token, move |reply| async move {
            let result = ota::check_for_updates(
                &cfg,
                installed.as_ref(),
                env!("CARGO_PKG_VERSION"),
                &caps,
            )
            .await;
            reply.send(CheckLoaded(result));
        });
        Action::Stay
    }

    fn start_download(&mut self, ctx: &mut Ctx) -> Action {
        let Phase::Available(update) = &self.phase else {
            return Action::Stay;
        };
        if !self.can_install_here(update) {
            return Action::Toast("Updates can only be installed on the Q2 device".into());
        }
        let update = update.clone();
        let progress = DownloadProgress::new(update.size_bytes());
        self.phase = Phase::Downloading {
            update: update.clone(),
            progress: progress.clone(),
        };
        self.last_pct = u64::MAX;
        let token = self.next_token(TOK_STAGE);
        let cfg = self.cfg.clone();
        ctx.task(token, move |reply| async move {
            let result = ota::download_and_stage(&cfg, &update, progress).await;
            reply.send(StageLoaded(result));
        });
        Action::Stay
    }

    fn open_install_confirm(&self, ctx: &mut Ctx) -> Action {
        let Phase::Staged { update, staged } = &self.phase else {
            return Action::Stay;
        };
        if update.is_system() {
            if let Some(level) = ctx.battery.level {
                if level < MIN_SYSTEM_UPDATE_BATTERY && !ctx.battery.plugged && !ctx.battery.charging {
                    return Action::Toast(format!(
                        "Charge battery to {MIN_SYSTEM_UPDATE_BATTERY}% or plug in USB first"
                    ));
                }
            }
        }
        let staged_apply = staged.clone();
        let (title, msg, accept) = match update {
            UpdateKind::System { tag, os_version, .. } => (
                "Install System Update?",
                format!(
                    "Install {tag} ({os_version}) and reboot\ninto recovery. Keep the card in\nand power on until finished."
                ),
                "Install & Reboot",
            ),
            UpdateKind::App { app_version, .. } => (
                "Install App Update?",
                format!(
                    "Install Q2 Navidrome {app_version} and\nrestart the player. Rolls back\nautomatically if startup fails."
                ),
                "Install & Restart",
            ),
        };
        Action::Push(Box::new(Confirm::new(title, msg, accept, move |ctx| {
            ctx.requests.push(Request::ApplyUpdate(staged_apply.clone()));
            Action::Pop
        })))
    }

    fn open_rollback_confirm(&self) -> Action {
        Action::Push(Box::new(Confirm::new(
            "Rollback App Update?",
            "Revert to the previous app version\nand restart the player.",
            "Rollback & Restart",
            move |ctx| {
                ctx.requests.push(Request::RollbackApp);
                Action::Pop
            },
        )))
    }
}

impl Screen for SoftwareUpdate {
    fn clickable(&self, x: i32, y: i32) -> bool {
        self.list.hit(x, y).is_some()
    }

    fn click(&mut self, x: i32, y: i32, ctx: &mut Ctx) -> Action {
        if self.list.select_at(x, y) {
            self.event(Event::Center, ctx)
        } else {
            Action::None
        }
    }

    fn script_ready(&self) -> bool {
        !matches!(self.phase, Phase::Checking | Phase::Downloading { .. })
    }

    #[cfg(test)]
    fn audit(&self) -> crate::ui::hierarchy::Surface {
        crate::ui::hierarchy::Surface::list(&self.list)
    }

    fn title(&self) -> String {
        "Software Update".into()
    }

    fn enter(&mut self, ctx: &mut Ctx) {
        if !self.entered {
            let cfg = self.cfg.clone();
            ctx.spawn_blocking(TOK_CAPS, move |blocking, reply| {
                reply.send(CapsLoaded(ota::probe_capabilities(blocking, &cfg)));
            });
            self.entered = true;
        }
        self.refresh_rows(ctx);
    }

    fn leave(&mut self, _ctx: &mut Ctx) {
        if let Phase::Downloading { progress, .. } = &self.phase {
            progress.cancel();
        }
    }

    fn event(&mut self, ev: Event, ctx: &mut Ctx) -> Action {
        match ev {
            Event::WheelEnd => {
                self.list.end_spin();
                Action::None
            }
            Event::Scroll(t) => {
                self.list.wheel(t, ctx.now);
                Action::None
            }
            Event::Center => {
                let Some(RowAction::Cmd(cmd)) = self.list.selected_row().map(|r| r.action.clone())
                else {
                    return Action::None;
                };
                let action = match cmd {
                    CMD_CHECK => self.start_check(ctx),
                    CMD_DOWNLOAD => self.start_download(ctx),
                    CMD_CANCEL => {
                        if let Phase::Downloading { progress, .. } = &self.phase {
                            progress.cancel();
                        }
                        self.token = self.token.wrapping_add(1);
                        self.phase = Phase::Idle;
                        Action::Toast("Update cancelled".into())
                    }
                    CMD_INSTALL => self.open_install_confirm(ctx),
                    CMD_DISCARD => {
                        if let Phase::Staged { staged, .. } = &self.phase {
                            let cfg = self.cfg.clone();
                            let staged = staged.clone();
                            ctx.spawn_blocking(0, move |blocking, _| {
                                ota::discard_staged(blocking, &cfg, &staged);
                            });
                        }
                        self.phase = Phase::Idle;
                        Action::Toast("Staged update removed".into())
                    }
                    CMD_ROLLBACK => self.open_rollback_confirm(),
                    _ => Action::None,
                };
                self.refresh_rows(ctx);
                action
            }
            _ => Action::None,
        }
    }

    fn loaded(&mut self, token: u64, data: Box<dyn std::any::Any + Send>, ctx: &mut Ctx) {
        let data = match data.downcast::<CapsLoaded>() {
            Ok(loaded) => {
                if token == TOK_CAPS {
                    self.caps = Some(loaded.0);
                    self.refresh_rows(ctx);
                }
                return;
            }
            Err(d) => d,
        };
        let data = match data.downcast::<CheckLoaded>() {
            Ok(loaded) => {
                if !self.token_matches(token, TOK_CHECK) {
                    return;
                }
                self.phase = match loaded.0 {
                    Ok(CheckOutcome::UpToDate { latest_tag, .. }) => Phase::UpToDate { latest_tag },
                    Ok(CheckOutcome::Available(update)) => Phase::Available(update),
                    Err(msg) => Phase::Error(msg),
                };
                self.refresh_rows(ctx);
                return;
            }
            Err(d) => d,
        };
        if let Ok(loaded) = data.downcast::<StageLoaded>() {
            if !self.token_matches(token, TOK_STAGE) {
                return;
            }
            let prev_update = match &self.phase {
                Phase::Downloading { update, .. } => Some(update.clone()),
                _ => None,
            };
            self.phase = match (loaded.0, prev_update) {
                (Ok(staged), Some(update)) => Phase::Staged { update, staged },
                (Err(msg), _) if msg == "Download cancelled" => Phase::Idle,
                (Err(msg), _) => Phase::Error(msg),
                (Ok(_), None) => Phase::Idle,
            };
            self.refresh_rows(ctx);
        }
    }

    fn tick(&mut self, ctx: &mut Ctx) -> bool {
        if let Phase::Downloading { progress, .. } = &self.phase {
            let (done, total, stage) = progress.snapshot();
            let pct = if total > 0 { (done * 100) / total } else { 0 };
            let key = (pct << 2) | (stage as u64);
            if key != self.last_pct && self.last_draw.elapsed() >= Duration::from_millis(200) {
                self.last_pct = key;
                self.last_draw = Instant::now();
                self.refresh_rows(ctx);
                return true;
            }
        }
        false
    }

    fn animate(&mut self, now: Instant) -> bool {
        self.list.animate(now)
    }

    fn draw(&mut self, d: &mut Draw, area: Rect) {
        if let Phase::Downloading { progress, .. } = &self.phase {
            let (done, total, stage) = progress.snapshot();
            let bar_area = Rect::new(area.x, area.bottom() - 48, area.w, 48);
            let list_area = Rect::new(area.x, area.y, area.w, (area.h - 48).max(0));
            self.list.draw(d, list_area);
            let bar = Rect::new(area.x + 24, bar_area.y + 10, area.w - 48, 12);
            let (cur, max) = match stage {
                StagePhase::Downloading => (done, total.max(1)),
                StagePhase::Verifying | StagePhase::Staging => (100, 100),
            };
            crate::ui::progress_bar(d.c, &d.theme, bar, cur, max);
            let label = match stage {
                StagePhase::Downloading if total > 0 => format!("{}%", (done * 100 / total).min(100)),
                StagePhase::Downloading => "Downloading…".into(),
                StagePhase::Verifying => "Verifying…".into(),
                StagePhase::Staging => "Staging…".into(),
            };
            d.fonts.draw_centered(
                d.c,
                &label,
                area.x + area.w / 2,
                bar_area.y + 26,
                14,
                Weight::Regular,
                d.theme.muted,
            );
        } else {
            self.list.draw(d, area);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Battery;
    use crate::ui::settings_tests::fixture;

    #[test]
    fn system_update_requires_sufficient_battery_unless_plugged_in() {
        let mut app = fixture();
        app.player.shutdown();
        app.background = false;
        let mut screen = SoftwareUpdate::new();
        let update = UpdateKind::System {
            tag: "v0.1.2".into(),
            os_version: "V0.16".into(),
            player_commit: "a".repeat(40),
            archive_url: "https://github.com/q2-nova/q2-player/releases/download/v0.1.2/update.tar".into(),
            archive_sha256: "b".repeat(64),
            archive_bytes: 34 * 1024 * 1024,
        };
        let staged = StagedUpdate::System {
            tag: "v0.1.2".into(),
            os_version: "V0.16".into(),
            archive_sha256: "b".repeat(64),
        };
        screen.phase = Phase::Staged { update, staged };
        app.push(Box::new(screen));
        let id = app.top_id();

        app.battery = Battery { level: Some(15), plugged: false, charging: false };
        let res = app.with_screen(id, |s, ctx| s.event(Event::Center, ctx)).unwrap();
        assert!(matches!(res, Action::Toast(msg) if msg.contains("25%")), "expected low-battery guard");

        app.battery = Battery { level: Some(15), plugged: true, charging: true };
        let res = app.with_screen(id, |s, ctx| s.event(Event::Center, ctx)).unwrap();
        assert!(matches!(res, Action::Push(_)), "plugged-in device should proceed to confirmation");
    }

    #[test]
    fn offline_mode_blocks_update_check_with_plain_notice() {
        let mut app = fixture();
        app.player.shutdown();
        app.background = false;
        app.lib.set_offline_mode(true);
        app.push(Box::new(SoftwareUpdate::new()));
        let id = app.top_id();
        let res = app.with_screen(id, |s, ctx| s.event(Event::Center, ctx)).unwrap();
        assert!(matches!(res, Action::Toast(msg) if msg.contains("Offline Mode")));
    }
}

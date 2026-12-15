//! Accept guest Wi-Fi terms or sign in to Delta directly on the player (no phone AP).

use super::text::{Edit, TextEntry};
use crate::gfx::Rect;
use crate::input::Event;
use crate::ui::list::{ListView, Row, RowAction};
use crate::ui::portal::State;
use crate::ui::state::View;
use crate::ui::{Action, Ctx, Draw, Screen};
use std::time::Instant;
use zeroize::Zeroizing;

const ACCOUNT: u32 = 3;
const DONE: u32 = 7;
const AGREE: u32 = 9;
const USE_SAVED: u32 = 10;

enum Entry {
    Account(TextEntry),
    Password {
        user: Zeroizing<String>,
        field: TextEntry,
    },
    Otp(TextEntry),
}

impl Entry {
    fn field(&self) -> &TextEntry {
        match self {
            Self::Account(field) | Self::Password { field, .. } | Self::Otp(field) => field,
        }
    }

    fn field_mut(&mut self) -> &mut TextEntry {
        match self {
            Self::Account(field) | Self::Password { field, .. } | Self::Otp(field) => field,
        }
    }
}

pub(super) struct PortalScreen {
    check_on_enter: bool,
    state: State,
    list: ListView,
    entry: Option<Entry>,
    wheel_login: bool,
    guest_attempted: bool,
    last_user: String,
}

impl PortalScreen {
    pub(super) fn wifi() -> Self {
        Self {
            check_on_enter: true,
            state: State::Idle,
            list: ListView::settings(true),
            entry: None,
            wheel_login: false,
            guest_attempted: false,
            last_user: String::new(),
        }
    }

    fn update_offer(&mut self, ctx: &mut Ctx) {
        if !self.check_on_enter {
            if ctx.portal.state == State::Checking {
                self.guest_attempted = false;
            }
            if ctx.portal.state == State::Guest && !self.guest_attempted {
                ctx.portal.observe(&ctx.net.state());
                if ctx.portal.state == State::Guest {
                    self.guest_attempted = true;
                    ctx.portal.guest();
                }
            }
        }
        self.refresh(ctx);
    }

    fn refresh(&mut self, ctx: &Ctx) {
        let state = ctx.portal.state.clone();
        if self.state != state {
            self.state = state;
        }
        if self.wheel_login && self.state == State::Credentials {
            if !matches!(self.entry, Some(Entry::Account(_) | Entry::Password { .. })) {
                self.entry = Some(Entry::Account(TextEntry::capture(
                    "SkyMiles Account",
                    &self.last_user,
                    false,
                )));
            }
        } else if self.state == State::Otp {
            if !matches!(self.entry, Some(Entry::Otp(_))) {
                self.entry = Some(Entry::Otp(TextEntry::capture("Verification Code", "", true)));
            }
        } else {
            self.entry = None;
            if matches!(self.state, State::Checking | State::Delta | State::Online) {
                self.wheel_login = false;
            }
        }
        let rows = self.rows(saved_account(ctx).is_some());
        let first_action = rows
            .iter()
            .position(|row| !matches!(row.action, RowAction::None));
        self.list.set_rows(rows);
        if self
            .list
            .selected_row()
            .is_some_and(|row| matches!(row.action, RowAction::None))
        {
            if let Some(index) = first_action {
                self.list.select(index);
            }
        }
    }

    fn rows(&self, saved: bool) -> Vec<Row> {
        match &self.state {
            State::Online => vec![
                Row::new("Internet Available", RowAction::None),
                Row::new("Done", RowAction::Cmd(DONE)),
            ],
            State::Terms => vec![
                Row::new("Terms & Conditions apply", RowAction::None),
                Row::new("Agree", RowAction::Cmd(AGREE)),
            ],
            State::Delta => {
                let mut rows = Vec::new();
                if saved {
                    rows.push(
                        Row::new("Use Saved Account", RowAction::Cmd(USE_SAVED))
                            .detail("From config.toml on the card"),
                    );
                }
                rows.push(Row::screen("Enter SkyMiles Details", ACCOUNT).detail("Use the wheel"));
                rows
            }
            _ => Vec::new(),
        }
    }

    fn failure(&self) -> Option<&str> {
        match &self.state {
            State::Failed(message) => Some(message),
            State::Guest if self.guest_attempted => Some("Wi-Fi still needs sign-in"),
            State::Unsupported => Some("This Wi-Fi sign-in is not supported automatically"),
            State::Unknown => Some("Couldn't verify internet access"),
            State::Idle => Some("Wi-Fi sign-in stopped"),
            _ => None,
        }
    }

    fn retry(&mut self, ctx: &mut Ctx) {
        self.guest_attempted = false;
        ctx.portal.check();
    }

    fn return_to_delta(&mut self, ctx: &mut Ctx) {
        self.wheel_login = false;
        self.entry = None;
        ctx.portal.check();
        self.refresh(ctx);
    }

    fn edit_event(&mut self, ev: Event, ctx: &mut Ctx) -> Action {
        let Some(entry) = &mut self.entry else {
            return Action::None;
        };
        match entry.field_mut().edit(ev) {
            Edit::Editing => {}
            Edit::Back => {
                self.return_to_delta(ctx);
                return Action::Stay;
            }
            Edit::Done => {
                let text = Zeroizing::new(entry.field_mut().take_text());
                if text.is_empty() {
                    return Action::Toast("Enter your sign-in details".into());
                }
                match self.entry.take() {
                    Some(Entry::Account(_)) => {
                        let user = Zeroizing::new(text.trim().to_owned());
                        if user.is_empty() {
                            self.entry = Some(Entry::Account(TextEntry::capture(
                                "SkyMiles Account",
                                &self.last_user,
                                false,
                            )));
                        } else {
                            self.last_user = user.to_string();
                            self.entry = Some(Entry::Password {
                                user,
                                field: TextEntry::capture_secret("SkyMiles Password"),
                            });
                        }
                    }
                    Some(Entry::Password { user, .. }) => {
                        ctx.portal.submit_credentials(user, text);
                        self.refresh(ctx);
                    }
                    Some(Entry::Otp(_)) => {
                        let code = Zeroizing::new(text.trim().to_owned());
                        ctx.portal.submit_otp(code);
                        self.refresh(ctx);
                    }
                    None => {}
                }
            }
        }
        Action::None
    }
}

impl Screen for PortalScreen {
    fn clickable(&self, x: i32, y: i32) -> bool {
        if let Some(entry) = &self.entry {
            return entry.field().clickable(x, y);
        }
        self.list.retry_hit(x, y) || self.list.hit(x, y).is_some()
    }

    fn click(&mut self, x: i32, y: i32, ctx: &mut Ctx) -> Action {
        let hit = if let Some(entry) = &mut self.entry {
            entry.field_mut().select_cell(x, y)
        } else {
            self.list.retry_hit(x, y) || self.list.select_at(x, y)
        };
        if hit { self.event(Event::Center, ctx) } else { Action::None }
    }

    #[cfg(test)]
    fn audit(&self) -> crate::ui::hierarchy::Surface {
        use crate::ui::hierarchy::Surface;
        if let Some(entry) = &self.entry {
            return entry.field().audit();
        }
        if self.failure().is_some() {
            return Surface::widget("Portal Status", "Retry".into());
        }
        if matches!(
            self.state,
            State::Checking | State::Working | State::Credentials | State::Otp
        ) {
            return Surface::widget("Portal Status", "Loading".into());
        }
        Surface::list(&self.list)
    }

    fn title(&self) -> String {
        if let Some(entry) = &self.entry {
            return entry.field().title();
        }
        match &self.state {
            State::Delta => "Delta Wi-Fi",
            State::Terms => "Wi-Fi Agreement",
            _ => "Wi-Fi Sign-In",
        }
        .into()
    }

    fn enter(&mut self, ctx: &mut Ctx) {
        if std::mem::take(&mut self.check_on_enter) {
            ctx.portal.observe(&ctx.net.state());
            if !matches!(ctx.portal.state, State::Guest | State::Checking) {
                ctx.portal.check();
            }
        }
        self.update_offer(ctx);
    }

    fn portal_changed(&mut self, ctx: &mut Ctx) {
        self.update_offer(ctx);
    }

    fn network_changed(&mut self, ctx: &mut Ctx) {
        self.update_offer(ctx);
    }

    fn leave(&mut self, ctx: &mut Ctx) {
        self.wheel_login = false;
        self.guest_attempted = false;
        self.entry = None;
        ctx.portal.cancel();
    }

    fn interrupted(&mut self, ctx: &mut Ctx) {
        self.leave(ctx);
        self.check_on_enter = true;
        self.state = State::Idle;
    }

    fn event(&mut self, ev: Event, ctx: &mut Ctx) -> Action {
        if self.entry.is_some() {
            ctx.portal.observe(&ctx.net.state());
            if !matches!(ctx.portal.state, State::Credentials | State::Otp) {
                self.refresh(ctx);
                return Action::Stay;
            }
            return self.edit_event(ev, ctx);
        }
        if matches!(ev, Event::Back) {
            if self.wheel_login {
                ctx.portal.observe(&ctx.net.state());
                self.return_to_delta(ctx);
                return Action::Stay;
            }
            return Action::Pop;
        }
        if self.failure().is_some() && matches!(ev, Event::Center) {
            self.retry(ctx);
            self.refresh(ctx);
            return Action::None;
        }
        match ev {
            Event::Scroll(ticks) => {
                self.list.wheel(ticks, ctx.now);
            }
            Event::WheelEnd => self.list.end_spin(),
            Event::Center => {
                match self.list.selected_row().map(|row| &row.action) {
                    Some(RowAction::Cmd(AGREE)) => {
                        ctx.portal.observe(&ctx.net.state());
                        ctx.portal.accept();
                    }
                    Some(RowAction::Cmd(ACCOUNT)) => {
                        ctx.portal.observe(&ctx.net.state());
                        if ctx.portal.state == State::Delta {
                            self.wheel_login = true;
                            ctx.portal.begin_login();
                        }
                    }
                    Some(RowAction::Cmd(USE_SAVED)) => {
                        ctx.portal.observe(&ctx.net.state());
                        if let (State::Delta, Some((user, password))) =
                            (&ctx.portal.state, saved_account(ctx))
                        {
                            ctx.portal.login_saved(user, password);
                        }
                    }
                    Some(RowAction::Cmd(DONE)) => return Action::Pop,
                    _ => {}
                }
                self.update_offer(ctx);
            }
            _ => {}
        }
        Action::None
    }

    fn draw(&mut self, d: &mut Draw, area: Rect) {
        if let Some(entry) = &mut self.entry {
            self.list.clear_hit_targets();
            entry.field_mut().draw(d, area);
        } else if let Some(text) = self.failure() {
            let target = crate::ui::state::draw_target(d, area, View::Failed { text, retry: true });
            self.list.set_state_target(target);
        } else if matches!(
            self.state,
            State::Checking | State::Working | State::Credentials | State::Otp
        ) {
            self.list.draw_state(d, area, View::Loading);
        } else {
            self.list.draw(d, area);
        }
    }

    fn animate(&mut self, now: Instant) -> bool {
        if let Some(entry) = &mut self.entry {
            entry.field_mut().animate(now)
        } else {
            self.list.animate(now)
        }
    }

    fn script_ready(&self) -> bool {
        if self.entry.is_some() {
            return true;
        }
        !matches!(
            self.state,
            State::Checking | State::Working | State::Credentials | State::Otp
        )
    }
}

/// The Delta account in config.toml's `[portal.delta]`, when complete.
fn saved_account(ctx: &Ctx) -> Option<(zeroize::Zeroizing<String>, zeroize::Zeroizing<String>)> {
    ctx.config.portal.delta.as_ref().and_then(|account| account.sign_in())
}

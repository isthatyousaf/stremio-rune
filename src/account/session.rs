//! Respect Core's device-local profile timeout and require server validation for PINs.
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rune::{Tx, WindowEvent};
use stremio_core::types::profile::{Profile, ProfileData, Settings, UserId};

use crate::{Page, State, engine::Desktop};

pub(crate) fn current(p: &Profile) -> Option<&ProfileData> {
    let u = &p.auth.as_ref()?.user;
    u.premium_prefs
        .as_ref()?
        .user_profiles
        .as_ref()?
        .get(&u.id.0)
}

pub(crate) fn has_profiles(p: &Profile) -> bool {
    p.auth.as_ref().is_some_and(|a| {
        a.user
            .premium_prefs
            .as_ref()
            .and_then(|prefs| prefs.user_profiles.as_ref())
            .is_some_and(|m| {
                !m.is_empty()
                    && (m.len() > 1
                        || p.has_feature::<Desktop>(|f| f.profiles > 1)
                        || m.values().any(|p| p.has_pin == Some(true)))
            })
    })
}

fn applies(p: &Profile) -> bool {
    has_profiles(p)
        && (current(p).is_some_and(|c| c.has_pin == Some(true) || c.locked == Some(true))
            || p.auth
                .as_ref()
                .and_then(|a| a.user.premium_prefs.as_ref())
                .and_then(|prefs| prefs.user_profiles.as_ref())
                .is_some_and(|m| m.len() > 1))
}

fn startup_age(settings: &Settings, now: DateTime<Utc>) -> Option<Duration> {
    let Some(ms) = settings.profile_lock_timeout else {
        return Some(Duration::ZERO);
    };
    let age = now
        .signed_duration_since(settings.profile_lock_last_activity?)
        .to_std()
        .ok()?;
    (age < Duration::from_millis(ms.into())).then_some(age)
}

pub(crate) struct Session {
    pub locked: bool,
    activity: Instant,
    wall_time: DateTime<Utc>,
    pub launch: Option<Launch>,
}

pub(crate) enum Launch {
    Link(String),
    Files(Vec<std::path::PathBuf>),
}

impl Session {
    pub(crate) fn restore(p: &Profile) -> Self {
        let now = Utc::now();
        let age = startup_age(&p.settings, now);
        let locked =
            applies(p) && (age.is_none() || current(p).is_some_and(|c| c.locked == Some(true)));
        let age = age.unwrap_or_default();
        Self {
            locked,
            activity: Instant::now() - age,
            wall_time: now - age,
            launch: None,
        }
    }

    fn elapsed(&self) -> Duration {
        // Linux monotonic time can exclude suspension. Keep wall time as a second clock.
        self.activity
            .elapsed()
            .max((Utc::now() - self.wall_time).to_std().unwrap_or_default())
    }

    pub(crate) fn touch(&mut self) {
        self.activity = Instant::now();
        self.wall_time = Utc::now();
    }
}

impl State {
    pub(crate) fn session_input(&mut self, e: &WindowEvent, tx: &mut Tx) -> bool {
        if !self.session.locked
            && matches!(
                e,
                WindowEvent::PointerMoved { .. }
                    | WindowEvent::PointerButton { .. }
                    | WindowEvent::Key(_)
                    | WindowEvent::Wheel { .. }
                    | WindowEvent::Touch { .. }
            )
        {
            // Check a wake from idle before resetting the inactivity timer.
            if self.session.elapsed() >= Duration::from_secs(1) && self.session_poll(tx) {
                return true;
            }
            self.session.touch();
        }
        false
    }
    pub(crate) fn remember_activity(&self) {
        let save = {
            let m = self.core.read();
            applies(&m.ctx.profile)
                && m.ctx
                    .profile
                    .settings
                    .profile_lock_timeout
                    .is_some_and(|ms| ms > 0)
        };
        if save {
            let activity = (!self.session.locked).then(|| Utc::now() - self.session.elapsed());
            self.update_settings(|s| s.profile_lock_last_activity = activity);
        }
    }

    pub(crate) fn session_poll(&mut self, tx: &mut Tx) -> bool {
        if self.session.locked {
            return false;
        }
        let (force, ms) = {
            let m = self.core.read();
            let p = &m.ctx.profile;
            if !applies(p) {
                return false;
            }
            (
                current(p).is_some_and(|c| c.locked == Some(true)),
                p.settings.profile_lock_timeout,
            )
        };
        if !force {
            let Some(ms) = ms.filter(|ms| *ms > 0) else {
                return false;
            };
            if self
                .playing
                .as_ref()
                .is_some_and(|p| !p.state.idle && !p.state.paused && !p.state.eof)
            {
                self.session.touch();
            }
            let remaining = Duration::from_millis(ms.into()).saturating_sub(self.session.elapsed());
            if !remaining.is_zero() {
                tx.wake_after(remaining);
                return false;
            }
        }
        self.session.locked = true;
        self.remember_activity();
        self.history.clear();
        self.toast = None;
        self.torrent_pending = false;
        self.show(Page::Profiles);
        true
    }

    pub(crate) fn start_session(&mut self) {
        self.session.locked = false;
        self.session.touch();
        self.remember_activity();
        self.home();
        if let Some(intent) = self.session.launch.take() {
            match intent {
                Launch::Link(link) => self.open_link(&link),
                Launch::Files(paths) => self.desktop_files(&paths),
            }
        }
    }

    pub(crate) fn select_profile(&mut self, id: UserId, tx: &mut Tx) {
        if self.account.waiting {
            return;
        }
        let selection = {
            let m = self.core.read();
            m.profiles
                .profiles
                .iter()
                .find(|p| p.id == id)
                .map(|p| (p.selected == Some(true), p.has_pin, p.locked))
        };
        let Some((same, needs_pin, locked)) = selection else {
            return;
        };
        if locked {
            self.account.error =
                Some("This profile is locked. Check your Stremio subscription.".into());
            return;
        }
        self.account.error = None;
        if same && !needs_pin {
            if self.session.locked {
                self.start_session();
            } else {
                self.back();
            }
            return;
        }
        self.account.switch_to = Some(id);
        if needs_pin {
            tx.focus("profile-pin", false);
        } else {
            self.switch_profile();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_time_includes_sleep_and_ignores_backward_wall_clock_changes() {
        let mut session = Session {
            locked: false,
            launch: None,
            activity: Instant::now(),
            wall_time: Utc::now() - Duration::from_secs(305),
        };
        assert!(session.elapsed() >= Duration::from_secs(305));
        session.touch();
        assert!(session.elapsed() < Duration::from_secs(1));
        session.wall_time = Utc::now() + Duration::from_secs(600);
        session.activity -= Duration::from_secs(301);
        assert!(session.elapsed() >= Duration::from_secs(301));
    }

    #[test]
    fn restart_respects_expiry_and_missing_or_future_activity() {
        let now = Utc::now();
        let mut settings = Settings::default();
        assert_eq!(startup_age(&settings, now), None);
        settings.profile_lock_last_activity = Some(now);
        assert_eq!(startup_age(&settings, now), None);
        settings.profile_lock_timeout = Some(300_000);
        assert_eq!(
            startup_age(&settings, now + Duration::from_secs(299)),
            Some(Duration::from_secs(299))
        );
        assert_eq!(startup_age(&settings, now + Duration::from_secs(300)), None);
        assert_eq!(startup_age(&settings, now - Duration::from_secs(10)), None);
        settings.profile_lock_timeout = None;
        assert_eq!(
            startup_age(&settings, now + Duration::from_secs(9000)),
            Some(Duration::ZERO)
        );
    }
}

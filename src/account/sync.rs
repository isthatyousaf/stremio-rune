//! Refresh account data after returning from another window. Coalesce fast
//! focus changes and keep an outstanding add-on edit safe from stale pulls.
use std::time::{Duration, Instant};

use rune::Tx;

use crate::State;

#[derive(Default)]
pub(crate) struct FocusSync {
    away: bool,
    due: Option<Instant>,
    last: Option<Instant>,
}

impl State {
    pub(crate) fn window_focus(&mut self, focused: bool) {
        self.controller.focused = focused;
        let sync = &mut self.focus_sync;
        if !focused {
            sync.away = true;
            sync.due = None;
        } else if std::mem::take(&mut sync.away) {
            let now = Instant::now();
            sync.due = Some(sync.last.map_or(now, |t| t + Duration::from_secs(5)));
            (self.wake)();
        }
    }

    pub(crate) fn poll_focus_sync(&mut self, tx: &mut Tx) {
        let sync = &mut self.focus_sync;
        let Some(due) = sync.due else { return };
        if self.session.locked
            || self.account.waiting
            || self.core.read().ctx.profile.auth.is_none()
        {
            sync.due = None;
            return;
        }
        let delay = due.saturating_duration_since(Instant::now());
        if !delay.is_zero() {
            tx.wake_after(delay);
            return;
        }
        sync.due = None;
        sync.last = Some(Instant::now());
        self.core.sync();
    }
}

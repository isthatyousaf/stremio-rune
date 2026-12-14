//! Home page timers run only while their associated content is visible.
use crate::{Page, State, engine::Field, playback::saved_selection};
use rune::Tx;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};
use stremio_core::{
    models::common::spotlight_items,
    runtime::msg::{
        Action, ActionLiveTvContinueWatching, ActionLiveTvGuide, ActionMetaDetails, ActionPlayer,
    },
    types::streams::StreamsItemKey,
};

const SLIDE: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(crate) struct Board {
    pub index: usize,
    pub welcome_step: usize,
    pub paused: Option<bool>,
    pub reduced: Cell<bool>,
    pub visible: bool,
    pub count: usize,
    pub fraction: f32,
    last: Option<Instant>,
    refresh: Option<Instant>,
}

impl Board {
    pub fn paused(&self) -> bool {
        self.paused.unwrap_or_else(|| self.reduced.get())
    }

    pub fn select(&mut self, index: usize) {
        self.paused = Some(true);
        self.index = index;
        self.fraction = 0.;
        self.last = None;
    }

    pub fn toggle(&mut self) {
        self.paused = Some(!self.paused());
        self.last = None;
    }

    fn advance(&mut self, now: Instant, count: usize, tx: &mut Tx) -> bool {
        if self.count != count {
            self.count = count;
            if self.index >= count {
                self.index = 0;
            }
            self.fraction = 0.;
            self.last = None;
        }
        if count < 2 || self.paused() {
            self.last = None;
            return false;
        }
        let elapsed = self
            .last
            .replace(now)
            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        // A 3.5 rem pager segment needs about one pixel of progress per tick.
        tx.wake_after(Duration::from_millis(140));
        self.fraction += elapsed.as_secs_f32() / SLIDE.as_secs_f32();
        if self.fraction >= 1. {
            self.index = (self.index + 1) % count;
            self.fraction = 0.;
        }
        !elapsed.is_zero()
    }
}

impl State {
    pub(crate) fn board_poll(&mut self, tx: &mut Tx) -> bool {
        let now = Instant::now();
        let mut changed = false;
        if self.playing.is_none()
            && self.page == Page::Board
            && self.board.visible
            && !self.show_welcome(&self.core.read().ctx.profile)
            && self.menu.is_none()
        {
            let count = spotlight_items(self.core.read().board.spotlight.iter()).len();
            changed = self.board.advance(now, count, tx);
        } else {
            self.board.last = None;
        }
        let refresh = {
            let model = self.core.read();
            if self.playing.is_some() {
                model
                    .player
                    .meta_item
                    .as_ref()
                    .and_then(|page| page.content.as_ref()?.ready())
                    .is_some_and(|item| item.is_live())
                    .then_some((Field::Player, Action::Player(ActionPlayer::RefreshLive)))
            } else {
                match self.page {
                    Page::Board if !model.live_resume.catalog.is_empty() => Some((
                        Field::LiveResume,
                        Action::LiveTvContinueWatching(ActionLiveTvContinueWatching::RefreshLive),
                    )),
                    Page::Discover if model.guide.selected.is_some() => Some((
                        Field::Guide,
                        Action::LiveTvGuide(ActionLiveTvGuide::RefreshLive),
                    )),
                    Page::Details { .. }
                        if model.details.meta_items.iter().any(|page| {
                            page.content
                                .as_ref()
                                .and_then(|r| r.ready())
                                .is_some_and(|item| item.is_live())
                        }) =>
                    {
                        Some((
                            Field::Details,
                            Action::MetaDetails(ActionMetaDetails::RefreshLive),
                        ))
                    }
                    _ => None,
                }
            }
        };
        if let Some((field, action)) = refresh {
            if self.board.refresh.is_some_and(|deadline| deadline <= now) {
                self.core.send(field, action);
                self.board.refresh = None;
                changed = true;
            }
            let next = self
                .board
                .refresh
                .get_or_insert(now + Duration::from_secs(30));
            tx.wake_after(next.saturating_duration_since(now));
        } else {
            self.board.refresh = None;
        }
        changed
    }

    pub(crate) fn resume_or_open(&mut self, page: &Page, title: &str) {
        if let Page::Details { id, .. } = page {
            let selection = {
                let m = self.core.read();
                m.ctx
                    .library
                    .items
                    .get(id)
                    .filter(|item| item.state.time_offset > 0)
                    .and_then(|item| item.state.video_id.as_ref())
                    .and_then(|video_id| {
                        m.ctx.streams.items.get(&StreamsItemKey {
                            meta_id: id.clone(),
                            video_id: video_id.clone(),
                        })
                    })
                    .map(saved_selection)
            };
            if let Some(selection) = selection {
                self.play(selection, title.to_owned());
                return;
            }
        }
        self.go(page.clone());
    }
}

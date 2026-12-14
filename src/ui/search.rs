//! The feed is fetched once on demand. Typing runs Core's local autocomplete.
//! Only submitting a regular text query loads search-enabled add-on catalogs.
use super::{Ui, button, scroll};
use crate::{
    Page, State,
    engine::{Index, Models},
};
use rune::{Align, El, Key, KeyEvent, Side, TextStyle, Tx, col, row, text_input};
use std::{
    cmp::Reverse,
    time::{Duration, Instant},
};
use stremio_core::runtime::msg::ActionCtx;

#[derive(Default)]
pub(crate) struct Suggestions {
    open: bool,
    query: String,
    due: Option<Instant>,
    selected: Option<usize>,
    results: Vec<String>,
}

fn eligible(query: &str) -> bool {
    !query.is_empty()
        && query.len() <= 180
        && !query.contains("://")
        && !query.to_ascii_lowercase().starts_with("magnet:")
}

fn entries(state: &Suggestions, model: &Models) -> (Vec<String>, Vec<String>) {
    let mut recent = model
        .ctx
        .search_history
        .items
        .iter()
        .filter(|(q, _)| eligible(q))
        .collect::<Vec<_>>();
    recent.sort_by_key(|(_, time)| Reverse(**time));
    let history = recent
        .into_iter()
        .take(8)
        .map(|(q, _)| q.clone())
        .collect::<Vec<_>>();
    let suggestions = if state.due.is_none() && eligible(&state.query) {
        state.results.clone()
    } else {
        vec![]
    };
    (history, suggestions)
}

impl State {
    fn search_focus(&mut self, focused: bool) {
        if focused && !matches!(self.page, Page::Search(_)) {
            self.go(Page::Search(String::new()));
        }
        self.suggestions.open = focused;
        self.suggestions.selected = None;
        if focused && self.index.as_ref().is_none_or(|idx| idx.query.is_closed()) {
            self.index = Some(Index::start(self.wake.clone()));
        }
    }

    pub(crate) fn poll_search(&mut self, tx: &mut Tx) -> bool {
        if !self.suggestions.open || !matches!(self.page, Page::Search(_)) || self.playing.is_some()
        {
            return false;
        }
        let query = self.search.text.trim();
        let now = Instant::now();
        if self.suggestions.query != query {
            self.suggestions.query = query.to_owned();
            self.suggestions.results.clear();
            self.suggestions.selected = None;
            self.suggestions.due = eligible(query).then_some(now + Duration::from_millis(250));
        }
        let Some(index) = &mut self.index else {
            return false;
        };
        if let Some(due) = self.suggestions.due {
            if due > now {
                tx.wake_after(due - now);
            } else {
                self.suggestions.due = None;
                let _ = index.query.send(query.to_owned());
            }
        }
        if index.results.has_changed().unwrap_or(false) {
            let answer = index.results.borrow_and_update();
            if answer.0 == query {
                self.suggestions.results = answer.1.clone();
                return true;
            }
        }
        false
    }

    fn search_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        if e.key == Key::Escape {
            self.suggestions.open = false;
            tx.blur();
            return true;
        }
        if !matches!(e.key, Key::Down | Key::Up | Key::Enter) {
            return false;
        }
        let (history, suggestions) = entries(&self.suggestions, &self.core.read());
        let n = history.len() + suggestions.len();
        if n == 0 {
            return false;
        }
        self.suggestions.open = true;
        let next = match (&e.key, self.suggestions.selected) {
            (Key::Enter, Some(i)) => {
                let Some(query) = history.into_iter().chain(suggestions).nth(i) else {
                    return false;
                };
                self.go(Page::Search(query));
                tx.blur();
                return true;
            }
            (Key::Down, None) => 0,
            (Key::Up, None) => n - 1,
            (Key::Down, Some(i)) => (i + 1) % n,
            (Key::Up, Some(i)) => (i + n - 1) % n,
            _ => return false,
        };
        self.suggestions.selected = Some(next);
        tx.scroll_into_view(format!("suggestion-{next}"));
        true
    }
}

impl Ui<'_> {
    pub(super) fn search(&self) -> El {
        let u = self.u;
        let filled = !self.s.search.text.is_empty();
        let floating = self.floating();
        let width = if floating { 26. * u } else { 30. * u };
        let mut bar = row()
            .key("navbar-search")
            .h(3.25 * u)
            .w(width)
            .radius(3. * u)
            .fill(self.c.surface)
            .pl(if floating { 0.25 * u } else { 1.65 * u })
            .pr(if floating { u } else { 1.4 * u })
            .gap(if floating { 0.25 * u } else { u })
            .center_y()
            .on_focus_within_change(|s: &mut State, within, _| s.search_focus(within));
        if floating {
            bar = bar.child(
                button(self.tr("Back"))
                    .key("search-back")
                    .size(2.75 * u, 2.75 * u)
                    .radius(2. * u)
                    .hover(self.c.hover)
                    .child(self.icon("chevron-back", 1.375, self.c.fg))
                    .on_press(State::home),
            );
        }
        bar = bar
            .child(
                text_input(&self.s.search, TextStyle::new(u, 400.))
                    .key("search")
                    .single_line()
                    .role("searchbox")
                    .label(self.tr("Search or paste link"))
                    .placeholder(self.tr("Search or paste link"), self.c.muted)
                    .grow(1.)
                    .min_w(0.)
                    .h_full()
                    .align_y(Align::Center)
                    .color(self.c.fg)
                    .on_edit(|s: &mut State| {
                        s.suggestions.open = true;
                        &mut s.search
                    })
                    .on_input_key(State::search_key)
                    .on_submit(|s: &mut State, tx| {
                        s.submit_search();
                        tx.blur();
                    }),
            )
            .child(
                button(if filled { "Clear" } else { "Search" })
                    .key(if filled { "search-clear" } else { "search-go" })
                    .child(self.icon(if filled { "close" } else { "search" }, 1.55, self.c.muted))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if filled {
                            s.show(Page::Search(String::new()));
                        }
                        s.search_focus(true);
                        tx.focus("search", false);
                    }),
            );
        if self.s.suggestions.open
            && matches!(self.s.page, Page::Search(_))
            && self.s.menu.is_none()
        {
            let (history, suggestions) = entries(&self.s.suggestions, self.m);
            if history.is_empty() && suggestions.is_empty() {
                return bar;
            }
            let mut menu = scroll("search-menu")
                .grow(0.)
                .w(width)
                .max_h(self.h - 6. * u)
                .anchored_fit("navbar-search", Side::Bottom, Align::Start, 0.)
                .padding(u)
                .gap(1.5 * u)
                .radius(u)
                .fill(self.c.popup)
                .shadow(8., 26., self.c.bg.alpha(0.6));
            let mut i = 0;
            for (label, items, recent) in [
                ("Search History", history, true),
                ("Search Suggestions", suggestions, false),
            ] {
                if items.is_empty() {
                    continue;
                }
                let mut heading = row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .pb(u)
                    .child(self.label(label, 0.9, 500.).color(self.c.muted));
                if recent {
                    heading = heading.child(
                        button("Clear history")
                            .key("search-clear-history")
                            .child(self.label("Clear history", 0.9, 500.).color(self.c.muted))
                            .on_press(|s: &mut State| {
                                s.suggestions.selected = None;
                                s.core.account(ActionCtx::ClearSearchHistory);
                            }),
                    );
                }
                let mut group = col().key(label).w_full().child(heading);
                for query in items {
                    let mut line = button(&query)
                        .key(format!("suggestion-{i}"))
                        .w_full()
                        .h(2.5 * u)
                        .px(u)
                        .justify_start()
                        .radius(0.7 * u)
                        .hover(self.c.hover)
                        .child(self.txt(&query, 1., 400.).truncate().grow(1.))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            s.go(Page::Search(query.clone()));
                            tx.blur();
                        });
                    if self.s.suggestions.selected == Some(i) {
                        line = line.fill(self.c.hover);
                    }
                    group = group.child(line);
                    i += 1;
                }
                menu = menu.child(group);
            }
            bar = bar.portal(super::POPOVERS, menu);
        }
        bar
    }

    pub(super) fn hints(&self) -> El {
        let u = self.u;
        let fraction = match self.layout_width() as u32 {
            0..=800 => 1.,
            801..=1300 => 0.9,
            1301..=1600 => 0.7,
            _ => 0.5,
        };
        let compact = self.layout_width() <= 640.;
        let inset = if compact { 2. } else { 4. } * u;
        let width = (self.w - self.rail_width() - 2. * u) * fraction - 2. * inset;
        let columns = if self.layout_width() <= 800. { 2. } else { 4. };
        let hint = self.c.fg.alpha(0.36);
        let mut items = row().w(width).items_start().flex_wrap();
        for (icon, label) in [
            ("trailer", "Movies, Series, YouTube & TV"),
            ("actors", "Actors, Directors & Writers"),
            ("link", "HTTP & Magnet Links"),
            ("imdb-outline", "IMDB / TVDB links"),
        ] {
            items = items.child(
                col()
                    .w(width / columns)
                    .pb(4. * u)
                    .px(if compact { 1.5 * u } else { u })
                    .items_center()
                    .gap(2. * u)
                    .child(self.icon(icon, 4., hint))
                    .child(
                        self.label(label, 1.2, 400.)
                            .font(
                                TextStyle::new(1.2 * u, 400.)
                                    .tracking(0.012 * u)
                                    .lh((1.2 * u * 1.265).round()),
                            )
                            .color(hint)
                            .w_full()
                            .wrap()
                            .align(Align::Center),
                    ),
            );
        }
        let title = self
            .label("You Can Search Anything...", 1.6, 400.)
            .font(
                TextStyle::new(1.6 * u, 400.)
                    .tracking(0.008 * u)
                    .lh((1.6 * u * 1.265).round()),
            )
            .color(hint)
            .wrap()
            .align(Align::Center);
        // Let the title and the hint group share any height reduction.
        // The content stays scrollable below the available space.
        scroll("search-hints").child(
            col()
                .w_full()
                .h((self.h - self.bar_height()).max(0.))
                .center()
                .child(
                    col()
                        .w_full()
                        .min_h(0.)
                        .shrink()
                        .items_center()
                        .px(u)
                        .child(title),
                )
                .child(col().shrink().min_h(0.).py(4. * u).child(items)),
        )
    }
}

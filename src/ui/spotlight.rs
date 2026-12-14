use super::{Ui, button};
use crate::{Page, State};
use rune::{Align, El, SurfaceFit, col, el, row};
use stremio_core::{
    constants::GENRES_LINK_CATEGORY, models::common::spotlight_items, runtime::msg::ActionCtx,
    types::resource::MetaItemPreview,
};

impl Ui<'_> {
    pub(super) fn has_spotlight(&self) -> bool {
        self.s.page == Page::Board
            && self.m.ctx.profile.settings.board_spotlight.enabled
            && (!spotlight_items(self.m.board.spotlight.iter()).is_empty()
                || self
                    .m
                    .board
                    .spotlight
                    .iter()
                    .any(|p| p.content.as_ref().is_none_or(|v| v.is_loading())))
    }

    pub(super) fn spotlight(&self) -> El {
        let u = self.u;
        let h = if self.h < 38. * u {
            (self.h - 0.5 * u).max(24. * u)
        } else {
            (self.h * 0.62).min(self.w * 0.56).clamp(38. * u, 56. * u)
        };
        let items = spotlight_items(self.m.board.spotlight.iter());
        let index = self.s.board.index.min(items.len().saturating_sub(1));
        let mut hero = el()
            .key("spotlight-hero")
            .w_full()
            .h(h - 5.5 * u)
            .on_visible(|s: &mut State, visible, _| s.board.visible = visible);
        let Some((_, m)) = items.get(index).copied() else {
            return hero.child(
                el().absolute(self.rail_width() + 2. * u, h - 18. * u)
                    .size(24. * u, 6. * u)
                    .radius(u)
                    .fill(self.c.surface),
            );
        };
        let bg = self.c.bg;
        hero = hero
            .child(
                self.s
                    .art
                    .picture(m.background.as_ref(), SurfaceFit::Fill)
                    .absolute(0., 0.)
                    .w_full()
                    .h(h)
                    .surface_anchor(Align::End, Align::Start),
            )
            .child(el().absolute(0., 0.).w_full().h(h).linear_gradient(
                std::f32::consts::FRAC_PI_2,
                [
                    (0., bg.alpha(0.9)),
                    (0.22, bg.alpha(0.76)),
                    (0.42, bg.alpha(0.43)),
                    (0.6, bg.alpha(0.14)),
                    (0.74, bg.alpha(0.)),
                ],
            ))
            .child(el().absolute(0., 0.).w_full().h(h).linear_gradient(
                0.,
                [
                    (0., bg),
                    (0.16, bg.alpha(0.46)),
                    (0.32, bg.alpha(0.)),
                    (0.82, bg.alpha(0.)),
                    (1., bg.alpha(0.78)),
                ],
            ))
            .child(self.slide(m, h));
        if items.len() > 1 {
            let length = items.len();
            let paused = self.s.board.paused();
            let control = |key: &str, icon: &'static str, label: &str| {
                button(label)
                    .key(key.to_owned())
                    .help(label)
                    .size(2.75 * u, 2.75 * u)
                    .radius(1.4 * u)
                    .fill(self.c.fg.alpha(0.12))
                    .hover(self.c.hover)
                    .child(self.icon(icon, 1.1, self.c.fg))
            };
            let mut pager = row().gap(0.4 * u).center_y().child(
                control("spotlight-prev", "chevron-back", "Previous")
                    .on_press(move |s: &mut State| s.board.select((index + length - 1) % length)),
            );
            for (i, (_, item)) in items.iter().enumerate() {
                let active = i == index;
                let width = if active { 3.5 * u } else { 1.75 * u };
                let mut bar = el()
                    .size(width, 0.3 * u)
                    .radius(0.2 * u)
                    .fill(self.c.fg.alpha(0.3));
                if active {
                    let fraction = if paused {
                        1.
                    } else {
                        self.s.board.fraction.max(0.04)
                    };
                    bar = bar.child(
                        el().size(width * fraction, 0.3 * u)
                            .radius(0.2 * u)
                            .fill(self.c.fg),
                    );
                }
                pager = pager.child(
                    button(&item.name)
                        .key(format!("slide-{i}"))
                        .role("tab")
                        .checked(active)
                        .size(width, 2.75 * u)
                        .child(bar)
                        .on_press(move |s: &mut State| s.board.select(i)),
                );
            }
            pager = pager
                .child(
                    control("spotlight-next", "chevron-forward", "Next")
                        .on_press(move |s: &mut State| s.board.select((index + 1) % length)),
                )
                .child(
                    control(
                        "spotlight-pause",
                        if paused { "play" } else { "pause" },
                        if paused { "Play" } else { "Pause" },
                    )
                    .on_press(|s: &mut State| s.board.toggle()),
                );
            hero = hero.child(
                row()
                    .key("pager")
                    .absolute(0., h - 9.3 * u)
                    .w_full()
                    .pr(2. * u)
                    .justify_end()
                    .child(pager),
            );
        }
        hero
    }

    fn slide(&self, m: &MetaItemPreview, h: f32) -> El {
        let u = self.u;
        let w = (self.w * 0.49).min(47. * u);
        let short = h < 36. * u;
        let max_h = if short { 5.5 * u } else { 7.5 * u };
        let logo_w = m
            .logo
            .as_ref()
            .and_then(|url| self.s.art.dimensions(url))
            .map_or(26. * u, |(w, h)| w as f32 / h.max(1) as f32 * max_h)
            .min(26. * u);
        let open = Page::title(m);
        let mut slide = col()
            .key("active-spotlight")
            .absolute(self.rail_width() + 2. * u, 4.8 * u)
            .w(w)
            .h(h - 10.8 * u)
            .justify_end()
            .gap(0.8 * u)
            .child(
                button(&m.name)
                    .key("spotlight-title")
                    .self_start()
                    .child(self.title_art(m, logo_w, max_h))
                    .on_press(move |s: &mut State| s.go(open.clone())),
            );
        if h > 29. * u {
            let genres = m
                .links
                .iter()
                .filter(|link| link.category == GENRES_LINK_CATEGORY)
                .map(|link| self.tr(&link.name))
                .collect::<Vec<_>>()
                .join(", ");
            let mut facts = self.facts(m, false);
            if !genres.is_empty() {
                facts = facts.child(self.txt(genres, 1., 500.).truncate().grow(1.).shrink());
            }
            slide = slide.child(facts);
        }
        if h > 32. * u
            && let Some(desc) = &m.description
        {
            slide = slide.child(
                self.paragraph(desc, 1.08, 1.75)
                    .w_full()
                    .max_lines(if short { 2 } else { 3 })
                    .color(self.c.fg.alpha(0.82)),
            );
        }
        let page = Page::title(m);
        let title = m.name.clone();
        let saved = self
            .m
            .ctx
            .library
            .items
            .get(&m.id)
            .is_some_and(|item| !item.removed);
        let item = m.clone();
        let mut actions = row()
            .w_full()
            .gap(u)
            .mt(0.5 * u)
            .child(
                button("Watch")
                    .key("spotlight-watch")
                    .h(4. * u)
                    .pl(1.75 * u)
                    .pr(2.25 * u)
                    .gap(0.85 * u)
                    .fill(self.c.accent)
                    .hover(self.c.accent.alpha(0.85))
                    .radius(2. * u)
                    .child(self.icon("play", 1.5, self.c.fg))
                    .child(self.label("Watch", 1.1, 600.))
                    .on_press(move |s: &mut State| s.resume_or_open(&page, &title)),
            )
            .child(
                self.round(
                    if saved {
                        "remove-from-library"
                    } else {
                        "add-to-library"
                    },
                    if saved {
                        "Remove from library"
                    } else {
                        "Add to library"
                    },
                    saved,
                )
                .key("spotlight-library")
                .fill(self.c.fg.alpha(0.12))
                .on_press(move |s: &mut State| {
                    s.core.account(if saved {
                        ActionCtx::RemoveFromLibrary(item.id.clone())
                    } else {
                        ActionCtx::AddToLibrary(item.clone())
                    });
                }),
            );
        if let Some(trailer) = self.trailer(m, false) {
            actions = actions.child(trailer.fill(self.c.fg.alpha(0.12)));
        }
        slide.child(actions)
    }
}

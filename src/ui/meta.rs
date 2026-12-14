//! Shared title presentation and actions for Discover, live channels and details.
use super::{Ui, button};
use crate::{Page, State, engine::Field, playback::selection};
use rune::{Align, Color, El, SurfaceFit, TextStyle, col, el, row};
use stremio_core::{
    runtime::msg::{Action, ActionCtx, ActionMetaDetails},
    types::resource::MetaItemPreview,
};

impl Ui<'_> {
    pub(super) fn paragraph(&self, text: &str, size: f32, height: f32) -> El {
        self.txt(text, size, 400.)
            .font(TextStyle::new(size * self.u, 400.).lh(height * self.u))
            .wrap()
            .w_full()
    }

    pub(super) fn title_art(&self, m: &MetaItemPreview, w: f32, h: f32) -> El {
        let mut art = el().size(w, h).center();
        if let Some(ink) = m.logo.as_ref().and_then(|url| self.s.art.logo(url)) {
            let scale = (w / ink.width as f32).min(h / ink.height as f32);
            let x = (w - ink.width as f32 * scale) * 0.5 - ink.left as f32 * scale;
            let y = (h - ink.height as f32 * scale) * 0.5 - ink.top as f32 * scale;
            return art.clip_soft(0.).child(
                self.s
                    .art
                    .picture(m.logo.as_ref(), SurfaceFit::Fit)
                    .absolute(x, y)
                    .size(ink.source.0 as f32 * scale, ink.source.1 as f32 * scale),
            );
        }
        if !self.s.art.loaded(m.logo.as_ref()) {
            art = art.child(
                self.txt(&m.name, 1.75, 600.)
                    .align(Align::Center)
                    .w_full()
                    .max_lines(2),
            );
        }
        art.child(
            self.s
                .art
                .picture(m.logo.as_ref(), SurfaceFit::Fit)
                .absolute(0., 0.)
                .size(w, h),
        )
    }

    pub(super) fn facts(&self, m: &MetaItemPreview, preview: bool) -> El {
        let u = self.u;
        let mut facts =
            row()
                .w_full()
                .center_y()
                .flex_wrap()
                .gap(if preview { u } else { 2.5 * u });
        let size = if preview { 1.25 } else { 1. };
        if preview {
            facts = facts.justify_between().px(0.4 * u);
        }
        let release = m
            .release_info
            .clone()
            .or_else(|| m.released.map(|d| d.format("%Y").to_string()));
        for value in [release.as_ref(), m.runtime.as_ref()].into_iter().flatten() {
            facts = facts.child(self.txt(value, size, 600.).truncate().shrink());
        }
        if let Some(link) = m
            .links
            .iter()
            .find(|l| l.category.eq_ignore_ascii_case("imdb"))
        {
            let url = link.url.clone();
            facts = facts.child(
                button("IMDb")
                    .key("imdb")
                    .gap(if preview { u } else { 0.65 * u })
                    .h(if preview { 3. * u } else { 2. * u })
                    .hover(self.c.hover)
                    .radius(0.5 * u)
                    .child(self.txt(&link.name, 1., 600.))
                    .child(self.icon(
                        "imdb",
                        if preview { 3. } else { 3.1 },
                        Color::srgb(0xf5c518),
                    ))
                    .on_press(move |s: &mut State| s.follow(&url)),
            );
        }
        facts
    }

    pub(super) fn meta_links(&self, m: &MetaItemPreview) -> El {
        let u = self.u;
        let detail = self.s.playing.is_none() && matches!(self.s.page, Page::Details { .. });
        let mut list = col().w_full().gap(if detail { 1.125 * u } else { 1.5 * u });
        let mut categories = std::collections::HashSet::new();
        for link in &m.links {
            if matches!(
                link.category.to_ascii_lowercase().as_str(),
                "imdb" | "share" | "writers"
            ) || !categories.insert(&link.category)
            {
                continue;
            }
            let mut links =
                row()
                    .w_full()
                    .flex_wrap()
                    .gap(if detail { 0.625 * u } else { 0.75 * u });
            for (i, entry) in m
                .links
                .iter()
                .enumerate()
                .filter(|(_, l)| l.category == link.category)
            {
                let url = entry.url.clone();
                links = links.child(
                    button(&entry.name)
                        .key(format!("link-{i}"))
                        .max_w(self.w * 0.32)
                        .h(if detail { 2.125 * u } else { 2.5 * u })
                        .px(if detail { 1.125 * u } else { 1.25 * u })
                        .radius(2. * u)
                        .fill(self.c.surface)
                        .hover(self.c.hover)
                        .child(
                            self.txt(
                                &entry.name,
                                if detail { 0.875 } else { 1. },
                                if detail { 400. } else { 500. },
                            )
                            .truncate(),
                        )
                        .on_press(move |s: &mut State| s.follow(&url)),
                );
            }
            let label = self
                .txt(
                    link.category.to_uppercase(),
                    if detail { 0.8125 } else { 0.95 },
                    if detail { 600. } else { 700. },
                )
                .color(self.c.faint);
            list = list.child(if detail {
                row()
                    .w_full()
                    .gap(1.25 * u)
                    .child(label.min_w(3.5 * u).pt(0.5 * u))
                    .child(links.w(0.).grow(1.))
            } else {
                col().w_full().gap(0.75 * u).child(label).child(links)
            });
        }
        list
    }

    pub(super) fn round(&self, icon: &'static str, label: &str, selected: bool) -> El {
        let u = self.u;
        let detail = self.s.playing.is_none() && matches!(self.s.page, Page::Details { .. });
        let side = if detail { 3.5 * u } else { 4. * u };
        button(label)
            .help(label)
            .size(side, side)
            .radius(2. * u)
            .hover(self.c.hover)
            .child(self.icon(
                icon,
                if detail { 1.5 } else { 1.75 },
                if selected { self.c.accent } else { self.c.fg },
            ))
    }

    pub(super) fn trailer(&self, m: &MetaItemPreview, with_label: bool) -> Option<El> {
        let stream = m.trailer_streams.first()?.clone();
        let title = format!("{} · Trailer", m.name);
        let u = self.u;
        let button = if with_label {
            button("Trailer")
                .gap(u)
                .px(1.5 * u)
                .h(3.5 * u)
                .radius(2. * u)
                .hover(self.c.hover)
                .child(self.icon("trailer", 1.5, self.c.fg))
                .child(self.label("Trailer", 0.9375, 500.))
        } else {
            self.round("trailer", "Trailer", false)
        };
        Some(
            button
                .key("trailer")
                .fill(self.c.surface)
                .on_press(move |s: &mut State| {
                    s.play(selection(stream.clone(), None, None), title.clone())
                }),
        )
    }

    pub(super) fn library_toggles(&self, m: &MetaItemPreview) -> El {
        let saved = self.m.ctx.library.items.get(&m.id);
        let in_library = saved.is_some_and(|i| !i.removed);
        let watched = saved.is_some_and(|i| i.watched());
        let item = m.clone();
        let library = self
            .round(
                if in_library {
                    "library"
                } else {
                    "library-outline"
                },
                if in_library {
                    "Remove from library"
                } else {
                    "Add to library"
                },
                in_library,
            )
            .key("toggle-library")
            .on_press(move |s: &mut State| {
                s.core.account(if in_library {
                    ActionCtx::RemoveFromLibrary(item.id.clone())
                } else {
                    ActionCtx::AddToLibrary(item.clone())
                });
            });
        let item = m.clone();
        let watched = self
            .round(
                if watched { "eye-off" } else { "eye" },
                if watched {
                    "Mark as unwatched"
                } else {
                    "Mark as watched"
                },
                watched,
            )
            .key("toggle-watched")
            .on_press(move |s: &mut State| {
                if matches!(s.page, Page::Details { .. }) {
                    s.core.send(
                        Field::Details,
                        Action::MetaDetails(ActionMetaDetails::MarkAsWatched(!watched)),
                    );
                } else {
                    s.core.account(ActionCtx::MetaItemMarkAsWatched {
                        meta_item: item.clone(),
                        is_watched: !watched,
                    });
                }
            });
        row()
            .fill(self.c.surface)
            .radius(2. * self.u)
            .child(library)
            .child(watched)
    }
}

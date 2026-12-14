use rune::{Align, El, SurfaceFit, col, el, row};
use stremio_core::{
    models::common::Loadable,
    runtime::msg::{Action, ActionCatalogsWithExtra, ActionCtx},
    types::{
        addon::ResourceRequest,
        content_settings::ContentSettingsGroup,
        library::LibraryItem,
        resource::{MetaItemPreview, PosterShape},
    },
};
use url::Url;

use super::{Choice, Ui, button, capitalized, scroll};
use crate::{Page, State, engine::Field};

pub(super) enum Tile<'a> {
    Meta(&'a MetaItemPreview),
    Saved(&'a LibraryItem),
}

impl Tile<'_> {
    fn fields(&self) -> (&str, &str, Option<&Url>, &PosterShape) {
        match self {
            Self::Meta(m) => (&m.id, &m.name, m.poster.as_ref(), &m.poster_shape),
            Self::Saved(m) => (&m.id, &m.name, m.poster.as_ref(), &m.poster_shape),
        }
    }

    fn placeholder(&self) -> &'static str {
        let kind = match self {
            Self::Meta(item) => &item.r#type,
            Self::Saved(item) => &item.r#type,
        };
        match kind.as_str() {
            "series" => "series",
            "channel" => "channels",
            "tv" => "tv",
            "anime" => "anime",
            _ => "movies",
        }
    }

    fn details(&self) -> Page {
        match self {
            Self::Meta(m) => Page::title(m),
            Self::Saved(m) => Page::details(
                &m.r#type,
                &m.id,
                m.state
                    .video_id
                    .as_deref()
                    .or(m.behavior_hints.default_video_id.as_deref()),
            ),
        }
    }
}

pub(super) fn ratio(shape: &PosterShape) -> f32 {
    match shape {
        PosterShape::Landscape => 0.5625,
        PosterShape::Square => 1.,
        PosterShape::Poster => 1.464,
    }
}

pub(super) fn columns(width: f32) -> usize {
    match width as u32 {
        0..=800 => 4,
        801..=1000 => 5,
        1001..=1300 => 6,
        1301..=1600 => 7,
        1601..=1900 => 8,
        1901..=2200 => 9,
        _ => 10,
    }
}

impl Ui<'_> {
    pub(super) fn board(&self) -> El {
        let u = self.u;
        let searching = matches!(self.s.page, Page::Search(_));
        let model = if searching {
            &self.m.search
        } else {
            &self.m.board
        };
        let spotlight = self.has_spotlight();
        let left = if spotlight { self.rail_width() + u } else { u };
        let mut board = scroll(if searching { "results" } else { "board" })
            .pt(if spotlight { 0. } else { u })
            .gap(2. * u)
            .pb(if self.show_service_notice() && !searching {
                6. * u
            } else {
                2. * u
            });
        if spotlight {
            board = board.child(self.spotlight());
        }
        let count = columns(self.layout_width());
        let width = self.w - self.rail_width() - 2. * u;
        let mut empty = !spotlight;
        if !searching && !self.m.resume.items.is_empty() {
            let mut tiles = row().w_full();
            for (i, item) in self.m.resume.items.iter().take(count).enumerate() {
                tiles = tiles.child(self.tile(
                    Tile::Saved(&item.library_item),
                    width / count as f32,
                    format!("resume-{i}"),
                    false,
                ));
            }
            board = board.child(
                col()
                    .key("row-resume")
                    .w_full()
                    .pl(left)
                    .pr(u)
                    .child(
                        self.row_title(self.tr("Continue Watching"), "watching", |s| {
                            s.go(Page::Continue)
                        }),
                    )
                    .child(tiles),
            );
            empty = false;
        }
        if !searching && !self.m.live_resume.items.is_empty() {
            let mut tiles = row().w_full();
            let n = count - 1;
            for (i, item) in self.m.live_resume.items.iter().take(n).enumerate() {
                let mut channel = item.channel.clone();
                channel.poster_shape = PosterShape::Landscape;
                if let Some(live) = item.shows.iter().find(|v| {
                    v.epg_info
                        .as_ref()
                        .is_some_and(|info| info.is_live(chrono::Utc::now()))
                }) {
                    channel.name = format!("{} · {}", channel.name, live.title);
                    if let Some(url) = live.thumbnail.as_deref().and_then(|v| Url::parse(v).ok()) {
                        channel.poster = Some(url);
                    }
                }
                tiles = tiles.child(self.tile(
                    Tile::Meta(&channel),
                    width / n as f32,
                    format!("live-resume-{i}"),
                    false,
                ));
            }
            board = board.child(
                col()
                    .key("row-live")
                    .w_full()
                    .pl(left)
                    .pr(u)
                    .child(self.label("Live TV continue watching", 1.6, 500.).px(u))
                    .child(tiles),
            );
            empty = false;
        }
        for (index, catalog) in model.catalogs.iter().enumerate() {
            let Some(page) = catalog.first() else {
                continue;
            };
            let items = match &page.content {
                Some(Loadable::Err(_)) => continue,
                Some(Loadable::Ready(items)) if items.is_empty() => continue,
                Some(Loadable::Ready(items)) => Some(items),
                _ => None,
            };
            empty = false;
            let title = self.catalog_title(&page.request, searching);
            let request = page.request.clone();
            let header = self.row_title(&title, &format!("all-{index}"), move |s| {
                s.go(Page::Discover);
                s.discover(Some(request.clone()));
            });
            let mut tiles = row().w_full();
            if let Some(items) = items {
                let n = count
                    - usize::from(
                        items
                            .first()
                            .is_some_and(|m| m.poster_shape == PosterShape::Landscape),
                    );
                for (i, item) in items.iter().take(n).enumerate() {
                    tiles = tiles.child(self.tile(
                        Tile::Meta(item),
                        width / n as f32,
                        format!("poster-{index}-{i}"),
                        false,
                    ));
                }
            } else {
                let w = width / count as f32;
                for _ in 0..count {
                    tiles =
                        tiles.child(
                            col()
                                .w(w)
                                .padding(u)
                                .child(
                                    el().w_full()
                                        .h((w - 2. * u) * 1.464)
                                        .radius(0.75 * u)
                                        .fill(self.c.surface),
                                )
                                .child(el().h(4. * u).w_full().center().child(
                                    el().w(w * 0.5).h(u).radius(0.4 * u).fill(self.c.surface),
                                )),
                        );
                }
            }
            let mut section = col()
                .key(format!("catalog-{index}-{}", page.content.is_none()))
                .w_full()
                .pl(left)
                .pr(u)
                .child(header)
                .child(tiles);
            if page.content.is_none() {
                section = section.on_visible(move |s: &mut State, visible, tx| {
                    if visible {
                        let field = if searching {
                            Field::Search
                        } else {
                            Field::Board
                        };
                        s.core.send(
                            field,
                            Action::CatalogsWithExtra(ActionCatalogsWithExtra::LoadRange(
                                index..index + 3,
                            )),
                        );
                    }
                    tx.live_only();
                });
            }
            board = board.child(section);
        }
        if empty {
            let message = if searching {
                "No results found"
            } else {
                "No catalogs available"
            };
            return self
                .empty(message, "empty.png")
                .child(self.pill("Retry").on_press(State::refresh))
                .child(
                    self.pill("Manage addons")
                        .on_press(|s: &mut State| s.go(Page::Addons)),
                );
        }
        board
    }

    pub(super) fn show_service_notice(&self) -> bool {
        matches!(self.m.server.settings, Loadable::Err(_))
            && !self.s.service.available(&self.m.server)
            && self
                .m
                .ctx
                .profile
                .settings
                .streaming_server_warning_dismissed
                .is_none_or(|date| date < chrono::Utc::now())
    }

    pub(super) fn service_notice(&self) -> El {
        let u = self.u;
        let mut bar = row()
            .key("service-notice")
            .absolute(0.5 * u, self.h - 5. * u)
            .size(self.w - u, 4.5 * u)
            .padding(u)
            .gap(u)
            .center_y()
            .radius(0.5 * u)
            .fill(rune::Color::srgb(0xdc9718))
            .child(
                self.label("Streaming server is not available.", 1.2, 400.)
                    .w(0.)
                    .grow(1.)
                    .max_lines(2),
            );
        for (key, label, months) in [
            ("service-install", "Install", 0),
            ("service-later", "Later", 1),
            ("service-dismiss", "Don't show again", 600),
        ] {
            bar = bar.child(
                button(self.tr(label))
                    .key(key)
                    .px(u)
                    .h(2.5 * u)
                    .radius(0.75 * u)
                    .fill(rune::Color::srgb(0).alpha(0.24))
                    .hover(rune::Color::srgb(0).alpha(0.4))
                    .child(self.label(label, 1.2, 400.))
                    .on_press(move |s: &mut State| {
                        if months == 0 {
                            s.streaming_page();
                        } else {
                            s.update_settings(|p| {
                                p.streaming_server_warning_dismissed = chrono::Utc::now()
                                    .checked_add_months(chrono::Months::new(months))
                            });
                        }
                    }),
            );
        }
        bar
    }

    pub(super) fn catalog_title(&self, request: &ResourceRequest, searching: bool) -> String {
        let path = &request.path;
        let group = if searching {
            ContentSettingsGroup::Search
        } else {
            ContentSettingsGroup::Board
        };
        let name = self
            .m
            .ctx
            .profile
            .addons
            .iter()
            .find(|a| a.transport_url == request.base)
            .and_then(|addon| {
                let catalog = addon
                    .manifest
                    .catalogs
                    .iter()
                    .find(|c| c.id == path.id && c.r#type == path.r#type)?;
                self.m
                    .ctx
                    .content_settings
                    .catalog_title(&group, addon, catalog)
                    .or_else(|| catalog.name.clone())
                    .or_else(|| Some(addon.manifest.name.clone()))
            })
            .unwrap_or_else(|| path.id.clone());
        format!("{} - {}", name, capitalized(&path.r#type))
    }

    fn row_title(&self, title: &str, key: &str, open: impl Fn(&mut State) + 'static) -> El {
        let u = self.u;
        row()
            .px(u)
            .w_full()
            .center_y()
            .pb(0.25 * u)
            .child(self.txt(title, 1.6, 500.).grow(1.).truncate())
            .child(
                button("See All")
                    .key(key.to_owned())
                    .h(2.5 * u)
                    .pl(u)
                    .pr(0.5 * u)
                    .gap(0.5 * u)
                    .radius(2.5 * u)
                    .hover(self.c.surface)
                    .child(self.label("See All", 1., 500.).color(self.c.muted))
                    .child(self.icon("chevron-forward", 1.5, self.c.muted))
                    .on_press(open),
            )
    }

    pub(super) fn tile(&self, tile: Tile<'_>, width: f32, key: String, selected: bool) -> El {
        let u = self.u;
        let (id, name, poster, shape) = tile.fields();
        let w = width - 2. * u;
        let h = w * ratio(shape);
        let radius = 0.75 * u;
        let details = tile.details();
        let image = self
            .s
            .art
            .picture(poster, SurfaceFit::Fill)
            .size(w, h)
            .opacity(0.9);
        let mut cover = el()
            .size(w, h)
            .radius(radius)
            .fill(self.c.surface)
            .clip_rounded(radius)
            .child(if selected {
                image.scale(1.05)
            } else {
                image.group_scale(1.05)
            });
        if self.s.art.missing(poster) {
            let side = (w * 0.8).min(h * 0.5);
            cover = cover.child(
                self.icon(tile.placeholder(), side / u, self.c.fg.alpha(0.18))
                    .absolute((w - side) / 2., (h - side) / 2.),
            );
        }
        let ring = 0.2 * u;
        let mut border = el()
            .absolute(-ring, -ring)
            .size(w + 2. * ring, h + 2. * ring)
            .radius(radius + ring)
            .border(ring, self.c.fg);
        if !selected {
            border = border.group_opacity(0., 1.);
        }
        let saved = self.m.ctx.library.items.get(id);
        let new = self
            .m
            .ctx
            .notifications
            .items
            .get(id)
            .map_or(0, |videos| videos.len().min(99));
        if new > 0 {
            cover = cover.child(
                row()
                    .absolute(0.5 * u, 0.5 * u)
                    .center()
                    .min_w(1.9 * u)
                    .h(1.9 * u)
                    .px(0.4 * u)
                    .radius(u)
                    .fill(self.c.accent)
                    .child(self.txt(new.to_string(), 0.95, 700.)),
            );
        }
        if let Some(item) = saved {
            if item.progress() > 0. {
                cover = cover.child(
                    el().absolute(0., h - u * 0.32)
                        .w(w * (item.progress() as f32 / 100.).min(1.))
                        .h(u * 0.32)
                        .fill(self.c.accent),
                );
            }
            if item.watched() {
                cover = cover.child(
                    el().absolute(w - u * 2., 0.45 * u)
                        .size(1.6 * u, 1.6 * u)
                        .radius(u)
                        .center()
                        .fill(self.c.accent)
                        .group_opacity(1., 0.)
                        .child(self.icon("checkmark", 1., self.c.fg)),
                );
            }
        }
        let choices = self.tile_menu(&tile, saved);
        let menu_key = key.clone();
        let more = choices.clone();
        let anchor = key.clone();
        let resume =
            matches!(tile, Tile::Saved(_)) && matches!(self.s.page, Page::Board | Page::Continue);
        let title = name.to_owned();
        let side = 2.5 * u;
        cover = cover.child(
            button("More")
                .key(format!("more-{key}"))
                .absolute(w - side - u * 0.4, u * 0.4)
                .size(side, side)
                .radius(side / 2.)
                .fill(self.c.bg.alpha(0.78))
                .hover(self.c.popup)
                .group_opacity(0., 1.)
                .child(self.icon("more-vertical", 1.4, self.c.fg))
                .on_press(move |s: &mut State| s.choices(anchor.clone(), more.clone())),
        );
        button(name)
            .key(key)
            .w(width)
            .padding(u)
            .hover_group_focus()
            .child(
                col().w(w).child(border).child(cover).child(
                    row().w(w).h(4. * u).px(0.5 * u).center().child(
                        self.txt(name, 1., 600.)
                            .w_full()
                            .align(Align::Center)
                            .max_lines(2),
                    ),
                ),
            )
            .on_press(move |s: &mut State| {
                if resume {
                    s.resume_or_open(&details, &title)
                } else {
                    s.go(details.clone())
                }
            })
            .on_secondary_press(move |s: &mut State, _, _| {
                s.choices(menu_key.clone(), choices.clone())
            })
    }

    fn tile_menu(&self, tile: &Tile<'_>, saved: Option<&LibraryItem>) -> Vec<Choice> {
        let mut choices = vec![];
        let details = tile.details();
        choices.push(Choice::new("Show details", move |s| s.go(details.clone())));
        if let Some(item) = saved.filter(|i| !i.removed) {
            let id = item.id.clone();
            choices.push(Choice::new("Remove from library", move |s| {
                s.core.account(ActionCtx::RemoveFromLibrary(id.clone()))
            }));
        } else if let Tile::Meta(item) = tile {
            let item = (*item).clone();
            choices.push(Choice::new("Add to library", move |s| {
                s.core.account(ActionCtx::AddToLibrary(item.clone()))
            }));
        }
        if let Some(saved) = saved
            && self
                .m
                .ctx
                .notifications
                .items
                .get(&saved.id)
                .is_some_and(|videos| !videos.is_empty())
        {
            let id = saved.id.clone();
            choices.push(Choice::new("Dismiss notifications", move |s| {
                s.core
                    .account(ActionCtx::DismissNotificationItem(id.clone()))
            }));
        }
        let watched = saved.is_some_and(LibraryItem::watched);
        let mark = if watched {
            "Mark as unwatched"
        } else {
            "Mark as watched"
        };
        match tile {
            Tile::Meta(item) => {
                let item = (*item).clone();
                choices.push(Choice::new(mark, move |s| {
                    s.core.account(ActionCtx::MetaItemMarkAsWatched {
                        meta_item: item.clone(),
                        is_watched: !watched,
                    })
                }));
            }
            Tile::Saved(item) => {
                let id = item.id.clone();
                choices.push(Choice::new(mark, move |s| {
                    s.core.account(ActionCtx::LibraryItemMarkAsWatched {
                        id: id.clone(),
                        is_watched: !watched,
                    })
                }));
                if item.state.time_offset > 0 {
                    let id = item.id.clone();
                    choices.push(Choice::new("Clear progress", move |s| {
                        s.core.account(ActionCtx::RewindLibraryItem(id.clone()))
                    }));
                }
            }
        }
        choices
    }
}

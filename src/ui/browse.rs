mod filters;

use super::{
    Choice, Ui,
    board::{Tile, columns},
    button, capitalized, scroll,
};
use crate::{Page, State, engine::Field};
use chrono::{Local, NaiveDate};
use rune::{Align, El, GrowthSpec, SurfaceFit, col, el, row};
use stremio_core::{
    models::{common::Loadable, library_with_filters::Sort, live_tv_guide},
    runtime::msg::{
        Action, ActionCatalogWithFilters, ActionLibraryWithFilters, ActionLiveTvGuide, ActionLoad,
    },
    types::{addon::ResourceRequest, resource::MetaItemPreview},
};

impl State {
    pub(crate) fn guide(&self, request: ResourceRequest, date: Option<NaiveDate>) {
        let utc_offset = Local::now().offset().local_minus_utc() / 60;
        self.core.load(
            Field::Guide,
            ActionLoad::LiveTvGuide(Some(live_tv_guide::Selected {
                request: Some(request),
                date,
                utc_offset,
                day: None,
            })),
        );
    }
}

fn sort_label(sort: &Sort) -> &'static str {
    match sort {
        Sort::LastWatched => "Last watched",
        Sort::Name => "Name A-Z",
        Sort::NameReverse => "Name Z-A",
        Sort::TimesWatched => "Times watched",
        Sort::Watched => "Watched",
        Sort::NotWatched => "Not watched",
    }
}

impl Ui<'_> {
    // Rune builds only the rows in and near the viewport. Resolve each row against the
    // latest Core snapshot so a page arriving during layout cannot invalidate a reference.
    fn poster_rows(
        &self,
        count: usize,
        columns: usize,
        width: f32,
        preview: bool,
        loading: bool,
        more: bool,
    ) -> El {
        let (u, w, h, c, fullscreen) = (self.u, self.w, self.h, self.c, self.fullscreen);
        let offline = self.offline;
        let gap = 0.5 * u;
        let estimated = (width - 2. * u) * 1.464 + 6. * u;
        let discover = self.s.page == Page::Discover;
        let watching = self.s.page == Page::Continue;
        let rows = count.div_ceil(columns);
        col()
            .key("poster-rows")
            .w_full()
            .gap(gap)
            .growth(GrowthSpec::default())
            .virtual_rows(
                rows + usize::from(loading || more),
                estimated,
                move |_: &State, i| {
                    if i == rows {
                        format!("footer-{count}-{loading}").into()
                    } else {
                        format!("line-{i}").into()
                    }
                },
                move |s: &State, r| {
                    let model = s.core.read();
                    let ui = Ui {
                        s,
                        m: &model,
                        u,
                        w,
                        h,
                        c,
                        fullscreen,
                        offline,
                    };
                    if r == rows {
                        if loading {
                            return ui.placeholders(columns, width, 1);
                        }
                        return col()
                            .w_full()
                            .pb(u)
                            .child(ui.next_page(count, |s| match s.page {
                                Page::Discover => s.core.send(
                                    Field::Discover,
                                    Action::CatalogWithFilters(
                                        ActionCatalogWithFilters::LoadNextPage,
                                    ),
                                ),
                                Page::Library | Page::Continue => s.core.send(
                                    if s.page == Page::Continue {
                                        Field::Watching
                                    } else {
                                        Field::Library
                                    },
                                    Action::LibraryWithFilters(
                                        ActionLibraryWithFilters::LoadNextPage,
                                    ),
                                ),
                                _ => {}
                            }));
                    }
                    let start = r * columns;
                    let mut line = row().w_full().gap(gap);
                    if discover {
                        let items = model
                            .discover
                            .catalog
                            .iter()
                            .filter_map(|p| p.content.as_ref().and_then(Loadable::ready))
                            .flatten();
                        for (j, item) in items.skip(start).take(columns).enumerate() {
                            let index = start + j;
                            let details = Page::title(item);
                            line = line.child(
                                ui.tile(
                                    Tile::Meta(item),
                                    width,
                                    format!("discover-{index}"),
                                    s.selected == index,
                                )
                                .on_press(move |s: &mut State| {
                                    if !preview {
                                        s.selected = index;
                                        s.popup("discover-sheet");
                                    } else if s.selected == index {
                                        s.go(details.clone());
                                    } else {
                                        s.selected = index;
                                    }
                                })
                                .on_focus_change(
                                    move |s: &mut State, focused, tx| {
                                        if focused && tx.focus_visible() {
                                            s.selected = index;
                                        }
                                    },
                                ),
                            );
                        }
                    } else {
                        let items = if watching {
                            &model.watching.catalog
                        } else {
                            &model.library.catalog
                        };
                        for (j, item) in items.iter().skip(start).take(columns).enumerate() {
                            line = line.child(ui.tile(
                                Tile::Saved(item),
                                width,
                                format!("saved-{}", start + j),
                                false,
                            ));
                        }
                    }
                    line
                },
            )
    }

    pub(super) fn discover(&self) -> El {
        let u = self.u;
        let model = &self.m.discover;
        let sel = &model.selectable;
        let guide = sel.catalogs.iter().any(|c| c.selected && c.is_epg_guide);
        let filters = self.discover_toolbar(guide);
        let catalog = col().grow(1.).min_w(0.).h_full().child(filters);
        if guide {
            return catalog.child(self.guide_view());
        }
        let pages = || {
            model
                .catalog
                .iter()
                .filter_map(|p| p.content.as_ref().and_then(Loadable::ready))
        };
        let total = pages().map(Vec::len).sum::<usize>();
        let preview = self.layout_width() > 1000.;
        let cols = if preview {
            columns(self.layout_width()).saturating_sub(2).max(3)
        } else {
            columns(self.layout_width())
        };
        let usable = self.w - self.rail_width() - (if preview { 34. } else { 3. }) * u;
        let gap = 0.5 * u;
        let width = (usable - (cols - 1) as f32 * gap) / cols as f32;
        let mut grid = scroll("discover-grid").px(1.5 * u).gap(gap);
        let selected = self.s.selected.min(total.saturating_sub(1));
        let loading = model
            .catalog
            .iter()
            .any(|p| matches!(&p.content, None | Some(Loadable::Loading)));
        if total == 0 && !loading {
            grid = grid.child(
                self.empty(
                    if model.selected.is_none() {
                        "No catalog selected"
                    } else {
                        "No titles found"
                    },
                    "empty.png",
                )
                .child(self.pill("Retry").on_press(State::refresh))
                .child(
                    self.pill("Manage addons")
                        .on_press(|s: &mut State| s.go(Page::Addons)),
                ),
            );
        } else if total == 0 {
            grid = grid.child(self.placeholders(cols, width, 3));
        } else {
            grid = grid.child(self.poster_rows(
                total,
                cols,
                width,
                preview,
                loading,
                sel.next_page.is_some(),
            ));
        }
        let mut view = row().w_full().h_full().child(catalog.child(grid));
        if preview {
            let panel = if let Some(item) = pages().flatten().nth(selected) {
                self.preview(item)
            } else {
                el().grow(1.).w_full().fill(self.c.surface)
            };
            view = view.child(
                col()
                    .key("discover-panel")
                    .pt(u)
                    .pr(2. * u)
                    .pb(2. * u)
                    .w(29.5 * u)
                    .h_full()
                    .child(panel),
            );
        }
        view
    }

    fn placeholders(&self, cols: usize, width: f32, rows: usize) -> El {
        let u = self.u;
        let mut list = col().w_full().gap(0.5 * u);
        for _ in 0..rows {
            let mut line = row().gap(0.5 * u);
            for _ in 0..cols {
                line = line.child(
                    col()
                        .w(width)
                        .padding(u)
                        .items_center()
                        .gap(u)
                        .pb(3. * u)
                        .child(
                            el().w_full()
                                .h((width - 2. * u) * 1.464)
                                .radius(0.75 * u)
                                .fill(self.c.surface),
                        )
                        .child(
                            el().w(width * 0.5)
                                .h(u)
                                .radius(0.5 * u)
                                .fill(self.c.surface),
                        ),
                );
            }
            list = list.child(line);
        }
        list
    }

    fn next_page(&self, n: usize, load: fn(&State)) -> El {
        let u = self.u;
        self.pill("Load more")
            .key(format!("more-{n}"))
            .self_center()
            .h(3. * u)
            .on_press(move |s: &mut State| load(s))
            .on_visible(move |s: &mut State, visible, tx| {
                if visible {
                    load(s);
                }
                tx.live_only();
            })
    }

    pub(super) fn discover_sheet(&self) -> El {
        let u = self.u;
        let width = 27.5 * u;
        let height = (self.h - 2. * u).min(58. * u);
        let mut sheet = col()
            .key("discover-sheet")
            .role("dialog")
            .label(self.tr("Discover"))
            .size(width, height)
            .absolute((self.w - width) / 2., (self.h - height) / 2.)
            .fill(self.c.popup)
            .radius(1.5 * u)
            .directional_focus()
            .modal(true, |s: &mut State| s.menu = None);
        if let Some(item) = self
            .m
            .discover
            .catalog
            .iter()
            .filter_map(|p| p.content.as_ref().and_then(Loadable::ready))
            .flatten()
            .nth(self.s.selected)
        {
            sheet = sheet.child(self.preview(item));
        }
        sheet.child(
            self.icon_button("close", "Close")
                .key("close-preview")
                .absolute(width - 3.25 * u, 0.25 * u)
                .size(3. * u, 3. * u)
                .fill(self.c.popup)
                .radius(1.5 * u)
                .on_press(|s: &mut State| s.menu = None),
        )
    }

    fn preview(&self, item: &MetaItemPreview) -> El {
        let u = self.u;
        let panel = col()
            .w_full()
            .grow(1.)
            .min_h(0.)
            .radius(1.5 * u)
            .clip_rounded(1.5 * u)
            .fill(self.c.overlay)
            .child(
                self.s
                    .art
                    .picture(
                        item.poster.as_ref().or(item.background.as_ref()),
                        SurfaceFit::Fill,
                    )
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .scale(1.05)
                    .opacity(0.3),
            )
            .child(el().absolute(0., 0.).w_full().h_full().backdrop_blur(8.));
        let mut column = scroll(format!("preview-{}", self.s.selected))
            .child(self.title_art(item, 23.5 * u, 6. * u).mb(2. * u))
            .child(self.facts(item, true));
        if let Some(desc) = &item.description {
            column = column.child(self.paragraph(desc, 1., 2.).mt(u));
        }
        column = column.child(self.meta_links(item).mt(1.5 * u));
        let mut actions = row()
            .pt(3.5 * u)
            .w_full()
            .gap(0.7 * u)
            .center_y()
            .justify_between();
        if let Some(trailer) = self.trailer(item, false) {
            actions = actions.child(trailer);
        }
        let page = Page::title(item);
        actions = actions.child(self.library_toggles(item)).child(
            button("Show")
                .key("preview-show")
                .h(4. * u)
                .gap(0.75 * u)
                .radius(2. * u)
                .px(1.25 * u)
                .fill(self.c.surface)
                .hover(self.c.hover)
                .child(self.icon("play", 1.75, self.c.fg))
                .child(self.label("Show", 1., 500.))
                .on_press(move |s: &mut State| s.go(page.clone())),
        );
        panel.child(
            col()
                .padding(2. * u)
                .w_full()
                .grow(1.)
                .min_h(0.)
                .child(column)
                .child(actions),
        )
    }

    pub(super) fn account_prompt(
        &self,
        key: &str,
        message: &str,
        image: &'static str,
        points: [(&'static str, &str); 2],
        login: bool,
    ) -> El {
        let u = self.u;
        let available = (self.w - self.rail_width() - 2. * u).max(1.);
        let stacked = available < 40. * u;
        let downloads = key == "downloads";
        let short = downloads && self.h - self.bar_height() < 31. * u;
        let narrow = self.layout_width() <= if downloads { 640. } else { 1000. };
        let gap = if stacked {
            u
        } else if downloads && self.layout_width() <= 1600. {
            2. * u
        } else {
            4. * u
        };
        let inset = if !downloads {
            0.
        } else if self.layout_width() > 1600. {
            self.rail_width()
        } else {
            2. * u
        };
        let point_width = if downloads && !stacked {
            (22. * u).min((self.w - self.rail_width() - gap) / 2.)
        } else {
            18. * u
        };
        let mut benefits = (if stacked { col() } else { row() }).gap(gap);
        for (icon, text) in points {
            benefits = benefits.child(
                row()
                    .center_y()
                    .w(point_width.min(available))
                    .gap(1.5 * u)
                    .child(self.icon(icon, 3.25, self.c.fg.alpha(0.27)))
                    .child(
                        self.label(text, 1.1, 500.)
                            .color(self.c.fg.alpha(0.81))
                            .wrap()
                            .w(0.)
                            .grow(1.),
                    ),
            );
        }
        let mut body = col()
            .w_full()
            .center()
            .min_h(self.h - self.bar_height())
            .pr(inset)
            .child(
                self.label(message, 1.75, 400.)
                    .color(self.c.fg.alpha(0.45))
                    .align(Align::Center)
                    .max_w(available)
                    .wrap(),
            )
            .child(
                col()
                    .pt(if narrow {
                        u
                    } else if short {
                        1.75 * u
                    } else {
                        2.5 * u
                    })
                    .pb(if narrow {
                        u
                    } else if short {
                        1.25 * u
                    } else {
                        1.5 * u
                    })
                    .child(
                        self.image(image, if narrow { 10. } else { 14. })
                            .w((25. * u).min(available)),
                    ),
            )
            .child(benefits);
        if login {
            body = body.child(
                col()
                    .pt(if downloads && !short { 3. * u } else { 2. * u })
                    .pb(if narrow || downloads { 0. } else { u })
                    .child(
                        button(self.tr("Log in"))
                            .key(format!("{key}-login"))
                            .px(5. * u)
                            .h(4. * u)
                            .radius(2. * u)
                            .fill(self.c.surface)
                            .hover(self.c.hover)
                            .child(self.label("Log in", 1.1, 500.))
                            .on_press(|s: &mut State| s.go(Page::Login)),
                    ),
            );
        }
        scroll(format!("{key}-placeholder")).child(body)
    }

    pub(super) fn library_view(&self) -> El {
        let u = self.u;
        let watching = self.s.page == Page::Continue;
        let (sel, items) = if watching {
            (&self.m.watching.selectable, &self.m.watching.catalog)
        } else {
            (&self.m.library.selectable, &self.m.library.catalog)
        };
        if !watching
            && self.m.ctx.profile.auth.is_none()
            && self
                .m
                .ctx
                .library
                .items
                .values()
                .all(|entry| entry.removed || entry.temp)
        {
            return self.account_prompt(
                "library",
                "Log in to sync your library across devices",
                "library_placeholder.png",
                [
                    (
                        "cloud-library",
                        "Access your favorite movies and TV shows anytime, anywhere",
                    ),
                    ("actors", "Recommendations tailored to your viewing history"),
                ],
                true,
            );
        }
        let types = sel
            .types
            .iter()
            .map(|t| {
                let request = t.request.clone();
                Choice::new(
                    t.r#type
                        .as_deref()
                        .map(capitalized)
                        .unwrap_or_else(|| "All".into()),
                    move |s| s.library(request.clone()),
                )
                .checked(t.selected)
            })
            .collect();
        let label = sel
            .types
            .iter()
            .find(|t| t.selected)
            .and_then(|t| t.r#type.as_deref())
            .map(capitalized)
            .unwrap_or_else(|| "All".into());
        let mut header = row()
            .w_full()
            .padding(1.5 * u)
            .center_y()
            .gap(0.8 * u)
            .child(self.dropdown("library-type", &label, types));
        let mut sorts = vec![];
        for (i, t) in sel.sorts.iter().enumerate() {
            let name = sort_label(&t.sort);
            let request = t.request.clone();
            if self.layout_width() >= 1220. {
                let mut chip = self
                    .pill(name)
                    .key(format!("sort-{i}"))
                    .px(1.25 * u)
                    .h(3. * u);
                if t.selected {
                    chip = chip.fill(self.c.accent);
                }
                header =
                    header.child(chip.on_press(move |s: &mut State| s.library(request.clone())));
            } else {
                sorts.push(
                    Choice::new(name, move |s| s.library(request.clone())).checked(t.selected),
                );
            }
        }
        if !sorts.is_empty() {
            let name = sel
                .sorts
                .iter()
                .find(|t| t.selected)
                .map_or("Sort", |t| sort_label(&t.sort));
            header = header.child(self.dropdown("library-sort", name, sorts));
        }
        let mut panel = col().h_full().w_full().child(header);
        if items.is_empty() {
            let message = if watching {
                "No videos in progress"
            } else {
                "Your library is empty"
            };
            let mut empty = self.empty(message, "library_placeholder.png").child(
                self.pill("Discover")
                    .on_press(|s: &mut State| s.go(Page::Discover)),
            );
            if self.m.ctx.profile.auth.is_none() {
                empty = empty.child(
                    self.pill("Log in")
                        .on_press(|s: &mut State| s.go(Page::Login)),
                );
            }
            return panel.child(empty);
        }
        let n = columns(self.layout_width());
        let width = (self.w - self.rail_width() - 3. * u - (n - 1) as f32 * 0.5 * u) / n as f32;
        let grid = scroll("library-grid")
            .px(1.5 * u)
            .gap(0.5 * u)
            .child(self.poster_rows(items.len(), n, width, false, false, sel.next_page.is_some()));
        panel = panel.child(grid);
        panel
    }

    pub(super) fn calendar_view(&self) -> El {
        let u = self.u;
        if self.m.ctx.profile.auth.is_none() {
            return self.account_prompt(
                "calendar",
                "Calendar is only available for logged in users",
                "calendar_placeholder.png",
                [
                    ("megaphone", "Never miss an episode again"),
                    ("calendar-thin", "Schedule your personal watching calendar"),
                ],
                true,
            );
        }
        let cal = &self.m.calendar;
        let Some(month) = &cal.selected else {
            return self.empty("Loading the calendar…", "calendar_placeholder.png");
        };
        let title = NaiveDate::from_ymd_opt(month.year, month.month, 1)
            .map(|d| d.format("%B %Y").to_string())
            .unwrap_or_default();
        let (prev, next) = (cal.selectable.prev.clone(), cal.selectable.next.clone());
        let header = row()
            .w_full()
            .center_y()
            .gap(u)
            .child(
                self.icon_button("chevron-back", "Previous month")
                    .key("month-prev")
                    .on_press(move |s: &mut State| s.month(Some(prev.clone()))),
            )
            .child(self.txt(title, 1.45, 600.).align(Align::Center).truncate())
            .child(
                self.icon_button("chevron-forward", "Next month")
                    .key("month-next")
                    .on_press(move |s: &mut State| s.month(Some(next.clone()))),
            )
            .child(el().grow(1.))
            .child(
                self.pill("Today")
                    .key("month-today")
                    .on_press(|s: &mut State| s.month(None)),
            );
        let mut weekdays = row().w_full().gap(0.5 * u);
        for day in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"] {
            weekdays = weekdays.child(
                self.txt(day, 0.95, 500.)
                    .align(Align::Center)
                    .color(self.c.muted)
                    .w(0.)
                    .grow(1.),
            );
        }
        let mut grid = col()
            .w(0.)
            .grow(1.)
            .h_full()
            .gap(u)
            .child(header)
            .child(weekdays);
        let info = &cal.month_info;
        for week in 0..(info.first_weekday + info.days).div_ceil(7) {
            let mut line = row().w_full().h(0.).grow(1.).gap(0.5 * u);
            for col_i in 0..7 {
                let day = (week * 7 + col_i + 1).saturating_sub(info.first_weekday);
                if !(1..=info.days).contains(&day) {
                    line = line.child(el().w(0.).grow(1.));
                    continue;
                }
                let data = cal.items.iter().find(|d| d.date.day == day);
                let selected = day as usize == self.s.selected;
                let mut box_day = col().w_full().h_full().gap(0.4 * u).child(
                    self.txt(day.to_string(), 1.05, 600.)
                        .color(if Some(day) == info.today {
                            self.c.accent
                        } else {
                            self.c.fg
                        }),
                );
                for entry in data.into_iter().flat_map(|d| d.items.iter()).take(3) {
                    box_day = box_day.child(
                        self.txt(&entry.meta_item.preview.name, 0.85, 500.)
                            .w_full()
                            .truncate()
                            .color(self.c.muted),
                    );
                }
                line = line.child(
                    button(day.to_string())
                        .key(format!("day-{day}"))
                        .w(0.)
                        .grow(1.)
                        .h_full()
                        .radius(u)
                        .clip_rounded(u)
                        .padding(0.7 * u)
                        .fill(if selected {
                            self.c.hover
                        } else {
                            self.c.surface
                        })
                        .hover(self.c.hover)
                        .child(box_day)
                        .on_press(move |s: &mut State| {
                            s.selected = if selected { 0 } else { day as usize }
                        }),
                );
            }
            grid = grid.child(line);
        }
        let mut panel = scroll("release-list").gap(u);
        let mut any = false;
        for d in &cal.items {
            if self.s.selected > 0 && self.s.selected != d.date.day as usize || d.items.is_empty() {
                continue;
            }
            any = true;
            panel = panel.child(self.txt(
                format!("{:02} / {:02}", d.date.day, d.date.month),
                1.1,
                600.,
            ));
            for entry in &d.items {
                let meta = &entry.meta_item.preview;
                let page = Page::details(&meta.r#type, &meta.id, Some(&entry.video.id));
                let episode = entry
                    .video
                    .series_info
                    .as_ref()
                    .map(|i| format!("S{} E{}", i.season, i.episode))
                    .unwrap_or_else(|| entry.video.title.clone());
                panel = panel.child(
                    button(&meta.name)
                        .w_full()
                        .gap(u)
                        .padding(0.5 * u)
                        .hover(self.c.hover)
                        .radius(u)
                        .child(
                            self.s
                                .art
                                .picture(meta.poster.as_ref(), SurfaceFit::Fill)
                                .size(3.2 * u, 4.6 * u)
                                .clip_rounded(0.4 * u),
                        )
                        .child(
                            col()
                                .w(0.)
                                .grow(1.)
                                .gap(0.5 * u)
                                .child(self.txt(&meta.name, 1., 600.).max_lines(2))
                                .child(self.txt(episode, 0.9, 400.).color(self.c.muted).truncate()),
                        )
                        .on_press(move |s: &mut State| s.go(page.clone())),
                );
            }
        }
        if !any {
            panel = panel.child(
                self.label("No upcoming episodes", 1., 500.)
                    .color(self.c.muted)
                    .wrap(),
            );
        }
        row()
            .w_full()
            .h_full()
            .px(1.5 * u)
            .pb(1.5 * u)
            .gap(u)
            .child(grid)
            .child(
                col()
                    .h_full()
                    .w((self.w * 0.24).min(24. * u))
                    .padding(u)
                    .child(panel),
            )
    }

    fn guide_view(&self) -> El {
        let u = self.u;
        let guide = &self.m.guide;
        let Some(selected) = &guide.selected else {
            return self.empty("No guide available", "empty.png");
        };
        let Some(request) = selected.request.as_ref() else {
            return self.empty("No channel selected", "empty.png");
        };
        let mut header = row().w_full().center().gap(u);
        for (name, date) in [
            ("Previous day", guide.selectable.prev_date),
            ("Today", guide.selectable.today),
            ("Next day", guide.selectable.next_date),
        ] {
            if let Some(date) = date {
                let request = request.clone();
                header = header.child(
                    self.pill(name)
                        .on_press(move |s: &mut State| s.guide(request.clone(), Some(date))),
                );
            }
        }
        if let Some(date) = selected.date {
            header = header.child(self.txt(date.format("%a, %e %b").to_string(), 1.1, 600.));
        }
        let mut list = scroll("guide").gap(u).px(1.5 * u).child(header);
        let now = chrono::Utc::now();
        for (i, entry) in guide.channels.iter().enumerate() {
            let channel = &entry.channel;
            let page = Page::title(channel);
            let mut programs = col().w(0.).grow(1.).gap(0.4 * u);
            for show in &entry.shows {
                let Some(info) = &show.epg_info else {
                    continue;
                };
                let current = info.is_live(now);
                let page = Page::details(&channel.r#type, &channel.id, Some(&show.id));
                programs = programs.child(
                    button(&show.title)
                        .w_full()
                        .h(3. * u)
                        .px(u)
                        .gap(u)
                        .radius(0.6 * u)
                        .fill(if current {
                            self.c.accent
                        } else {
                            self.c.surface
                        })
                        .hover(self.c.hover)
                        .child(
                            self.txt(
                                info.start_time
                                    .with_timezone(&Local)
                                    .format("%H:%M")
                                    .to_string(),
                                0.9,
                                600.,
                            ),
                        )
                        .child(self.txt(&show.title, 1., 500.).truncate().grow(1.))
                        .on_press(move |s: &mut State| s.go(page.clone())),
                );
            }
            list = list.child(
                row()
                    .key(format!("channel-{i}"))
                    .w_full()
                    .gap(u)
                    .child(
                        button(&channel.name)
                            .w(15. * u)
                            .h(6. * u)
                            .radius(u)
                            .hover(self.c.hover)
                            .child(self.txt(&channel.name, 1.1, 600.).wrap())
                            .on_press(move |s: &mut State| s.go(page.clone())),
                    )
                    .child(programs),
            );
        }
        if guide.selectable.next_page.is_some() {
            list = list.child(self.next_page(guide.catalog.len(), |s| {
                s.core.send(
                    Field::Guide,
                    Action::LiveTvGuide(ActionLiveTvGuide::LoadNextPage),
                )
            }));
        } else if guide.channels.is_empty() {
            let loading = guide
                .catalog
                .iter()
                .any(|p| matches!(&p.content, None | Some(Loadable::Loading)));
            list = list.child(
                self.empty(
                    if loading {
                        "Loading the TV guide…"
                    } else {
                        "No programs available"
                    },
                    "empty.png",
                )
                .child(self.pill("Retry").on_press(|s: &mut State| {
                    s.core
                        .send(Field::Guide, Action::LiveTvGuide(ActionLiveTvGuide::Retry))
                })),
            );
        }
        list
    }
}

impl State {
    pub(crate) fn month(&mut self, month: Option<stremio_core::models::calendar::YearMonthDate>) {
        self.selected = 0;
        self.core.load(Field::Calendar, ActionLoad::Calendar(month));
    }
}

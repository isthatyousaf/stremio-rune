mod compact;
mod episode;
pub(crate) use episode::EpisodePicker;

use super::{Choice, Ui, button, scroll};
use crate::{
    Page, State,
    engine::Field,
    playback::{media_url, saved_selection, selection},
};
use chrono::{Local, Utc};
use rune::{Align, Color, El, SurfaceFit, TextStyle, Tx, col, el, row, text_input};
use std::collections::BTreeSet;
use stremio_core::{
    models::{
        common::{Loadable, ResourceError},
        meta_details::MetaDetails,
        player::Selected,
    },
    runtime::msg::{Action, ActionCtx, ActionMetaDetails, ActionPlayer},
    types::{
        addon::{Descriptor, ResourceRequest},
        content_settings::{ContentSettingsBucket, ContentSettingsGroup},
        rating::Rating,
        resource::{MetaItem, MetaItemPreview, Stream, StreamSource, Video},
        streams::StreamsItemKey,
    },
};
use url::Url;

struct StreamGroup<'a> {
    request: &'a ResourceRequest,
    entries: &'a [Stream],
    name: String,
    position: usize,
}

#[derive(Default)]
struct StreamGroups<'a> {
    ready: Vec<StreamGroup<'a>>,
    loading: usize,
    failed: usize,
}

fn stream_groups<'a>(
    model: &'a MetaDetails,
    addons: &[Descriptor],
    settings: &ContentSettingsBucket,
) -> StreamGroups<'a> {
    let group = ContentSettingsGroup::Streams;
    // Core Web uses embedded video sources in preference to stream requests.
    let responses = if model.meta_streams.is_empty() {
        &model.streams
    } else {
        &model.meta_streams
    };
    let mut groups = StreamGroups::default();
    groups.ready = responses
        .iter()
        .filter_map(|response| {
            let addon = addons
                .iter()
                .find(|a| a.transport_url == response.request.base)?;
            if settings.addon_hidden(&group, addon) {
                return None;
            }
            let entries = match &response.content {
                Some(Loadable::Ready(entries)) if !entries.is_empty() => entries,
                Some(Loadable::Ready(_)) | Some(Loadable::Err(ResourceError::EmptyContent)) => {
                    return None;
                }
                Some(Loadable::Err(_)) => {
                    groups.failed += 1;
                    return None;
                }
                _ => {
                    groups.loading += 1;
                    return None;
                }
            };
            Some(StreamGroup {
                request: &response.request,
                entries,
                name: settings
                    .addon_title(&group, addon)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| addon.manifest.name.clone()),
                position: settings.addon_position(&group, addon),
            })
        })
        .collect();
    groups.ready.sort_by_key(|g| g.position);
    groups
}

impl State {
    fn detail_action(&self, action: ActionMetaDetails) {
        self.core.send(Field::Details, Action::MetaDetails(action));
    }
    fn mark_video(&self, video: Video, watched: bool) {
        if self.playing.is_some() {
            self.core.send(
                Field::Player,
                Action::Player(ActionPlayer::MarkVideoAsWatched(video, watched)),
            );
        } else {
            self.detail_action(ActionMetaDetails::MarkVideoAsWatched(video, watched));
        }
    }
    fn mark_season(&self, n: u32, watched: bool) {
        if self.playing.is_some() {
            self.core.send(
                Field::Player,
                Action::Player(ActionPlayer::MarkSeasonAsWatched(n, watched)),
            );
        } else {
            self.detail_action(ActionMetaDetails::MarkSeasonAsWatched(n, watched));
        }
    }
    fn set_season(&mut self, season: u32) {
        self.season = Some(season);
        self.input.clear();
    }
}

fn episode_name(video: &Video) -> String {
    match &video.series_info {
        Some(ep) => format!("{}. {}", ep.episode, video.title),
        None => {
            if video.title.is_empty() {
                video.id.clone()
            } else {
                video.title.clone()
            }
        }
    }
}

fn season_name(season: u32) -> String {
    if season == 0 {
        "Specials".into()
    } else {
        format!("Season {season}")
    }
}

fn title_for(m: &MetaItemPreview, video: Option<&Video>) -> String {
    if let Some(v) = video
        && let Some(ep) = &v.series_info
    {
        return format!("{} · S{} E{}  {}", m.name, ep.season, ep.episode, v.title);
    }
    m.name.clone()
}

impl Ui<'_> {
    pub(super) fn title_view(&self) -> El {
        let u = self.u;
        let model = &self.m.details;
        let meta = model
            .meta_items
            .iter()
            .find_map(|p| Some((&p.request, p.content.as_ref()?.ready()?)));
        let mut root = col().key("details").w_full().h_full();
        let header = row()
            .key("details-nav")
            .h(self.bar_height())
            .px(u)
            .center_y()
            .w_full()
            .child(
                self.icon_button("chevron-back", "Back")
                    .key("back")
                    .on_press(State::back),
            )
            .child(el().grow(1.))
            .child(self.account());
        let target = model.selected.as_ref().and_then(|s| s.stream_path.as_ref());
        let (left, right, panel) = if self.layout_width() > 1000. {
            (3.5 * u, 2. * u, 27.5 * u)
        } else {
            (2. * u, 1.25 * u, 23. * u)
        };
        let Some((req, item)) = meta else {
            let loading = model
                .meta_items
                .iter()
                .any(|m| matches!(m.content, None | Some(Loadable::Loading)));
            root = root.child(header);
            let mut body = if loading {
                col()
                    .w_full()
                    .grow(1.)
                    .center()
                    .gap(u)
                    .child(self.image("stremio_symbol.png", 5.))
                    .child(
                        self.label("Loading details…", 1.1, 500.)
                            .color(self.c.muted),
                    )
            } else {
                self.empty(
                    if model.meta_items.is_empty() {
                        "No addons provide details for this title"
                    } else {
                        "No metadata found"
                    },
                    "empty.png",
                )
                .child(self.pill("Retry").key("retry").on_press(State::refresh))
                .child(
                    self.pill("Manage addons")
                        .on_press(|s: &mut State| s.go(Page::Addons)),
                )
            };
            if !loading
                && let Page::Details { kind, id, video } = &self.s.page
                && kind == "movie"
                && id.starts_with("tt")
            {
                let alternate = Page::details("series", id, video.as_deref());
                body = body.child(
                    self.pill("Look up as a series")
                        .on_press(move |s: &mut State| s.go(alternate.clone())),
                );
            }
            if target.is_some() {
                let req = model.meta_items.first().map(|m| &m.request);
                return root.child(
                    row()
                        .w_full()
                        .grow(1.)
                        .min_h(0.)
                        .pr(right)
                        .pt(u)
                        .pb(right)
                        .child(col().w(0.).grow(1.).h_full().child(body))
                        .child(self.details_panel(panel, self.streams(req, None, None))),
                );
            }
            return root.child(body);
        };
        let m = &item.preview;
        let video = target.and_then(|path| item.videos.iter().find(|v| v.id == path.id));
        let episode = video.filter(|v| {
            v.series_info.is_some()
                || m.behavior_hints.default_video_id.is_none() && !item.is_live()
        });
        let content = if target.is_some() {
            self.streams(Some(req), Some(item), video)
        } else {
            self.videos(item)
        };
        if self.layout_width() <= 800. {
            return self.compact_details(root, header, item, episode, content);
        }
        let bg = self.c.bg;
        root = root
            .child(
                self.s
                    .art
                    .picture(m.background.as_ref(), SurfaceFit::Fill)
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .opacity(0.62)
                    .surface_anchor(Align::End, Align::Center),
            )
            .child(el().absolute(0., 0.).w_full().h_full().linear_gradient(
                std::f32::consts::FRAC_PI_2,
                [
                    (0., bg.alpha(0.94)),
                    (0.22, bg.alpha(0.86)),
                    (0.40, bg.alpha(0.60)),
                    (0.58, bg.alpha(0.2)),
                    (0.70, bg.alpha(0.)),
                ],
            ))
            .child(el().absolute(0., 0.).w_full().h_full().linear_gradient(
                0.,
                [
                    (0., bg.alpha(0.90)),
                    (0.26, bg.alpha(0.4)),
                    (0.46, bg.alpha(0.)),
                    (0.82, bg.alpha(0.)),
                    (1., bg.alpha(0.55)),
                ],
            ))
            .child(header);
        let width = (self.w - left - right - panel - 2. * u).min(50. * u);
        let body = row()
            .grow(1.)
            .min_h(0.)
            .w_full()
            .pl(left)
            .pr(right)
            .pt(u)
            .pb(right)
            .child(self.details_hero(item, episode, width))
            .child(el().grow(1.));
        root.child(body.child(self.details_panel(panel, content)))
    }

    fn details_panel(&self, width: f32, content: El) -> El {
        col()
            .key("details-panel")
            .w(width)
            .h_full()
            .radius(1.5 * self.u)
            .clip_rounded(1.5 * self.u)
            .backdrop_blur(8.)
            .fill(self.c.overlay)
            .child(content)
    }

    fn details_hero(&self, item: &MetaItem, video: Option<&Video>, width: f32) -> El {
        let u = self.u;
        let m = &item.preview;
        let bottom = if self.layout_width() > 1000. {
            2. * u
        } else {
            1.25 * u
        };
        let short = self.h <= 500.;
        let reserve = if short { u } else { 1.5 * u };
        let available = self.h - self.bar_height() - u - bottom - reserve;
        let mut hero = col().w_full().min_h(available.max(0.)).pt(0.5 * u);
        let ratio = m
            .logo
            .as_ref()
            .and_then(|url| self.s.art.dimensions(url))
            .map(|(w, h)| w as f32 / h as f32)
            .unwrap_or(2.58);
        let height = (9. * u)
            .min(width.min(30. * u) / ratio)
            .min(15.3 * u / ratio.sqrt());
        let logo = self.title_art(m, height * ratio, height);
        hero = hero
            .child(logo.self_start())
            .child(el().grow(1.).min_h(if short { u } else { 2.25 * u }));
        if let Some(v) = video {
            let watched = self.watched(v);
            let hidden = self.m.ctx.profile.settings.hide_spoilers && !watched;
            if let Some(url) = v.thumbnail.as_ref().and_then(|s| Url::parse(s).ok())
                && !hidden
                && self.h > 700.
            {
                let w = (19. * u).min(width);
                hero = hero
                    .child(
                        self.s
                            .art
                            .picture(Some(&url), SurfaceFit::Fill)
                            .size(w, w * 0.5625)
                            .clip_rounded(0.75 * u)
                            .opacity(0.92),
                    )
                    .child(el().h(1.5 * u));
            }
            let label = if hidden {
                self.tr("Episode").to_owned()
            } else if !v.title.is_empty() {
                v.title.clone()
            } else {
                episode_name(v)
            };
            hero = hero.child(
                self.txt(label, if short { 1.5 } else { 1.875 }, 600.)
                    .wrap()
                    .w_full(),
            );
            hero = hero.child(self.episode_facts(v, m, false).pt(1.25 * u));
            if let Some(desc) = v
                .overview
                .as_deref()
                .filter(|_| !hidden)
                .or(m.description.as_deref())
            {
                hero = hero.child(el().h(u)).child(self.description(desc, width));
            }
        } else {
            hero = hero.child(self.facts(m, false));
            if let Some(desc) = &m.description {
                hero = hero
                    .child(el().h(if short { 0.75 * u } else { 1.5 * u }))
                    .child(self.description(desc, width));
            }
            if item.is_live() {
                hero = hero.child(self.broadcasts(item));
            }
            if !short || self.s.description_expanded {
                hero = hero.child(el().h(1.75 * u)).child(self.meta_links(m));
            }
        }
        let controls = self.detail_actions(m);
        let mut area = hero.child(el().h(if short { u } else { 2.5 * u }));
        if let Some(resume) = self.resume_button(m, video) {
            area = area.child(resume).child(el().h(u));
        }
        scroll("hero")
            .min_w(width)
            .w(width)
            .max_w(width)
            .h_full()
            .pb(reserve)
            .child(area.child(controls))
    }

    fn description(&self, text: &str, width: f32) -> El {
        let short = self.h <= 500.;
        let mut description = self
            .paragraph(
                text,
                if short { 0.875 } else { 0.9375 },
                if short { 1.4 } else { 1.734375 },
            )
            .key("description")
            .w(width.min(37.5 * self.u))
            .color(self.c.muted)
            .cursor(rune::Cursor::Pointer)
            .on_press(|s: &mut State| s.description_expanded = !s.description_expanded);
        if !self.s.description_expanded {
            description = description.max_lines(if short { 2 } else { 3 });
        }
        description
    }

    fn broadcasts(&self, item: &MetaItem) -> El {
        let u = self.u;
        let mut list = col().w_full().gap(0.4 * u);
        let now = Utc::now();
        for show in item
            .videos
            .iter()
            .filter(|v| v.epg_info.as_ref().is_some_and(|info| info.end_time > now))
        {
            let Some(info) = &show.epg_info else { continue };
            list = list.child(
                row()
                    .w_full()
                    .padding(u)
                    .gap(u)
                    .radius(0.5 * u)
                    .fill(if info.is_live(now) {
                        self.c.accent
                    } else {
                        self.c.surface
                    })
                    .child(
                        self.txt(
                            info.start_time
                                .with_timezone(&Local)
                                .format("%H:%M")
                                .to_string(),
                            1.,
                            600.,
                        ),
                    )
                    .child(self.txt(&show.title, 1., 500.).truncate().grow(1.)),
            );
        }
        list
    }

    fn resume_button(&self, m: &MetaItemPreview, video: Option<&Video>) -> Option<El> {
        let saved = self.m.ctx.library.items.get(&m.id)?;
        let id = saved.state.video_id.as_ref()?;
        if saved.state.time_offset == 0 || video.is_some_and(|v| &v.id != id) {
            return None;
        }
        let key = StreamsItemKey {
            meta_id: m.id.clone(),
            video_id: id.clone(),
        };
        let source = self.m.ctx.streams.items.get(&key).map(saved_selection);
        if source.is_none()
            && self
                .m
                .details
                .selected
                .as_ref()
                .is_some_and(|s| s.stream_path.is_some())
        {
            return None;
        }
        let page = Page::details(&m.r#type, &m.id, Some(id));
        let title = title_for(m, video);
        let minutes = saved
            .state
            .duration
            .saturating_sub(saved.state.time_offset)
            .div_ceil(60000);
        let mut btn = button("Resume")
            .key("resume-title")
            .gap(self.u)
            .h(4. * self.u)
            .px(2. * self.u)
            .radius(2. * self.u)
            .fill(self.c.accent)
            .self_start()
            .child(self.icon("play", 1.5, self.c.fg))
            .child(self.label("Resume", 1., 600.));
        if minutes > 0 {
            btn = btn.child(self.txt(format!("{minutes} min left"), 0.9, 400.));
        }
        Some(btn.on_press(move |s: &mut State| {
            if let Some(src) = &source {
                s.play(src.clone(), title.clone())
            } else {
                s.go(page.clone())
            }
        }))
    }

    fn episode_facts(&self, video: &Video, m: &MetaItemPreview, compact: bool) -> El {
        let mut facts = row()
            .center_y()
            .min_h(1.5 * self.u)
            .gap(if compact { 1.75 } else { 2.5 } * self.u)
            .flex_wrap();
        if compact {
            facts = facts.center();
        }
        if let Some(date) = video.released {
            facts = facts.child(self.txt(date.format("%b %-d, %Y").to_string(), 1., 600.));
        }
        if let Some(runtime) = &m.runtime {
            facts = facts.child(self.txt(runtime, 1., 600.));
        }
        facts
    }

    fn detail_actions(&self, m: &MetaItemPreview) -> El {
        let u = self.u;
        let compact = self.layout_width() <= 800.;
        let mut controls = row().w_full().gap(u).flex_wrap();
        if compact {
            controls = controls.center();
        }
        if let Some(trailer) = self.trailer(m, compact || self.layout_width() > 850.) {
            controls = controls.child(trailer);
        }
        if !compact {
            controls = controls.child(self.library_toggles(m));
        }
        if self.m.ctx.profile.auth.is_some() && !compact {
            let mut ratings = row().fill(self.c.surface).radius(2. * u);
            for (rating, icon, active, label) in [
                (Rating::Liked, "thumbs-up-outline", "thumbs-up", "Like"),
                (Rating::Loved, "heart-outline", "heart", "Love"),
            ] {
                let selected = self
                    .m
                    .details
                    .rating_info
                    .as_ref()
                    .and_then(Loadable::ready)
                    .and_then(|info| info.status.as_ref())
                    == Some(&rating);
                ratings = ratings.child(
                    self.round(if selected { active } else { icon }, label, selected)
                        .key(label)
                        .on_press(move |s: &mut State| {
                            s.detail_action(ActionMetaDetails::Rate(
                                (!selected).then(|| rating.clone()),
                            ))
                        }),
                );
            }
            controls = controls.child(ratings);
        }
        let share = m
            .links
            .iter()
            .find(|l| l.category.eq_ignore_ascii_case("share") && crate::playback::web(&l.url))
            .map(|link| link.url.to_string())
            .unwrap_or_else(|| format!("https://web.stremio.com/#/detail/{}/{}", m.r#type, m.id));
        let share_button = if compact {
            button(self.tr("Share"))
                .gap(0.75 * u)
                .h(3. * u)
                .px(1.5 * u)
                .radius(2. * u)
                .child(self.icon("share", 1.3, self.c.fg))
                .child(self.label("Share", 0.9375, 500.))
        } else {
            self.round("share", "Copy share link", false)
        };
        controls.child(
            share_button
                .key("share-title")
                .fill(self.c.surface)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.copy(&share);
                    s.tell("Share link copied");
                }),
        )
    }

    fn watched(&self, video: &Video) -> bool {
        let watched = if self.s.playing.is_some() {
            &self.m.player.watched
        } else {
            &self.m.details.watched
        };
        watched.as_ref().is_some_and(|w| w.get_video(&video.id))
    }

    pub(super) fn episode_drawer(&self, p: &crate::playback::Playing) -> El {
        let u = self.u;
        let width = 27.5 * u;
        let player = &self.m.player;
        let item = player
            .meta_item
            .as_ref()
            .and_then(|m| m.content.as_ref()?.ready());
        let heading = item.map_or(p.title.as_str(), |m| &m.preview.name);
        let mut drawer = col()
            .key("episode-drawer")
            .absolute(self.w - width, 0.)
            .w(width)
            .h_full()
            .padding(u)
            .fill(self.c.popup.alpha(0.98))
            .radius(1.5 * u)
            .shadow(8., 32., Color::srgb(0).alpha(0.4))
            .directional_focus()
            .modal(true, |s: &mut State| s.toggle_drawer())
            .child(
                row()
                    .w_full()
                    .gap(u)
                    .center_y()
                    .child(self.txt(heading, 1.2, 600.).grow(1.).truncate())
                    .child(
                        self.icon_button("chevron-forward", "Close")
                            .key("drawer-close")
                            .on_press(State::toggle_drawer),
                    ),
            );
        if let Some(q) = p.queue() {
            let mut list = scroll("queue-items").gap(0.25 * u);
            for (index, file) in q.items.iter().enumerate() {
                let selected = index == q.current;
                let mut entry = button(&file.title)
                    .key(format!("queue-item-{index}"))
                    .checked(selected)
                    .w_full()
                    .min_h(3.8 * u)
                    .padding(u)
                    .gap(0.8 * u)
                    .radius(0.75 * u)
                    .hover(self.c.hover)
                    .child(
                        self.txt(format!("{:02}", index + 1), 0.9, 500.)
                            .color(self.c.muted),
                    )
                    .child(
                        self.txt(&file.title, 1., 500.)
                            .truncate()
                            .grow(1.)
                            .min_w(0.),
                    )
                    .on_press(move |s: &mut State| s.queued_video(index));
                if selected {
                    entry = entry
                        .fill(self.c.surface)
                        .child(self.icon("play", 1.2, self.c.accent));
                }
                list = list.child(entry);
            }
            return drawer
                .child(self.label("Play queue", 1.25, 600.).padding(u))
                .child(list);
        }
        if let Some(item) = item {
            if item.videos.len() > 1 && player.live.is_none() {
                return drawer.child(col().w_full().grow(1.).min_h(0.).child(self.videos(item)));
            }
            let m = &item.preview;
            let mut info = scroll("player-details")
                .padding(u)
                .gap(1.8 * u)
                .child(self.title_art(m, width - 4. * u, 7. * u))
                .child(self.facts(m, false));
            if let Some(description) = &m.description {
                info = info.child(self.paragraph(description, 1., 1.55));
            }
            if let Some(live) = &player.live {
                for (label, entry) in [("Now", &live.current_program), ("Next", &live.next_program)]
                {
                    if let Some(video) = entry {
                        info = info
                            .child(self.label(label, 0.95, 700.).color(self.c.muted))
                            .child(self.txt(&video.title, 1.1, 500.).wrap());
                    }
                }
            }
            info = info.child(self.meta_links(m));
            let page = Page::title(m);
            drawer = drawer.child(info).child(
                self.pill("Show details")
                    .on_press(move |s: &mut State| s.go(page.clone())),
            );
        } else {
            let (w, h) = p.state.video_size.unwrap_or_default();
            let mut info = scroll("player-info")
                .padding(u)
                .gap(u)
                .child(self.label("Playback information", 1.2, 600.))
                .child(self.txt(format!("{w} × {h}   ·   {:.2}×", p.state.speed), 1., 500.));
            for track in p.state.tracks.iter().filter(|t| t.selected) {
                info = info.child(self.txt(super::player::track_label(track), 1., 400.).wrap());
            }
            drawer = drawer.child(info);
        }
        drawer
    }

    fn videos(&self, item: &MetaItem) -> El {
        let u = self.u;
        if item.videos.is_empty() && self.s.playing.is_none() && item.preview.r#type == "series" {
            return scroll("empty-season")
                .pt(u)
                .items_center()
                .child(self.episode_search())
                .child(self.label("No videos found", 1., 500.).color(self.c.muted));
        }
        let saved = self.m.ctx.library.items.get(&item.preview.id);
        let current = self
            .s
            .playing
            .as_ref()
            .and_then(|p| p.selection.stream_request.as_ref())
            .map(|r| r.path.id.as_str())
            .or_else(|| saved.and_then(|s| s.state.video_id.as_deref()));
        let mut seasons = item
            .videos
            .iter()
            .filter_map(|v| v.series_info.as_ref().map(|i| i.season))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if seasons.len() > 1 && seasons.first() == Some(&0) {
            seasons.rotate_left(1);
        }
        let season = self
            .s
            .season
            .filter(|s| seasons.contains(s))
            .or_else(|| {
                item.videos
                    .iter()
                    .find(|v| Some(v.id.as_str()) == current)
                    .and_then(|v| v.series_info.as_ref().map(|i| i.season))
            })
            .or_else(|| seasons.first().copied());
        let narrow = self.layout_width() <= 1000.;
        let mut panel = col()
            .w_full()
            .h_full()
            .pt(if narrow { u } else { 1.25 * u })
            .px(0.625 * u)
            .gap(0.75 * u);
        if let Some(season) = season {
            let choices: Vec<_> = seasons
                .iter()
                .map(|&n| {
                    Choice::new(season_name(n), move |s| s.set_season(n)).checked(n == season)
                })
                .collect();
            let mut header = row().w_full().center_y().gap(0.5 * u).px(if narrow {
                0.375 * u
            } else {
                0.625 * u
            });
            let index = seasons.iter().position(|v| *v == season).unwrap_or(0);
            for (key, icon, dir) in [
                ("Previous season", "chevron-back", -1),
                ("Next season", "chevron-forward", 1),
            ] {
                if dir > 0 {
                    header = header.child(
                        self.dropdown("season", &season_name(season), choices.clone())
                            .px(1.125 * u)
                            .h(2.75 * u)
                            .w(0.)
                            .grow(1.),
                    );
                }
                let mut btn = button(key)
                    .key(key)
                    .size(2.75 * u, 2.75 * u)
                    .radius(2. * u)
                    .fill(self.c.surface)
                    .hover(self.c.hover)
                    .child(self.icon(icon, 1.15, self.c.fg));
                if let Some(n) = index
                    .checked_add_signed(dir)
                    .and_then(|i| seasons.get(i))
                    .copied()
                {
                    btn = btn.on_press(move |s: &mut State| s.set_season(n));
                } else {
                    btn = btn.opacity(0.3);
                }
                header = header.child(btn);
            }
            panel = panel.child(header);
        } else {
            panel = panel.child(self.label("Videos", 1.1, 600.).px(u));
        }
        let search = text_input(&self.s.input, TextStyle::new(0.9375 * u, 400.))
            .single_line()
            .key("search-videos")
            .label(self.tr("Search videos"))
            .placeholder(self.tr("Search videos"), self.c.muted)
            .grow(1.)
            .h_full()
            .align_y(Align::Center)
            .color(self.c.fg)
            .on_edit(|s: &mut State| &mut s.input);
        panel = panel.child(
            row().w_full().px(0.625 * u).child(
                row()
                    .w_full()
                    .h(2.75 * u)
                    .px(1.125 * u)
                    .radius(2. * u)
                    .fill(self.c.surface)
                    .gap(u)
                    .center_y()
                    .child(search)
                    .child(self.icon("search", 1.125, self.c.muted)),
            ),
        );
        if let Some(saved) = saved.filter(|s| !s.removed) {
            let (id, enabled) = (saved.id.clone(), !saved.state.no_notif);
            panel = panel.child(
                self.checkbox("Notifications", enabled)
                    .key("notifications")
                    .px(u)
                    .h(2.75 * u)
                    .on_press(move |s: &mut State| {
                        s.core.account(ActionCtx::ToggleLibraryItemNotifications(
                            id.clone(),
                            enabled,
                        ))
                    }),
            );
        }
        let query = self.s.input.text.trim().to_lowercase();
        let mut list = scroll(format!("videos-{}", season.unwrap_or_default()))
            .mt(-0.25 * u)
            .gap(0.25 * u)
            .pb(u);
        let videos = item
            .videos
            .iter()
            .filter(|v| v.series_info.as_ref().map(|i| i.season) == season)
            .collect::<Vec<_>>();
        let all = videos.iter().all(|v| self.watched(v));
        let mut any = false;
        for (index, video) in videos.into_iter().enumerate() {
            let name = episode_name(video);
            if !query.is_empty()
                && !name.to_lowercase().contains(&query)
                && !video.id.to_lowercase().contains(&query)
            {
                continue;
            }
            any = true;
            let key = format!("episode-{index}");
            let watched = self.watched(video);
            let hidden = self.m.ctx.profile.settings.hide_spoilers && !watched;
            let active = current == Some(&video.id);
            let name = if hidden {
                format!(
                    "Episode {}",
                    video
                        .series_info
                        .as_ref()
                        .map_or(index as u32 + 1, |e| e.episode)
                )
            } else {
                name
            };
            let page = Page::details(&item.preview.r#type, &item.preview.id, Some(&video.id));
            let mut segment = button(&name)
                .key(key.clone())
                .w_full()
                .padding(0.625 * u)
                .gap(u)
                .radius(u)
                .fill(if active {
                    self.c.hover
                } else {
                    Color::srgb(0).alpha(0.)
                })
                .hover(self.c.hover)
                .on_press(move |s: &mut State| {
                    if active && s.playing.is_some() {
                        s.toggle_drawer();
                    } else if s.playing.is_some() {
                        s.choose_episode_stream(page.clone(), false);
                    } else {
                        s.go(page.clone());
                    }
                });
            let thumb = video.thumbnail.as_ref().and_then(|t| Url::parse(t).ok());
            let mut art = el()
                .size(9. * u, 5.0625 * u)
                .clip_rounded(0.55 * u)
                .fill(self.c.surface)
                .center();
            if hidden || thumb.is_none() {
                art = art.child(self.icon("play", 1.5, self.c.faint));
            } else {
                art = art.child(
                    self.s
                        .art
                        .picture(thumb.as_ref(), SurfaceFit::Fill)
                        .w_full()
                        .h_full(),
                );
            }
            if let Some(saved) = saved.filter(|s| active && s.progress() > 0.) {
                art = art.child(
                    el().absolute(0., 4.8125 * u)
                        .h(0.25 * u)
                        .w((saved.progress() as f32 / 100.).min(1.) * 9. * u)
                        .fill(self.c.accent),
                );
            }
            let mut details = col().w(0.).grow(1.).gap(0.25 * u).child(
                self.txt(&name, 0.9375, 500.)
                    .w_full()
                    .max_lines(if self.layout_width() <= 1000. { 2 } else { 1 }),
            );
            if let Some(date) = video.released {
                details = details.child(
                    self.txt(date.format("%b %e, %Y").to_string(), 0.8, 500.)
                        .color(self.c.muted),
                );
            }
            let entry = video.clone();
            let mut options = vec![Choice::new(
                if watched {
                    "Mark as unwatched"
                } else {
                    "Mark as watched"
                },
                move |s| s.mark_video(entry.clone(), !watched),
            )];
            if let Some(n) = season {
                options.push(Choice::new(
                    if all {
                        "Mark season as unwatched"
                    } else {
                        "Mark season as watched"
                    },
                    move |s| s.mark_season(n, !all),
                ));
            }
            segment =
                segment
                    .child(art)
                    .child(details)
                    .on_secondary_press(move |s: &mut State, _, _| {
                        s.choices(key.clone(), options.clone())
                    });
            if watched {
                segment = segment.child(self.icon("checkmark", 1.4, self.c.accent));
            }
            list = list.child(segment);
        }
        if !any {
            if self.s.playing.is_none() && item.preview.r#type == "series" {
                list = list.child(self.episode_search());
            }
            list = list.child(
                self.label("No videos found", 1., 500.)
                    .padding(u)
                    .color(self.c.muted),
            );
        }
        panel.child(list)
    }

    fn streams(
        &self,
        meta_request: Option<&ResourceRequest>,
        item: Option<&MetaItem>,
        video: Option<&Video>,
    ) -> El {
        let u = self.u;
        let model = &self.m.details;
        let inset = if self.layout_width() <= 1000. {
            u
        } else {
            1.25 * u
        };
        let mut panel = col().w_full().h_full().pt(inset).gap(0.5 * u);
        let mut title = row().w_full().px(inset).center_y().gap(0.5 * u);
        if let Some(item) = item
            && !item.videos.is_empty()
            && item.preview.behavior_hints.default_video_id.is_none()
            && !item.is_live()
        {
            let page = Page::title(&item.preview);
            title = title.child(
                button(self.tr("Episodes"))
                    .key("to-episodes")
                    .ml(-0.375 * u)
                    .size(2.25 * u, 2.25 * u)
                    .radius(1.25 * u)
                    .hover(self.c.surface)
                    .child(self.icon("chevron-back", 1., self.c.fg))
                    .on_press(move |s: &mut State| {
                        if s.history.last() == Some(&page) {
                            s.back();
                        } else {
                            s.show(page.clone());
                        }
                    }),
            );
        }
        if let Some(video) = video.filter(|_| self.layout_width() > 800.) {
            let mut label = video
                .series_info
                .as_ref()
                .map(|i| format!("S{}E{}", i.season, i.episode))
                .unwrap_or_default();
            if !video.title.is_empty()
                && (!self.m.ctx.profile.settings.hide_spoilers || self.watched(video))
            {
                if !label.is_empty() {
                    label.push_str(" · ");
                }
                label.push_str(&video.title);
            }
            if !label.is_empty() {
                title = title.child(self.txt(label, 1., 600.).truncate().grow(1.));
                panel = panel.child(title.mb(0.625 * u));
            }
        }
        if self.offline {
            panel = panel.child(
                row().w_full().px(inset).pt(0.75 * u).child(
                    row()
                        .w_full()
                        .role("status")
                        .key("offline-notice")
                        .center_y()
                        .gap(0.625 * u)
                        .px(0.875 * u)
                        .py(0.625 * u)
                        .radius(0.75 * u)
                        .fill(self.c.surface)
                        .child(self.icon("warning", 1., self.c.fg))
                        .child(
                            self.label("You are currently offline", 0.875, 400.)
                                .shrink()
                                .wrap(),
                        ),
                ),
            );
        }
        let ctx = &self.m.ctx;
        let StreamGroups {
            ready: groups,
            loading,
            failed,
        } = stream_groups(model, &ctx.profile.addons, &ctx.content_settings);
        let active_group = groups
            .iter()
            .find(|g| Some(&g.request.base) == self.s.source.as_ref());
        let selected = active_group.map(|g| &g.request.base);
        let mut choices =
            vec![Choice::new("All addons", |s| s.source = None).checked(selected.is_none())];
        let mut seen = std::collections::HashSet::new();
        for g in &groups {
            let url = g.request.base.clone();
            if !seen.insert(url.clone()) {
                continue;
            }
            let active = selected == Some(&url);
            choices.push(
                Choice::new(g.name.clone(), move |s| s.source = Some(url.clone())).checked(active),
            );
        }
        let label = active_group
            .map(|g| g.name.clone())
            .unwrap_or_else(|| "All addons".into());
        if seen.len() > 1 {
            panel = panel.child(
                row()
                    .w_full()
                    .px(1.25 * u)
                    .child(self.dropdown("stream-addon", &label, choices).w_full()),
            );
        }
        let mut list = scroll("streams").px(0.8 * u).gap(0.5 * u).pb(2. * u);
        let mut n = 0;
        for provider in groups {
            let request = provider.request;
            if selected.is_some_and(|s| s != &request.base) {
                continue;
            }
            if selected.is_none() {
                list = list.child(
                    self.txt(provider.name.to_uppercase(), 0.85, 600.)
                        .color(self.c.muted)
                        .px(u)
                        .pt(u),
                );
            }
            for stream in provider.entries {
                let src = selection(stream.clone(), meta_request.cloned(), Some(request.clone()));
                let title = item
                    .map(|m| title_for(&m.preview, video))
                    .or_else(|| stream.behavior_hints.filename.clone())
                    .or_else(|| stream.name.clone())
                    .unwrap_or_else(|| request.path.id.clone());
                list = list.child(self.stream_button(src, n, title));
                n += 1;
            }
        }
        if loading > 0 {
            list = list.child(
                self.txt(format!("Loading from {loading} addons…"), 0.96, 500.)
                    .padding(u)
                    .color(self.c.muted),
            );
        }
        if n == 0 && loading == 0 {
            if matches!(&self.s.page, Page::Details {kind, ..} if kind == "series") {
                list = list.child(self.episode_search());
            }
            let msg = if video
                .and_then(|v| v.released)
                .is_some_and(|d| d > Utc::now())
            {
                "Upcoming"
            } else {
                "No streams were found"
            };
            list = list.child(
                col()
                    .w_full()
                    .pt(1.5 * u)
                    .center()
                    .gap(u)
                    .child(self.image("empty.png", 8.))
                    .child(self.label(msg, 1., 500.).color(self.c.muted)),
            );
        }
        if failed > 0 && !self.offline {
            list = list.child(
                self.pill(&format!("Retry failed addons ({failed})"))
                    .key("retry-streams")
                    .self_center()
                    .on_press(State::refresh),
            );
        }
        list = list.child(
            button(self.tr("Install addons"))
                .key("more-addons")
                .radius(1.5 * u)
                .px(1.5 * u)
                .gap(0.6 * u)
                .h(3. * u)
                .mt(u)
                .fill(self.c.surface)
                .hover(self.c.hover)
                .child(self.icon("addons", 1.25, self.c.fg))
                .child(self.label("Install addons", 1., 600.))
                .self_center()
                .on_press(|s: &mut State| s.go(Page::Addons)),
        );
        panel.child(list)
    }

    fn stream_button(&self, source: Selected, index: usize, title: String) -> El {
        let u = self.u;
        let stream = &source.stream;
        let key = format!("stream-{index}");
        let name = stream
            .name
            .as_deref()
            .or(stream.behavior_hints.filename.as_deref())
            .unwrap_or("Stream");
        let icon = match &stream.source {
            StreamSource::External { .. } | StreamSource::PlayerFrame { .. } => "open-in-browser",
            StreamSource::Torrent { .. } => "magnet-link",
            StreamSource::YouTube { .. } => "youtube",
            _ => "play",
        };
        let last_used = self
            .m
            .details
            .last_used_stream
            .as_ref()
            .and_then(|s| s.content.as_ref())
            .and_then(Loadable::ready)
            .and_then(Option::as_ref)
            .is_some_and(|s| s.is_source_match(stream));
        let mut labels = col()
            .w(0.)
            .grow(1.)
            .gap(0.5 * u)
            .child(self.txt(name, 1., 600.).wrap().w_full());
        if let Some(desc) = stream
            .description
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            labels = labels.child(self.paragraph(desc, 0.9, 1.3).color(self.c.muted));
        }
        if last_used {
            labels = labels.child(self.label("Last used", 0.85, 600.).color(self.c.accent));
        }
        let actions = self.stream_choices(stream, &title);
        let mut line = row()
            .w_full()
            .padding(0.5 * u)
            .radius(u)
            .fill(self.c.surface)
            .hover(self.c.hover)
            .center_y();
        let mut play = button(name)
            .key(key.clone())
            .w(0.)
            .grow(1.)
            .gap(u)
            .padding(0.6 * u)
            .child(self.icon(icon, 1.5, self.c.fg))
            .child(labels)
            .on_press(move |s: &mut State| s.play(source.clone(), title.clone()));
        if !actions.is_empty() {
            let items = actions.clone();
            play = play.on_secondary_press(move |s: &mut State, _, _| {
                s.choices(key.clone(), items.clone())
            });
            let anchor = format!("stream-options-{index}");
            line = line.child(play).child(
                self.icon_button("more-vertical", "Stream options")
                    .key(anchor.clone())
                    .w(2.5 * u)
                    .on_press(move |s: &mut State| s.choices(anchor.clone(), actions.clone())),
            );
        } else {
            line = line.child(play);
        }
        line
    }

    fn stream_choices(&self, stream: &Stream, title: &str) -> Vec<Choice> {
        let server = &self.m.ctx.profile.settings.streaming_server_url;
        let mut actions = Vec::new();
        if let Some(url) = media_url(stream, server) {
            let target = url.clone();
            actions.push(Choice::with_tx("Copy stream link", move |s, tx| {
                tx.copy(target.as_str());
                s.tell("Stream link copied");
            }));
            actions.push(Choice::download(url, title.to_owned(), stream));
        }
        if let Some(magnet) = stream.download_url().filter(|v| v.starts_with("magnet:")) {
            actions.push(Choice::with_tx("Copy magnet link", move |s, tx| {
                tx.copy(&magnet);
                s.tell("Magnet link copied");
            }));
        }
        if let StreamSource::External {
            external_url: Some(link),
            ..
        } = &stream.source
            && crate::playback::web(link)
        {
            let url = link.clone();
            actions.push(Choice::with_tx("Copy link", move |s, tx| {
                tx.copy(url.as_str());
                s.tell("Link copied");
            }));
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stremio_core::models::common::ResourceLoadable;
    use stremio_core::types::{
        addon::ResourcePath,
        content_settings::{ContentSettings, ContentSettingsKey},
    };

    #[test]
    fn stream_panel_obeys_synced_provider_visibility_order_titles_and_embedded_sources() {
        let mut model = MetaDetails::default();
        let mut preferences = ContentSettingsBucket::new(None);
        let mut addons = Vec::new();
        for (name, position, hidden, title) in [
            ("first", 2, false, None),
            ("second", 1, false, Some("My provider")),
            ("hidden", 0, true, None),
        ] {
            let addon: Descriptor = serde_json::from_value(serde_json::json!({
                "transportUrl":format!("https://{name}.invalid/manifest.json"),
                "manifest":{"id":name,"name":name,"version":"1.0.0","resources":["stream"],"types":["movie"],"catalogs":[]}
            })).unwrap();
            let group = ContentSettingsGroup::Streams;
            preferences.add(
                ContentSettingsKey::from((&group, &addon)),
                ContentSettings {
                    group,
                    position,
                    hidden,
                    title: title.map(str::to_owned),
                },
            );
            model.streams.push(ResourceLoadable {
                request: ResourceRequest::new(
                    addon.transport_url.clone(),
                    ResourcePath::without_extra("stream", "movie", "example"),
                ),
                content: Some(Loadable::Ready(vec![Stream::default()])),
            });
            addons.push(addon);
        }
        let names = |model: &MetaDetails| {
            stream_groups(model, &addons, &preferences)
                .ready
                .into_iter()
                .map(|g| g.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&model), ["My provider", "first"]);
        model.streams[1].content = Some(Loadable::Ready(vec![]));
        assert_eq!(names(&model), ["first"]);
        model.streams[1].content = Some(Loadable::Err(ResourceError::UnexpectedResponse(
            "test".into(),
        )));
        assert_eq!(names(&model), ["first"]);
        assert_eq!(stream_groups(&model, &addons, &preferences).failed, 1);
        model.streams[1].content = Some(Loadable::Loading);
        assert_eq!(names(&model), ["first"]);
        assert_eq!(stream_groups(&model, &addons, &preferences).loading, 1);
        model.meta_streams.push(model.streams[0].clone());
        assert_eq!(names(&model), ["first"]);
    }
}

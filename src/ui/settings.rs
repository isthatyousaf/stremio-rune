mod account;
mod content;
mod player;
mod profiles;

use rune::{Align, El, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text_input};
use std::time::{Duration, Instant};
use stremio_core::{runtime::msg::ActionCtx, types::profile::Settings};

use super::{Choice, Ui, button, languages::locale, scroll};
use crate::{Page, State, engine::Desktop};

#[derive(Default)]
pub(crate) struct Preferences {
    search: TextEdit,
    preview_zoom: Option<usize>,
    trakt: Option<(Instant, Instant)>,
    profile: Option<account::ProfileForm>,
    manager: profiles::Manager,
    importing: bool,
    content: content::Content,
    discord_setup: bool,
    discord_id: TextEdit,
}

impl Preferences {
    #[cfg(test)]
    pub(crate) fn import_busy(&self) -> bool {
        self.importing
    }
    pub(crate) fn clear_search(&mut self) {
        self.search.clear();
        self.preview_zoom = None;
        self.profile = None;
        self.manager = profiles::Manager::default();
        self.content.cancel_edit();
        self.discord_setup = false;
        self.discord_id.clear();
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    #[default]
    Interface,
    Content,
    Player,
    Integrations,
    Device,
    Streaming,
    Profiles,
    Account,
    Shortcuts,
    Help,
}

impl Tab {
    fn name(self) -> &'static str {
        match self {
            Self::Interface => "Interface",
            Self::Content => "Content",
            Self::Player => "Player",
            Self::Integrations => "Integrations",
            Self::Device => "Playback and app",
            Self::Streaming => "Streaming",
            Self::Account => "Account",
            Self::Profiles => "Manage profiles",
            Self::Shortcuts => "Shortcuts",
            Self::Help => "Help and about",
        }
    }

    fn tags(self) -> &'static str {
        match self {
            Self::Interface => {
                "language zoom scale theme appearance hide spoilers board spotlight navigation history gamepad controller"
            }
            Self::Content => {
                "catalogs visibility order addons cinemeta configure filter streams presets"
            }
            Self::Player => {
                "subtitles audio language font color size seek clock autoplay binge watching next episode external player"
            }
            Self::Integrations => "trakt calendar sync scrobble",
            Self::Device => {
                "surround sound hardware decoding audio passthrough pause minimize fullscreen mpv config discord rich presence video renderer gpu hdr vulkan tone mapping"
            }
            Self::Streaming => "server url address cache torrent profile transcoding https drive",
            Self::Profiles => "user pin addons edit name switch import customize content",
            Self::Account => "sign in login logout sign up password plan export",
            Self::Shortcuts => "keyboard keys",
            Self::Help => "support about version terms privacy source code",
        }
    }
}

const ZOOM: [u8; 5] = [75, 100, 125, 150, 175];

impl State {
    fn set_zoom(&mut self, index: usize) {
        self.settings.preview_zoom = None;
        if self.page == Page::Settings(None) {
            self.page = Page::Settings(Some(Tab::Interface));
        }
        self.update_settings(|p| p.interface_scale = ZOOM[index]);
    }

    pub(crate) fn zoom(&self, key: char) {
        self.update_settings(|p| {
            let current = p.interface_scale;
            p.interface_scale = match key {
                '0' => 100,
                '-' => ZOOM.into_iter().rev().find(|&v| v < current).unwrap_or(75),
                _ => ZOOM.into_iter().find(|&v| v > current).unwrap_or(175),
            };
        });
    }

    pub(crate) fn update_settings(&self, f: impl FnOnce(&mut Settings)) {
        let mut settings = self.core.read().ctx.profile.settings.clone();
        f(&mut settings);
        self.core.account(ActionCtx::UpdateSettings(settings));
    }

    fn settings_tab(&mut self, tab: Tab) {
        self.go(Page::Settings(Some(tab)));
    }

    pub(crate) fn settings_route(&mut self, page: Option<&str>) {
        let tab = {
            let model = self.core.read();
            let p = &model.ctx.profile;
            match page {
                Some("content")
                    if p.has_feature::<Desktop>(|f| f.catalog_weights || f.stream_presets) =>
                {
                    Tab::Content
                }
                Some("player") => Tab::Player,
                Some("integrations") => Tab::Integrations,
                Some("device") => Tab::Device,
                Some("streaming") => Tab::Streaming,
                Some("manage-profiles")
                    if p.auth.as_ref().is_some_and(|a| a.user.is_master_account())
                        && p.has_feature::<Desktop>(|f| f.profiles > 1) =>
                {
                    Tab::Profiles
                }
                Some("account") => Tab::Account,
                Some("shortcuts") => Tab::Shortcuts,
                Some("help") => Tab::Help,
                Some("interface") => Tab::Interface,
                _ => {
                    drop(model);
                    self.go(Page::Settings(None));
                    return;
                }
            }
        };
        self.settings_tab(tab);
    }

    pub(crate) fn streaming_page(&mut self) {
        self.settings_route(Some("streaming"));
    }

    pub(crate) fn poll_settings(&mut self, tx: &mut Tx) -> bool {
        if let Some((start, next)) = self.settings.trakt {
            if self.core.read().ctx.profile.has_trakt::<Desktop>() {
                self.settings.trakt = None;
                self.core.account(ActionCtx::InstallTraktAddon);
                self.tell("Trakt connected.");
                return true;
            }
            let now = Instant::now();
            if start.elapsed() > Duration::from_secs(180) {
                self.settings.trakt = None;
                self.tell("Trakt sign-in expired.");
                return true;
            }
            if now >= next {
                self.core
                    .account(ActionCtx::PullUserFromAPI { token: None });
                self.settings.trakt = Some((start, now + Duration::from_secs(5)));
            }
            tx.wake_after(
                self.settings
                    .trakt
                    .unwrap()
                    .1
                    .saturating_duration_since(now),
            );
        }
        false
    }
}

impl Ui<'_> {
    fn tabs(&self) -> Vec<(Tab, &'static str, &'static str)> {
        let profile = &self.m.ctx.profile;
        let mut tabs = vec![(Tab::Interface, "grid", "Preferences")];
        if profile.has_feature::<Desktop>(|f| {
            f.stream_presets || (f.catalog_weights && super::addons::can_manage(profile))
        }) {
            tabs.push((Tab::Content, "list", "Preferences"));
        }
        tabs.extend([
            (Tab::Player, "movies-outline", "Preferences"),
            (Tab::Integrations, "link", "Preferences"),
            (Tab::Device, "channels-outline", "This device"),
            (Tab::Streaming, "network", "This device"),
        ]);
        if profile
            .auth
            .as_ref()
            .is_some_and(|a| a.user.is_master_account())
            && profile.has_feature::<Desktop>(|f| f.profiles > 1)
        {
            tabs.push((Tab::Profiles, "person-outline-edit", "Account"));
        }
        tabs.extend([
            (Tab::Account, "account", "Account"),
            (Tab::Shortcuts, "keyboard", "Help"),
            (Tab::Help, "help", "Help"),
        ]);
        tabs
    }

    pub(super) fn settings(&self, requested: Option<Tab>) -> El {
        let u = self.u;
        let tab = requested.unwrap_or_default();
        let profile = &self.m.ctx.profile;
        let name = profile
            .auth
            .as_ref()
            .map(|a| a.user.get_profile_name().unwrap_or(&a.user.email).as_str())
            .unwrap_or(self.tr("Guest"));
        let query = self.s.settings.search.text.trim().to_lowercase();
        let tabs = self.tabs();
        let search = row()
            .h(3.25 * u)
            .w_full()
            .center_y()
            .radius(3. * u)
            .px(u)
            .gap(0.75 * u)
            .fill(self.c.surface)
            .child(self.icon("search", 1.25, self.c.muted))
            .child(
                text_input(&self.s.settings.search, TextStyle::new(0.95 * u, 400.))
                    .key("settings-search")
                    .single_line()
                    .role("searchbox")
                    .label(self.tr("Search settings"))
                    .placeholder(self.tr("Search settings"), self.c.muted)
                    .grow(1.)
                    .h_full()
                    .align_y(Align::Center)
                    .color(self.c.fg)
                    .on_edit(|s: &mut State| &mut s.settings.search),
            );
        let account = button(self.tr("Account"))
            .key("settings-account")
            .w_full()
            .padding(0.5 * u)
            .gap(0.75 * u)
            .radius(3.5 * u)
            .hover(self.c.surface)
            .child(self.avatar(2.5))
            .child(
                col()
                    .w(0.)
                    .grow(1.)
                    .gap(0.2 * u)
                    .child(self.txt(name, 1., 600.).truncate())
                    .child(
                        self.label(
                            if profile.auth.is_none() {
                                "Log in or Sign up"
                            } else {
                                "Account"
                            },
                            0.8,
                            500.,
                        )
                        .color(self.c.muted),
                    ),
            )
            .child(self.icon("chevron-forward", 1.25, self.c.muted))
            .on_press(|s: &mut State| s.settings_tab(Tab::Account));
        let narrow = self.layout_width() <= 1000.;
        if narrow && requested.is_none() {
            return self.settings_hub(account, search, &query, &tabs);
        }
        let mut menu = col()
            .key("settings-menu")
            .w(19. * u)
            .h_full()
            .pl(1.5 * u)
            .pr(u)
            .pt(u)
            .pb(2. * u)
            .scroll(ScrollSpec::default())
            .child(account)
            .child(el().h(u))
            .child(search);
        let mut group = "";
        for &(page, icon, section) in &tabs {
            if page == Tab::Account {
                continue;
            }
            if group != section {
                menu = menu.child(
                    row()
                        .center_y()
                        .w_full()
                        .h(2. * u)
                        .mt(1.5 * u)
                        .px(1.25 * u)
                        .child(
                            self.txt(self.tr(section).to_uppercase(), 0.8125, 600.)
                                .color(self.c.muted),
                        ),
                );
                group = section;
            }
            let active = page == tab && query.is_empty();
            let color = if active { self.c.fg } else { self.c.muted };
            let mut entry = button(self.tr(page.name()))
                .key(format!("settings-{}", format!("{page:?}").to_lowercase()))
                .w_full()
                .h(3.1 * u)
                .mt(0.15 * u)
                .px(1.25 * u)
                .gap(u)
                .radius(3.1 * u)
                .hover(self.c.surface)
                .child(self.icon(icon, 1.35, color))
                .child(
                    self.label(page.name(), 1.05, if active { 600. } else { 500. })
                        .color(color)
                        .truncate()
                        .grow(1.),
                )
                .on_press(move |s: &mut State| s.settings_tab(page));
            if active {
                entry = entry.fill(self.c.surface);
            }
            menu = menu.child(entry);
        }
        let mut pane = scroll(format!("settings-pane-{tab:?}"))
            .pt(if narrow { 0.5 * u } else { u })
            .px(if narrow { 2. * u } else { 3. * u })
            .pb(5. * u);
        let mut body = col().w_full().max_w(46. * u).gap(2. * u);
        if narrow {
            body = body.self_center().child(
                row().w_full().center_y().mb(-2. * u).child(
                    button(self.tr("Settings"))
                        .key("settings-back")
                        .h(3. * u)
                        .ml(-0.5 * u)
                        .px(0.5 * u)
                        .gap(0.5 * u)
                        .radius(u)
                        .hover(self.c.surface)
                        .child(self.icon("chevron-back", 1.25, self.c.fg))
                        .child(self.label("Settings", 1., 500.))
                        .on_press(|s: &mut State| {
                            if matches!(s.history.last(), Some(Page::Settings(None))) {
                                s.back();
                            } else {
                                s.show(Page::Settings(None));
                            }
                        }),
                ),
            );
        }
        if !query.is_empty() {
            let mut any = false;
            for &(page, icon, _) in &tabs {
                if !self.settings_match(page, &query) {
                    continue;
                }
                any = true;
                body = body.child(
                    button(page.name())
                        .w_full()
                        .h(4.5 * u)
                        .px(1.25 * u)
                        .gap(u)
                        .radius(u)
                        .fill(self.c.surface)
                        .hover(self.c.hover)
                        .child(self.icon(icon, 1.5, self.c.muted))
                        .child(self.label(page.name(), 1.1, 500.).grow(1.))
                        .child(self.icon("chevron-forward", 1.25, self.c.muted))
                        .on_press(move |s: &mut State| s.settings_tab(page)),
                );
            }
            if !any {
                body = body.child(
                    self.label("No results found", 1.1, 500.)
                        .color(self.c.muted),
                );
            }
        } else {
            let mut heading = col().w_full().min_h(4. * u).gap(0.35 * u).child(
                self.label(tab.name(), 1.8, 500.)
                    .wrap()
                    .min_h(1.8 * 1.3 * u)
                    .align_y(Align::Center),
            );
            if matches!(tab, Tab::Interface | Tab::Player) {
                heading = heading.child(
                    self.label("Saved on this device", 0.95, 400.)
                        .min_h(0.95 * 1.4 * u)
                        .align_y(Align::Center)
                        .color(self.c.muted),
                );
            }
            body = body.child(heading);
            body = body.child(match tab {
                Tab::Interface => self.interface_settings(),
                Tab::Player => self.playback_settings(),
                Tab::Device => self.device_settings(),
                Tab::Streaming => self.streaming_settings(),
                Tab::Account => self.account_settings(),
                Tab::Integrations => self.integrations(),
                Tab::Content => self.content_settings(),
                Tab::Profiles => self.profiles_settings(),
                Tab::Shortcuts => self.shortcuts(),
                Tab::Help => self.help_settings(),
            });
        }
        pane = pane.child(body);
        let mut layout = row().w_full().h_full();
        if !narrow {
            layout = layout.child(menu);
        }
        layout.child(col().w(0.).grow(1.).h_full().child(pane))
    }

    fn settings_hub(
        &self,
        account: El,
        search: El,
        query: &str,
        tabs: &[(Tab, &'static str, &str)],
    ) -> El {
        let u = self.u;
        let mut hub = col()
            .w_full()
            .max_w(46. * u)
            .self_center()
            .child(
                account
                    .h(4.25 * u)
                    .px(u)
                    .fill(self.c.surface)
                    .radius(1.25 * u),
            )
            .child(el().h(u))
            .child(search);
        let mut last = "";
        let mut card = None;
        for &(page, icon, section) in tabs {
            if page == Tab::Account {
                continue;
            }
            if !self.settings_match(page, query) {
                continue;
            }
            if section != last {
                if let Some(group) = card.take() {
                    hub = hub.child(group);
                }
                hub = hub.child(
                    row()
                        .center_y()
                        .w_full()
                        .h(2. * u)
                        .mt(1.5 * u)
                        .mb(0.35 * u)
                        .px(0.25 * u)
                        .child(
                            self.txt(self.tr(section).to_uppercase(), 0.8125, 600.)
                                .color(self.c.muted),
                        ),
                );
                last = section;
            }
            let mut content = col()
                .grow(1.)
                .min_w(0.)
                .gap(0.2 * u)
                .child(self.label(page.name(), 1., 500.).truncate());
            if let Some(summary) = self.settings_summary(page) {
                content = content.child(
                    self.label(&summary, 0.85, 400.)
                        .truncate()
                        .color(self.c.muted),
                );
            }
            let item = button(self.tr(page.name()))
                .key(format!("settings-{}", format!("{page:?}").to_lowercase()))
                .w_full()
                .min_h(4.25 * u)
                .gap(0.9 * u)
                .py(0.6 * u)
                .px(u)
                .hover(self.c.hover)
                .child(self.icon(icon, 1.6, self.c.fg))
                .child(content)
                .child(self.icon("chevron-forward", 1.2, self.c.muted))
                .on_press(move |s: &mut State| s.settings_tab(page));
            let group = match card.take() {
                None => col()
                    .w_full()
                    .fill(self.c.surface)
                    .radius(1.25 * u)
                    .clip_soft(1.25 * u),
                Some(group) => group.child(el().h(1.).mb(-1.).mx(u).fill(self.c.surface)),
            };
            card = Some(group.child(item));
        }
        if let Some(group) = card {
            hub = hub.child(group);
        } else {
            hub = hub.child(
                self.label("No results found", 1.1, 500.)
                    .mt(u)
                    .color(self.c.muted),
            );
        }
        scroll("settings-hub")
            .pt(u)
            .px(2. * u)
            .pb(4. * u)
            .child(hub)
    }

    fn settings_match(&self, tab: Tab, query: &str) -> bool {
        query.is_empty()
            || [self.tr(tab.name()), tab.name(), tab.tags()]
                .iter()
                .any(|s| s.to_lowercase().contains(query))
    }

    fn settings_summary(&self, tab: Tab) -> Option<String> {
        let profile = &self.m.ctx.profile;
        let prefs = &profile.settings;
        Some(match tab {
            Tab::Interface => locale(&prefs.interface_language)?.name.clone(),
            Tab::Content => "Organize content".into(),
            Tab::Player => {
                let lang = prefs
                    .subtitles_language
                    .as_ref()
                    .and_then(|s| super::languages::LANGUAGES.get(s))
                    .map_or_else(|| self.tr("None"), String::as_str);
                format!("{}: {lang}", self.tr("Subtitles"))
            }
            Tab::Integrations => if profile.has_trakt::<Desktop>() {
                "Trakt connected"
            } else {
                "Trakt, calendar"
            }
            .to_string(),
            Tab::Device => if prefs.hardware_decoding {
                "Hardware decoding on"
            } else {
                "Hardware decoding off"
            }
            .to_string(),
            Tab::Streaming => match self.m.server.settings {
                stremio_core::models::common::Loadable::Ready(_) => "Server online",
                stremio_core::models::common::Loadable::Err(_) => "Server offline",
                _ => return None,
            }
            .to_string(),
            Tab::Help => "Support, version, legal".into(),
            _ => return None,
        })
    }

    fn groups(&self) -> El {
        col().w_full().gap(2. * self.u)
    }

    fn group(&self, title: &str, content: El) -> El {
        let mut group = col().w_full().gap(0.65 * self.u);
        if !title.is_empty() {
            group = group.child(
                row()
                    .min_h(2. * self.u)
                    .center_y()
                    .child(self.label(title, 1.05, 600.).wrap()),
            );
        }
        group.child(content.w_full().radius(1.25 * self.u).fill(self.c.surface))
    }

    fn setting_divider(&self) -> El {
        el().h(1.).mb(-1.).mx(1.25 * self.u).fill(self.c.surface)
    }

    fn setting(&self, label: &str, control: El) -> El {
        row()
            .w_full()
            .min_h(4.25 * self.u)
            .px(1.25 * self.u)
            .py(0.75 * self.u)
            .center_y()
            .gap(self.u)
            .child(self.label(label, 1., 500.).wrap().w(0.).grow(1.))
            .child(control)
    }

    fn switch(
        &self,
        key: &str,
        label: &str,
        on: bool,
        change: impl Fn(&mut State) + 'static,
    ) -> El {
        let u = self.u;
        self.setting(
            label,
            button(self.tr(label))
                .role("switch")
                .checked(on)
                .key(key.to_owned())
                .size(3.25 * u, 1.75 * u)
                .radius(2. * u)
                .fill(if on { self.c.green } else { self.c.surface })
                .hover(if on { self.c.green } else { self.c.hover })
                .child(
                    el().absolute(if on { 1.775 * u } else { 0.275 * u }, 0.275 * u)
                        .size(1.2 * u, 1.2 * u)
                        .radius(u)
                        .fill(self.c.fg),
                )
                .on_press(change),
        )
    }

    fn toggle(&self, key: &str, label: &str, field: fn(&mut Settings) -> &mut bool) -> El {
        let value = *field(&mut self.m.ctx.profile.settings.clone());
        self.switch(key, label, value, move |s| {
            s.update_settings(|v| *field(v) = !value)
        })
    }

    fn options<T: PartialEq + Clone + 'static>(
        &self,
        key: &str,
        label: &str,
        current: T,
        values: Vec<(T, String)>,
        set: fn(&mut Settings, T),
    ) -> El {
        let name = values
            .iter()
            .find(|(v, _)| *v == current)
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| "Default".into());
        let items = values
            .into_iter()
            .map(|(v, label)| {
                let active = v == current;
                Choice::new(label, move |s| {
                    s.update_settings(|prefs| set(prefs, v.clone()))
                })
                .checked(active)
            })
            .collect();
        self.setting(label, self.dropdown(key, self.tr(&name), items))
    }

    fn zoom_slider(&self, scale: u8) -> El {
        let u = self.u;
        let active = self
            .s
            .settings
            .preview_zoom
            .unwrap_or_else(|| ZOOM.iter().position(|&n| n == scale).unwrap_or(1));
        let step = 3.8 * u;
        let track = el()
            .absolute(1.05 * u, 1.5 * u)
            .size(16.9 * u, 1.7 * u)
            .radius(u)
            .fill(self.c.surface)
            .child(
                el().size(1.7 * u + step * active as f32, 1.7 * u)
                    .radius(u)
                    .fill(self.c.accent),
            );
        let mut zoom = row()
            .key("interface-zoom")
            .size(19. * u, 3.2 * u)
            .child(track);
        for (i, n) in ZOOM.into_iter().enumerate() {
            let selected = i == active;
            let size = if selected { 1.2 * u } else { 0.3 * u };
            zoom = zoom.child(
                button(format!("{n}%"))
                    .key(format!("zoom-{n}"))
                    .size(step, 3.2 * u)
                    .radius(0.75 * u)
                    .child(
                        self.txt(format!("{n}%"), 0.8, if selected { 600. } else { 500. })
                            .absolute(0., 0.)
                            .align(Align::Center)
                            .w_full()
                            .color(if selected { self.c.fg } else { self.c.muted }),
                    )
                    .child(
                        el().absolute((step - size) / 2., 2.35 * u - size / 2.)
                            .size(size, size)
                            .radius(u)
                            .fill(if selected { self.c.fg } else { self.c.faint }),
                    )
                    .on_drag(move |s: &mut State, d, _| {
                        let index = (i as f32 + d.x / d.w)
                            .floor()
                            .clamp(0., (ZOOM.len() - 1) as f32)
                            as usize;
                        if d.cancelled() {
                            s.settings.preview_zoom = None;
                        } else if d.phase == rune::Phase::Up {
                            s.set_zoom(index);
                        } else {
                            s.settings.preview_zoom = Some(index);
                        }
                    })
                    .on_press(move |s: &mut State| s.set_zoom(i)),
            );
        }
        zoom
    }

    fn interface_settings(&self) -> El {
        let p = &self.m.ctx.profile;
        let prefs = &p.settings;
        let locales = super::languages::LOCALES
            .iter()
            .map(|l| (l.code.clone(), l.name.clone()))
            .collect();
        let code = locale(&prefs.interface_language)
            .map(|l| l.code.clone())
            .unwrap_or_else(|| "en-US".into());
        let mut language = col().child(self.options(
            "interface-language",
            "UI Language",
            code,
            locales,
            |p, v| p.interface_language = v,
        ));
        if p.has_premium::<Desktop>() {
            let themes = ["Blueberry", "Lime", "Night", "Ocean", "Paper", "Vulcano"]
                .into_iter()
                .map(|name| (name.to_lowercase(), name.to_owned()))
                .collect();
            language = language.child(
                self.options(
                    "theme",
                    "Theme",
                    prefs
                        .interface_theme
                        .clone()
                        .unwrap_or_else(|| "blueberry".into()),
                    themes,
                    |p, v| p.interface_theme = Some(v),
                ),
            );
        }
        let zoom = self.zoom_slider(prefs.interface_scale);
        language = language.child(self.setting("Interface zoom", zoom));
        let mut groups = self
            .groups()
            .child(self.group("Language and display", language));
        if p.has_premium::<Desktop>() {
            groups = groups.child(self.group("Navigation Style", self.navigation_styles()));
        }
        groups
            .child(self.spotlight_settings())
            .child(
                self.group(
                    "Behavior",
                    col()
                        .child(
                            self.toggle("hide-spoilers", "Hide spoilers", |p| &mut p.hide_spoilers),
                        )
                        .child(
                            self.toggle("gamepad", "Gamepad support", |p| &mut p.gamepad_support),
                        )
                        .child(
                            self.setting(
                                "Search history",
                                self.pill("Clear").key("clear-history").on_press(
                                    |s: &mut State| {
                                        s.core.account(ActionCtx::ClearSearchHistory);
                                        s.tell("Search history cleared");
                                    },
                                ),
                            ),
                        ),
                ),
            )
            .child(
                self.group(
                    "Addons",
                    col().child(
                        self.setting(
                            "Installed addons",
                            self.pill("Manage addons")
                                .on_press(|s: &mut State| s.go(Page::Addons)),
                        ),
                    ),
                ),
            )
    }
}

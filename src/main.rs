//! Stremio for Linux, using Rune for native layout, input and GPU composition.
#![forbid(unsafe_code)]

mod account;
mod artwork;
mod board;
mod casting;
mod device;
mod discord;
mod display;
mod engine;
mod gamepad;
mod links;
mod media;
mod navigation;
mod playback;
mod relay;
mod startup;
mod tray;
mod ui;

use artwork::Artwork;
use engine::Engine;
use navigation::Page;
use rune::{App, AppSpec, Key, KeyEvent, TextEdit, Tx};
use std::time::{Duration, Instant};
use stremio_core::runtime::{RuntimeEvent, msg::Event};
use ui::Menu;

struct State {
    core: Engine,
    tray: Option<tray::DesktopTray>,
    confirm_quit: bool,
    focus_sync: account::FocusSync,
    board: board::Board,
    wake: rune::Waker,
    playing: Option<playback::Playing>,
    choosing_stream: Option<playback::EpisodeChoice>,
    media: Option<media::Session>,
    device: device::Device,
    display: display::Display,
    controller: gamepad::Controller,
    ephemeral: bool,
    retiring: Vec<std::thread::JoinHandle<()>>,
    playlist: Option<url::Url>,
    awake: bool,
    torrent_pending: bool,
    fullscreen: std::cell::Cell<bool>,
    account: account::Account,
    session: account::Session,
    addons: ui::addons::Addons,
    service: ui::service::Service,
    settings: ui::settings::Preferences,
    art: Artwork,
    page: Page,
    history: Vec<Page>,
    forward: Vec<Page>,
    search: TextEdit,
    suggestions: ui::search::Suggestions,
    index: Option<engine::Index>,
    input: TextEdit,
    menu: Option<Menu>,
    selected: usize,
    season: Option<u32>,
    description_expanded: bool,
    episode_picker: ui::EpisodePicker,
    source: Option<url::Url>,
    toast: Option<(String, Instant)>,
}

impl State {
    #[cfg(test)]
    fn new(core: Engine, wake: rune::Waker, ephemeral: bool) -> Self {
        Self::with_display(core, wake, ephemeral, display::Display::default())
    }

    fn with_display(
        core: Engine,
        wake: rune::Waker,
        ephemeral: bool,
        display: display::Display,
    ) -> Self {
        let art = Artwork::for_profile(wake.clone(), ephemeral, &core.read().ctx.profile);
        let service = ui::service::Service::new(&core.read().ctx.profile);
        let session = account::Session::restore(&core.read().ctx.profile);
        let device = device::Device::new(&core.read().ctx.profile);
        let mut state = Self {
            device,
            display,
            core,
            tray: None,
            confirm_quit: false,
            session,
            board: Default::default(),
            wake: wake.clone(),
            playing: None,
            choosing_stream: None,
            media: None,
            controller: Default::default(),
            ephemeral,
            retiring: Vec::new(),
            playlist: None,
            awake: false,
            torrent_pending: false,
            fullscreen: Default::default(),
            service,
            settings: Default::default(),
            addons: Default::default(),
            account: Default::default(),
            art,
            focus_sync: Default::default(),
            page: Page::Board,
            history: Vec::new(),
            forward: Vec::new(),
            index: None,
            suggestions: Default::default(),
            search: TextEdit::new(""),
            input: TextEdit::new(""),
            menu: None,
            selected: 0,
            season: None,
            description_expanded: false,
            episode_picker: Default::default(),
            source: None,
            toast: None,
        };
        state.core.listen(wake);
        if state.session.locked {
            state.show(Page::Profiles);
        } else {
            state.home();
        }
        state.core.sync();
        state.auto_service();
        if !rune::is_headless() && !cfg!(test) {
            state.open_args(rune::LaunchArgs::new(
                std::env::args_os().skip(1).collect(),
                std::env::current_dir().ok(),
            ));
        }
        state
    }

    fn tell(&mut self, message: impl Into<String>) {
        self.toast = Some((message.into(), Instant::now() + Duration::from_secs(5)));
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::UserAuthenticated { .. }
            | Event::ProfileSwitched { .. }
            | Event::UserLoggedOut { .. } => self.account_changed(),
            Event::AccountImported {
                imported, skipped, ..
            } => self.import_result(Ok(format!(
                "Imported {} library items and {} addons. Skipped {} library items and {} addons.",
                imported.library_items, imported.addons, skipped.library_items, skipped.addons,
            ))),
            Event::DownloadAdded { .. } => self.tell("Download started"),
            Event::LibraryItemAdded { .. } => self.tell("Added to library"),
            Event::LibraryItemRemoved { .. } => self.tell("Removed from library"),
            Event::AddonInstalled { .. } => self.tell("Addon installed"),
            Event::AddonUpgraded { .. } => self.tell("Addon updated"),
            Event::AddonUninstalled { .. } => self.tell("Addon uninstalled"),
            Event::Error { error, source } => {
                if matches!(*source, Event::AccountImportFailed) {
                    self.import_result(Err(engine::message(&error)));
                    return;
                }
                if matches!(*source, Event::ProfileSwitched { .. }) {
                    self.account.waiting = false;
                    self.account.error = Some(engine::message(&error));
                    return;
                }
                if matches!(*source, Event::UserAuthenticated { .. }) {
                    self.account.waiting = false;
                    self.account.error = Some(engine::message(&error));
                    return;
                }
                if !matches!(
                    *source,
                    Event::RemoteConfigPushedToStorage | Event::NotificationsPushedToStorage { .. }
                ) {
                    self.tell(engine::message(&error));
                }
            }
            _ => {}
        }
    }

    fn poll(&mut self, _: f64, tx: &mut Tx) -> bool {
        self.save_playlist(tx);
        let mut changed = self.art.poll();
        while let Some(update) = self.core.next() {
            changed = true;
            if let RuntimeEvent::CoreEvent(event) = update {
                self.event(event);
            }
        }
        changed |= self.check_link(tx);
        changed |= self.poll_provider();
        changed |= self.poll_service(tx);
        changed |= self.poll_settings(tx);
        changed |= self.poll_device();
        changed |= self.poll_player(tx);
        changed |= self.poll_media(tx);
        changed |= self.poll_controller(tx);
        changed |= self.board_poll(tx);
        changed |= self.poll_search(tx);
        changed |= self.poll_torrent();
        changed |= self.session_poll(tx);
        self.poll_focus_sync(tx);
        self.sync_tray();
        if let Some((_, until)) = &self.toast {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.toast = None;
                changed = true;
            } else {
                tx.wake_after(remaining);
            }
        }
        changed
    }

    fn key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        if e.is_command('q') {
            tx.quit();
            return true;
        }
        if self.confirm_quit {
            if matches!(e.key, Key::Escape | Key::BrowserBack) {
                self.confirm_quit = false;
                return true;
            }
            return false;
        }
        if self.show_welcome(&self.core.read().ctx.profile) {
            if matches!(e.key, Key::Escape | Key::BrowserBack) {
                self.dismiss_welcome();
                return true;
            }
            return false;
        }
        if e.is_command('g') && !self.session.locked && !self.account.waiting {
            if self.menu.is_some() {
                self.menu = None;
            } else {
                self.popup("gamepad");
            }
            return true;
        }
        if self.playing.is_some() {
            if self.player_key(e, tx) {
                return true;
            }
            if !matches!(
                e.key,
                Key::Escape | Key::BrowserBack | Key::Function(11) | Key::Left | Key::Backspace
            ) && !e.is_command('o')
            {
                return false;
            }
        }
        if self.session.locked || self.account.waiting {
            if matches!(e.key, Key::Escape | Key::BrowserBack) {
                self.back();
                return true;
            }
            return false;
        }
        if self.playing.is_none() && self.menu.is_none() && !tx.text_focused() {
            if matches!(e.key, Key::BrowserForward)
                || e.key == Key::Right && e.mods.alt
                || e.key == Key::Backspace && e.mods.cmd
            {
                self.forward();
                return true;
            }
            if e.is_command('/') {
                self.settings_route(Some("shortcuts"));
                return true;
            }
            if let Key::Command(key @ ('+' | '=' | '-' | '0')) = e.key {
                self.zoom(key);
                return true;
            }
            if let Key::Text(key) = &e.key
                && e.mods.is_empty()
                && !matches!(self.page, Page::Login | Page::Profiles)
            {
                let target = match key.as_str() {
                    "0" => {
                        self.go(Page::Search(String::new()));
                        tx.focus("search", true);
                        return true;
                    }
                    "1" => Some(Page::Board),
                    "2" => Some(Page::Discover),
                    "3" => Some(Page::Library),
                    "4" => Some(Page::Calendar),
                    "5" => Some(Page::Addons),
                    "6" => Some(Page::Settings(None)),
                    "f" | "F" => {
                        tx.toggle_full_screen();
                        return true;
                    }
                    _ => None,
                };
                if let Some(target) = target {
                    self.go(target);
                    return true;
                }
            }
        }
        if e.is_command('o') {
            self.pick_video(tx);
            return true;
        }
        if e.is_command('f') && self.page == Page::Addons {
            tx.focus("addons-search", true);
        } else if e.is_command('f') || e.is_command('k') {
            if matches!(self.page, Page::Details { .. } | Page::Addons)
                || (!matches!(self.page, Page::Search(_))
                    && ui::floating(&self.core.read().ctx.profile))
            {
                self.go(Page::Search(String::new()));
            }
            tx.focus("search", true);
        } else if e.is_command('r') || e.key == Key::Function(5) {
            self.refresh();
        } else if e.key == Key::Function(11) {
            tx.toggle_full_screen();
        } else if matches!(e.key, Key::Escape | Key::BrowserBack)
            || e.key == Key::Left && e.mods.alt
            || e.key == Key::Backspace && !tx.text_focused()
        {
            self.back();
        } else {
            return false;
        }
        true
    }
}

fn main() -> anyhow::Result<()> {
    // Rune's fast exit skips State::drop and the storage drain after run().
    rune::orderly_exit();
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg == "--verify-account")
    {
        anyhow::ensure!(
            std::env::args_os().skip(1).eq(["--verify-account"]),
            "Run --verify-account on its own."
        );
        return engine::check::run();
    }
    // Tooling uses an isolated guest store even if the desktop has a signed-in profile.
    let temporary = std::env::args_os().skip(1).any(|arg| arg == "--temporary");
    let ephemeral = rune::is_headless() || temporary;
    rune::url_schemes(["stremio", "https", "http", "magnet"]);
    if !ephemeral && !rune::single_instance("org.stremio.Rune") {
        return Ok(());
    }
    let engine = match Engine::start(ephemeral) {
        Ok(engine) => engine,
        Err(error) if !ephemeral => {
            startup::recover(&error);
            engine::finish();
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let title = if temporary {
        "Stremio Rune · Temporary session"
    } else {
        "Stremio Rune"
    };
    let spec = AppSpec {
        min_size: Some((720., 480.)),
        fonts: &[include_bytes!("../assets/PlusJakartaSans.ttf")],
        families: ("Plus Jakarta Sans", "ui-monospace"),
        poll: Some(State::poll),
        on_key: Some(State::key),
        ..AppSpec::without_init(title, (1440., 900.), ui::view)
    };
    let mut app = App::new(spec);
    let handle = app.handle();
    let wake: rune::Waker = std::sync::Arc::new(move || handle.wake());
    let display = display::Display::detect(wake.clone());
    if !rune::is_headless() {
        app = app
            .wide_color(display.wide_color())
            .compositor(display.clone());
    }
    let app = app
        .media_keys()
        .app_id("org.stremio.Rune")
        .on_window_event(|s, event, tx| s.session_input(event, tx) || s.player_input(event, tx))
        .on_focus(|s, focused, _| s.window_focus(focused))
        .on_close_request(State::close_request)
        .on_visibility(|s, visible, _| {
            if visible {
                s.window_shown();
            } else {
                s.remember_activity();
            }
            if !visible
                && s.core.read().ctx.profile.settings.pause_on_minimize
                && let Some(p) = &s.playing
            {
                let _ = p.player.set_paused(true);
            }
        })
        .on_open_args(|s, launch, _| {
            s.reveal_window();
            s.open_args(launch);
        })
        .on_open_files(|s, files, tx| {
            s.reveal_window();
            s.open_files(files, tx)
        })
        .on_open_url(|s, url, _| {
            s.reveal_window();
            s.open_link(url);
        });
    let handle = app.handle();
    app.init(move || {
        let tray = (!ephemeral)
            .then(|| tray::DesktopTray::attach(handle.clone()))
            .flatten();
        let mut s = State::with_display(engine, wake, ephemeral, display);
        s.tray = tray;
        s.sync_tray();
        s
    })
    .run();
    engine::finish();
    Ok(())
}

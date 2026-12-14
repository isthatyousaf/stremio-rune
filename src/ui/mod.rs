pub(crate) mod addons;
mod auth;
mod board;
mod browse;
mod casting;
mod details;
pub(crate) use details::EpisodePicker;
mod floating;
pub(crate) use floating::floating;
mod languages;
mod meta;
mod player;
pub(crate) mod search;
pub(crate) mod service;
pub(crate) mod settings;
mod shell;
mod spotlight;
mod welcome;

use crate::{Page, State, engine::Models};
use rune::{
    Align, Color, Cursor, Cx, El, ScrollSpec, Side, SurfaceFit, TextStyle, Tx, col, el, row, text,
};
use std::rc::Rc;

pub(super) struct Menu {
    anchor: String,
    items: Vec<Choice>,
}

const POPOVERS: rune::OverlayTarget = rune::OverlayTarget::new("popovers");

type Handler = Rc<dyn Fn(&mut State, &mut Tx)>;

#[derive(Clone)]
pub(super) struct Choice {
    label: String,
    selected: bool,
    action: Handler,
}

impl Choice {
    fn with_tx(label: impl Into<String>, action: impl Fn(&mut State, &mut Tx) + 'static) -> Self {
        Self {
            label: label.into(),
            selected: false,
            action: Rc::new(action),
        }
    }
    fn new(label: impl Into<String>, action: impl Fn(&mut State) + 'static) -> Self {
        Self {
            label: label.into(),
            selected: false,
            action: Rc::new(move |s, _| action(s)),
        }
    }

    fn checked(mut self, checked: bool) -> Self {
        self.selected = checked;
        self
    }
}

impl State {
    pub(crate) fn popup(&mut self, anchor: &str) {
        self.menu = Some(Menu {
            anchor: anchor.to_owned(),
            items: vec![],
        });
    }

    pub(crate) fn choices(&mut self, anchor: impl Into<String>, items: Vec<Choice>) {
        if !items.is_empty() {
            self.menu = Some(Menu {
                anchor: anchor.into(),
                items,
            });
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Color,
    gradient: Color,
    fg: Color,
    muted: Color,
    faint: Color,
    surface: Color,
    hover: Color,
    popup: Color,
    overlay: Color,
    accent: Color,
    green: Color,
    danger: Color,
}

fn palette(theme: Option<&str>) -> Palette {
    let (a, b, ink, modal, accent) = match theme {
        Some("lime") => (0x020302, 0x101200, 0xf9f9f9, 0x151713, 0xd1f600),
        Some("night") => (0x0c0b11, 0x1d1b25, 0xf9f9f9, 0x100f16, 0x7b5bf5),
        Some("ocean") => (0x040e1c, 0x1e324b, 0xf9f9f9, 0x08101d, 0x5b7ff5),
        Some("paper") => (0xbdbdbd, 0xf7f4f4, 0x161616, 0xe8e8e8, 0x7b5bf5),
        Some("vulcano") => (0x080302, 0x200808, 0xf9f9f9, 0x1d0908, 0xbb3d24),
        _ => (0x0c0b11, 0x1a173e, 0xffffff, 0x0f0d20, 0x7b5bf5),
    };
    let ink = Color::srgb(ink);
    Palette {
        bg: Color::srgb(a),
        gradient: Color::srgb(b),
        fg: ink.alpha(0.9),
        muted: ink.alpha(0.57),
        faint: ink.alpha(0.35),
        surface: ink.alpha(0.05),
        hover: ink.alpha(0.11),
        popup: Color::srgb(modal),
        overlay: match theme {
            Some("paper") => Color::srgb(0xffffff).alpha(0.48),
            Some("lime" | "night" | "ocean" | "vulcano") => Color::srgb(0).alpha(0.45),
            _ => Color::srgb(0x080817).alpha(0.65),
        },
        accent: Color::srgb(accent),
        green: Color::srgb(0x22b365),
        danger: Color::srgb(0xf16b80),
    }
}

struct Ui<'a> {
    s: &'a State,
    m: &'a Models,
    c: Palette,
    u: f32,
    w: f32,
    h: f32,
    fullscreen: bool,
    offline: bool,
}

pub(super) fn view(s: &State, cx: &mut Cx<State>) -> El {
    let m = s.core.read();
    let (w, h) = cx.window_size();
    let scale = (m.ctx.profile.settings.interface_scale as f32 / 100.).clamp(0.75, 1.75);
    let unit = match (w / scale) as u32 {
        0..=1600 => 14.,
        1601..=2200 => 15.,
        2201..=2800 => 16.,
        _ => 18.,
    };
    let ui = Ui {
        s,
        m: &m,
        c: palette(if s.playing.is_some() {
            None
        } else {
            m.ctx.profile.settings.interface_theme.as_deref()
        }),
        u: (unit * scale).min((w / 52.).max(unit)),
        w,
        h,
        fullscreen: cx.is_full_screen(),
        offline: !cx.network_status().is_online(),
    };
    s.fullscreen.set(ui.fullscreen);
    s.board.reduced.set(cx.is_reduced_motion());
    cx.focus_ring(2., 2., ui.c.fg);
    let mut root = col()
        .key("app")
        .on_drop_files(State::open_files)
        .w_full()
        .h_full()
        .clip_soft(0.);
    // Arrow keys control playback. Menus and drawers have their own focus scopes.
    if s.playing.is_none() {
        root = s.art.background(
            root.directional_focus(),
            [w, h],
            cx.env().scale,
            [ui.c.bg, ui.c.gradient],
        );
    } else {
        root = root.fill(ui.c.bg);
    }
    let body = if let Some(p) = &s.playing {
        ui.player_view(p)
    } else {
        match s.page {
            Page::Search(ref q) if q.is_empty() => ui.hints(),
            Page::Board | Page::Search(_) => ui.board(),
            Page::Login => ui.login_screen(),
            Page::Profiles => ui.profile_picker(),
            Page::Addons => ui.addons(),
            Page::Discover => ui.discover(),
            Page::Library | Page::Continue => ui.library_view(),
            Page::Calendar => ui.calendar_view(),
            Page::Details { .. } => ui.title_view(),
            Page::Downloads => ui.downloads(),
            Page::Settings(tab) => ui.settings(tab),
        }
    };
    root = root.child(
        if s.playing.is_some()
            || matches!(s.page, Page::Login | Page::Profiles | Page::Details { .. })
        {
            body
        } else {
            ui.shell(body)
        },
    );
    if matches!(s.page, Page::Search(_)) && s.playing.is_none() {
        root = root.child(
            el().key("popovers")
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .overlay_target(POPOVERS),
        );
    }
    if s.page == Page::Board && s.playing.is_none() && s.toast.is_none() && ui.show_service_notice()
    {
        root = root.child(ui.service_notice());
    }
    if let Some(menu) = &s.menu {
        root = root.child(ui.menu(menu));
    }
    if let Some((message, _)) = &s.toast {
        root = root.child(
            row()
                .key("notice")
                .absolute(0., h - 6. * ui.u)
                .w_full()
                .h(4. * ui.u)
                .center()
                .child(
                    row()
                        .max_w(w * 0.8)
                        .padding(1.1 * ui.u)
                        .radius(ui.u)
                        .fill(ui.c.popup)
                        .shadow(5., 20., Color::srgb(0).alpha(0.4))
                        .on_press(|s: &mut State| s.toast = None)
                        .child(ui.label(message, 1., 500.).wrap().shrink()),
                ),
        );
    }
    if s.show_welcome(&m.ctx.profile) {
        root = root.child(ui.welcome());
    }
    if s.confirm_quit {
        root = root.child(
            col()
                .key("quit-dialog")
                .role("dialog")
                .w_full()
                .h_full()
                .absolute(0., 0.)
                .center()
                .fill(Color::srgb(0).alpha(0.58))
                .modal(true, |s: &mut State| s.confirm_quit = false)
                .child(
                    col()
                        .w((32. * ui.u).min(w - 3. * ui.u))
                        .padding(2. * ui.u)
                        .radius(1.5 * ui.u)
                        .gap(1.25 * ui.u)
                        .fill(ui.c.popup)
                        .child(ui.label("Quit Stremio Rune?", 1.4, 600.))
                        .child(
                            ui.label(
                                "Your desktop has no system tray available to restore the window.",
                                1.,
                                400.,
                            )
                            .wrap(),
                        )
                        .child(
                            row()
                                .gap(ui.u)
                                .self_end()
                                .child(
                                    ui.pill("Cancel")
                                        .key("cancel-quit")
                                        .on_press(|s: &mut State| s.confirm_quit = false),
                                )
                                .child(
                                    ui.pill("Quit")
                                        .key("confirm-quit")
                                        .fill(ui.c.accent)
                                        .on_press(|_: &mut State, tx: &mut Tx| tx.quit()),
                                ),
                        ),
                ),
        );
    }
    root
}

fn button(label: impl Into<String>) -> El {
    row()
        .role("button")
        .label(label.into())
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .center()
        .press_scale(0.97)
}

fn scroll(key: impl Into<String>) -> El {
    col()
        .key(key.into())
        .w_full()
        .grow(1.)
        .min_h(0.)
        .scroll(ScrollSpec::default())
}

fn capitalized(value: &str) -> String {
    let mut chars = value.chars();
    chars
        .next()
        .map(|ch| format!("{}{}", ch.to_uppercase(), chars.as_str()))
        .unwrap_or_default()
}

impl Ui<'_> {
    // Match the web client's breakpoints in the space available after interface zoom.
    fn interface_zoom(&self) -> f32 {
        (self.m.ctx.profile.settings.interface_scale as f32 / 100.).clamp(0.75, 1.75)
    }

    fn layout_width(&self) -> f32 {
        self.w / self.interface_zoom()
    }

    fn txt(&self, value: impl AsRef<str>, size: f32, weight: f32) -> El {
        text(value.as_ref().to_owned())
            .font(TextStyle::new(self.u * size, weight))
            .color(self.c.fg)
    }

    fn icon(&self, name: &'static str, size: f32, color: Color) -> El {
        let side = size * self.u;
        el().size(side, side)
            .pixels_fit(&self.s.art.asset(name), SurfaceFit::Fit)
            .pixels_tint(color)
    }

    fn image(&self, name: &'static str, size: f32) -> El {
        el().size(size * self.u, size * self.u)
            .pixels_fit(&self.s.art.asset(name), SurfaceFit::Fit)
    }

    fn icon_button(&self, icon: &'static str, label: &str) -> El {
        button(self.tr(label))
            .help(self.tr(label))
            .size(3.5 * self.u, 3.5 * self.u)
            .radius(0.75 * self.u)
            .hover(self.c.surface)
            .child(self.icon(icon, 2., self.c.muted))
    }

    fn pill(&self, label: &str) -> El {
        button(self.tr(label))
            .px(1.6 * self.u)
            .h(3.25 * self.u)
            .radius(2. * self.u)
            .fill(self.c.surface)
            .hover(self.c.hover)
            .child(self.label(label, 1., 500.))
    }

    fn dropdown(&self, anchor: &str, label: &str, choices: Vec<Choice>) -> El {
        let id = anchor.to_owned();
        button(self.tr(label))
            .key(anchor.to_owned())
            .h(3. * self.u)
            .w(15. * self.u)
            .min_w(0.)
            .shrink()
            .px(1.5 * self.u)
            .gap(self.u)
            .radius(2. * self.u)
            .fill(self.c.surface)
            .hover(self.c.hover)
            .child(self.label(label, 1., 400.).truncate().grow(1.))
            .child(self.icon("caret-down", 1., self.c.muted))
            .on_press(move |s: &mut State| s.choices(id.clone(), choices.clone()))
    }

    fn menu(&self, menu: &Menu) -> El {
        if matches!(menu.anchor.as_str(), "account" | "desktop-actions") {
            return self.account_menu();
        }
        if menu.anchor == "discover-sheet" && self.s.page == Page::Discover {
            return self.discover_sheet();
        }
        if menu.anchor.starts_with("discover-filter") && self.s.page == Page::Discover {
            return self.discover_filters(&menu.anchor);
        }
        if menu.anchor == "pending-logout" {
            return self.logout_warning();
        }
        if menu.anchor == "gamepad" {
            return self.gamepad_guide();
        }
        if let Some(p) = self.s.playing.as_ref()
            && let Some(panel) = self.player_menu(p, &menu.anchor)
        {
            return panel;
        }
        self.list_menu(menu, None)
    }

    fn list_menu(&self, menu: &Menu, title: Option<&str>) -> El {
        let u = self.u;
        let mut popup = col()
            .key("menu")
            .role("menu")
            .w(21. * u)
            .max_h((self.h - 3. * u).min(32. * u))
            .anchored_fit(&menu.anchor, Side::Bottom, Align::Start, 0.4 * u)
            .radius(u)
            .fill(self.c.popup)
            .padding(0.5 * u)
            .shadow(8., 32., Color::srgb(0).alpha(0.4))
            .directional_focus()
            .modal(true, |s: &mut State| s.menu = None)
            .scroll(ScrollSpec::default());
        if let Some(label) = title {
            popup = popup.child(self.label(label, 1.15, 600.).px(u).py(0.8 * u));
        }
        for (i, item) in menu.items.iter().enumerate() {
            let action = item.action.clone();
            let mut entry = button(self.tr(&item.label))
                .key(format!("option-{i}"))
                .role("menuitem")
                .checked(item.selected)
                .w_full()
                .h(3.1 * u)
                .radius(0.6 * u)
                .px(u)
                .hover(self.c.hover)
                .child(self.label(&item.label, 1., 500.).truncate().grow(1.))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.menu = None;
                    action(s, tx);
                });
            if item.selected {
                entry = entry.child(self.icon("checkmark", 1.3, self.c.accent));
            }
            popup = popup.child(entry);
        }
        popup
    }

    fn empty(&self, message: &str, asset: &'static str) -> El {
        col()
            .grow(1.)
            .w_full()
            .center()
            .gap(1.6 * self.u)
            .child(self.image(asset, 15.))
            .child(
                self.label(message, 1.25, 500.)
                    .align(Align::Center)
                    .max_w(self.w * 0.6)
                    .wrap()
                    .color(self.c.muted),
            )
    }
}

//! The optional supporter layout moves the primary routes into the top bar.
use super::{Ui, button};
use crate::{Page, State, engine::Desktop};
use rune::{Align, El, Tx, col, el, row};
use stremio_core::types::profile::Profile;

pub(crate) fn floating(profile: &Profile) -> bool {
    profile.settings.appearance.navigation_style == "minimalistic"
        && profile.has_premium::<Desktop>()
}

impl Ui<'_> {
    pub(super) fn floating(&self) -> bool {
        floating(&self.m.ctx.profile)
    }

    pub(super) fn rail_width(&self) -> f32 {
        if self.floating() { 0. } else { 6. * self.u }
    }

    pub(super) fn floating_shell(&self, body: El) -> El {
        let u = self.u;
        let middle = if matches!(self.s.page, Page::Search(_)) {
            self.search()
        } else {
            self.route_pill()
        };
        let top = row()
            .key("floating-topbar")
            .h(self.bar_height())
            .w_full()
            .center_y()
            .px(1.5 * u)
            .child(
                row().w(0.).grow(1.).child(
                    button("Stremio")
                        .key("brand")
                        .size(3.25 * u, 3.25 * u)
                        .child(self.image("stremio_symbol.png", 2.5))
                        .on_press(|s: &mut State| s.home()),
                ),
            )
            .child(middle)
            .child(
                row()
                    .w(0.)
                    .grow(1.)
                    .justify_end()
                    .child(self.floating_actions()),
            );
        let shell = col().key("shell").w_full().h_full();
        if self.has_spotlight() {
            shell.child(body).child(top.absolute(0., 0.))
        } else {
            shell.child(top).child(
                col()
                    .key("shell-body")
                    .min_h(0.)
                    .grow(1.)
                    .w_full()
                    .child(body),
            )
        }
    }

    fn route_pill(&self) -> El {
        let u = self.u;
        let item = |icon: &'static str, label: &str, active: bool| {
            let mut tab = button(self.tr(label))
                .key(format!("nav-{icon}"))
                .help(self.tr(label))
                .size(3.5 * u, 2.75 * u)
                .radius(2. * u)
                .hover(self.c.hover)
                .child(self.icon(icon, 1.5, if active { self.c.fg } else { self.c.muted }));
            if active {
                tab = tab.fill(self.c.accent);
            }
            tab
        };
        let mut tabs = row()
            .key("floating-routes")
            .h(3.25 * u)
            .radius(2. * u)
            .fill(self.c.surface)
            .backdrop_blur(12.)
            .center_y()
            .padding(0.25 * u)
            .gap(0.125 * u);
        for (page, icon) in [
            (Page::Board, "home"),
            (Page::Discover, "discover"),
            (Page::Library, "library"),
            (Page::Calendar, "calendar"),
        ] {
            let active =
                self.s.page == page || self.s.page == Page::Continue && page == Page::Library;
            tabs = tabs.child(
                item(icon, page.label(), active).on_press(move |s: &mut State| s.go(page.clone())),
            );
        }
        tabs.child(el().w(1.).h(1.5 * u).mx(0.25 * u).fill(self.c.faint))
            .child(
                item("search", "Search", false).on_press(|s: &mut State, tx: &mut Tx| {
                    s.go(Page::Search(String::new()));
                    tx.focus("search", true);
                }),
            )
    }

    pub(super) fn floating_actions(&self) -> El {
        let u = self.u;
        let circle = |label: &str| {
            button(self.tr(label))
                .help(self.tr(label))
                .size(3.25 * u, 3.25 * u)
                .radius(2. * u)
                .fill(self.c.surface)
                .backdrop_blur(12.)
                .hover(self.c.hover)
        };
        row()
            .center_y()
            .gap(0.5 * u)
            .child(
                circle("Toggle fullscreen")
                    .key("fullscreen")
                    .child(self.icon(
                        if self.fullscreen {
                            "minimize"
                        } else {
                            "maximize"
                        },
                        1.375,
                        self.c.fg,
                    ))
                    .on_press(|_: &mut State, tx: &mut Tx| tx.toggle_full_screen()),
            )
            .child(
                circle("Account")
                    .key("account")
                    .child(self.avatar(2.25))
                    .on_press(|s: &mut State| s.popup("account")),
            )
    }

    pub(super) fn navigation_styles(&self) -> El {
        let u = self.u;
        let preview = |minimal: bool, label: &str, key: &'static str| {
            let selected = self.floating() == minimal;
            let tiles = || {
                let mut tiles = row().gap(0.4 * u).w_full();
                for _ in 0..5 {
                    tiles = tiles.child(
                        el().w(0.)
                            .grow(1.)
                            .h(3.5 * u)
                            .radius(0.3 * u)
                            .fill(self.c.hover),
                    );
                }
                tiles
            };
            let mut thumb = col()
                .w_full()
                .h(8.5 * u)
                .gap(0.6 * u)
                .padding(0.7 * u)
                .radius(u)
                .fill(self.c.bg)
                .clip_rounded(u);
            let mut top = row()
                .w_full()
                .center_y()
                .justify_between()
                .child(self.image("stremio_symbol.png", 1.));
            let mut route = row()
                .h(u)
                .w(5.5 * u)
                .center()
                .gap(0.4 * u)
                .radius(u)
                .fill(self.c.hover);
            if minimal {
                for icon in ["home", "discover", "library", "calendar", "search"] {
                    route = route.child(self.icon(
                        icon,
                        0.52,
                        if icon == "home" {
                            self.c.accent
                        } else {
                            self.c.fg
                        },
                    ));
                }
            }
            top = top
                .child(route)
                .child(self.image("anonymous.png", 0.9).radius(u).clip_rounded(u));
            let mut area = row().gap(0.6 * u).w_full();
            if !minimal {
                let mut rail = col().gap(0.45 * u).w(u).items_center();
                for icon in ["home", "discover", "library", "calendar", "addons"] {
                    rail = rail.child(self.icon(
                        icon,
                        0.68,
                        if icon == "home" {
                            self.c.accent
                        } else {
                            self.c.muted
                        },
                    ));
                }
                area = area.child(rail);
            }
            area = area.child(
                col()
                    .w(0.)
                    .grow(1.)
                    .gap(0.5 * u)
                    .child(tiles())
                    .child(tiles()),
            );
            thumb = thumb.child(top).child(area);
            button(self.tr(label))
                .key(key)
                .role("radio")
                .checked(selected)
                .w(0.)
                .grow(1.)
                .padding(0.4 * u)
                .radius(1.25 * u)
                .hover(self.c.hover)
                .border(
                    2.,
                    if selected {
                        self.c.accent
                    } else {
                        self.c.surface
                    },
                )
                .child(
                    col()
                        .w_full()
                        .gap(0.5 * u)
                        .items_center()
                        .child(thumb)
                        .child(self.label(label, 1., 500.).align(Align::Center).mb(0.4 * u)),
                )
                .on_press(move |s: &mut State| {
                    s.update_settings(|p| {
                        p.appearance.navigation_style =
                            if minimal { "minimalistic" } else { "standard" }.into()
                    })
                })
        };
        row()
            .role("radiogroup")
            .label(self.tr("Navigation Style"))
            .gap(u)
            .padding(u)
            .child(preview(false, "Standard", "nav-standard"))
            .child(preview(true, "Minimalistic", "nav-minimalistic"))
    }
}

use super::{Ui, button};
use crate::{Page, State, engine::Desktop};
use rune::{Align, Color, El, ScrollSpec, Side, Tx, col, el, row};
use stremio_core::types::profile::Profile;
use url::Url;

fn profile_url(index: Option<i32>, gravatar: Option<&str>) -> Option<Url> {
    if let Some(hash) = gravatar.and_then(crate::account::gravatar_hash) {
        return Url::parse(&format!(
            "https://gravatar.com/avatar/{hash}?s=512&r=g&d=404"
        ))
        .ok();
    }
    let n = index.filter(|i| (0..12).contains(i))?;
    Url::parse(&format!(
        "https://www.stremio.com/images/avatars/avatar-{n}.png"
    ))
    .ok()
}

fn menu_user(p: &Profile) -> &str {
    p.auth.as_ref().map_or("Guest", |a| {
        a.user
            .get_profile_name()
            .filter(|s| !s.is_empty())
            .unwrap_or(&a.user.email)
    })
}

impl Ui<'_> {
    pub(super) fn bar_height(&self) -> f32 {
        self.u * if self.floating() { 5.25 } else { 5.5 }
    }

    pub(super) fn shell(&self, body: El) -> El {
        if self.floating() {
            return self.floating_shell(body);
        }
        let u = self.u;
        let top = row()
            .key("topbar")
            .h(self.bar_height())
            .pr(u)
            .w_full()
            .center_y()
            .justify_between()
            .child(
                button("Board")
                    .key("brand")
                    .size(6. * u, 5.5 * u)
                    .child(self.image("stremio_symbol.png", 2.5).opacity(0.9))
                    .on_press(|s: &mut State| s.home()),
            )
            .child(if self.s.page == Page::Addons {
                el().grow(1.)
            } else {
                self.search()
            })
            .child(self.account());
        let mut rail = col()
            .key("navigation")
            .w(6. * u)
            .h_full()
            .py(u)
            .items_center()
            .gap(u)
            .scroll(ScrollSpec::default());
        let settings_tab = self.h.min(self.w) / self.interface_zoom() > 640.;
        let addons_tab = super::addons::can_manage(&self.m.ctx.profile);
        let count = 4. + f32::from(settings_tab) + f32::from(addons_tab);
        let tab_h =
            ((self.h - self.bar_height() - (count + 1.) * u) / count).clamp(3.5 * u, 4.8 * u);
        for (page, active, inactive) in [
            (Page::Board, "home", "home-outline"),
            (Page::Discover, "discover", "discover-outline"),
            (Page::Library, "library", "library-outline"),
            (Page::Calendar, "calendar", "calendar-outline"),
            (Page::Addons, "addons", "addons-outline"),
            (Page::Settings(None), "settings", "settings-outline"),
        ] {
            let selected = self.s.page == page
                || matches!(
                    (&self.s.page, &page),
                    (Page::Settings(_), Page::Settings(_))
                );
            if page == Page::Addons && !addons_tab {
                continue;
            }
            if matches!(page, Page::Settings(_)) && !settings_tab {
                continue;
            }
            let label = self.tr(page.label());
            let color = if selected {
                self.c.accent
            } else {
                self.c.faint
            };
            let content = col()
                .center()
                .gap(0.5 * u)
                .child(self.icon(if selected { active } else { inactive }, 2.2, color))
                .child(
                    self.txt(label, 0.8, 500.)
                        .color(if selected { color } else { self.c.muted })
                        .align(Align::Center)
                        .group_opacity(0., 1.),
                );
            rail = rail.child(
                button(label)
                    .key(format!("nav-{active}"))
                    .size(4.8 * u, tab_h)
                    .radius(0.75 * u)
                    .hover_group_focus()
                    .hover(self.c.surface)
                    .child(content)
                    .on_press(move |s: &mut State| s.go(page.clone())),
            );
        }
        if self.has_spotlight() {
            let top = top
                .absolute(0., 0.)
                .fill(
                    self.c
                        .bg
                        .alpha(if self.s.board.visible { 0. } else { 0.96 }),
                );
            return col()
                .key("shell")
                .w_full()
                .h_full()
                .child(body)
                .child(top)
                .child(
                    rail.absolute(0., self.bar_height())
                        .h(self.h - self.bar_height()),
                );
        }
        col().key("shell").w_full().h_full().child(top).child(
            row()
                .key("shell-body")
                .w_full()
                .min_h(0.)
                .grow(1.)
                .child(rail)
                .child(col().min_w(0.).grow(1.).h_full().child(body)),
        )
    }

    pub(super) fn avatar(&self, side: f32) -> El {
        let auth = self.m.ctx.profile.auth.as_ref();
        let current = crate::account::current(&self.m.ctx.profile);
        let url = current
            .and_then(|p| profile_url(p.avatar, p.gravatar.as_deref()))
            .or_else(|| {
                auth.and_then(|a| a.user.avatar.as_deref())
                    .and_then(|v| Url::parse(v).ok())
            });
        self.avatar_frame(side, url, auth.is_none(), true)
    }

    pub(super) fn profile_avatar(
        &self,
        side: f32,
        avatar: Option<i32>,
        gravatar: Option<&str>,
        selected: bool,
    ) -> El {
        self.avatar_frame(side, profile_url(avatar, gravatar), false, selected)
    }

    fn avatar_frame(&self, side: f32, url: Option<Url>, guest: bool, selected: bool) -> El {
        let size = side * self.u;
        let fallback = if guest {
            "anonymous.png"
        } else {
            "default_avatar.png"
        };
        self.image(fallback, side)
            .radius(size / 2.)
            .clip_rounded(size / 2.)
            .border(
                2.,
                if selected {
                    self.c.accent
                } else {
                    self.c.surface
                },
            )
            .child(
                self.s
                    .art
                    .picture(url.as_ref(), rune::SurfaceFit::Fill)
                    .size(size, size),
            )
    }

    pub(super) fn account(&self) -> El {
        if self.floating() {
            return self.floating_actions();
        }
        let u = self.u;
        let open = self
            .s
            .menu
            .as_ref()
            .is_some_and(|m| matches!(m.anchor.as_str(), "account" | "desktop-actions"));
        row()
            .gap(0.5 * u)
            .center_y()
            .child(
                self.icon_button(
                    if self.fullscreen {
                        "minimize"
                    } else {
                        "maximize"
                    },
                    "Toggle fullscreen",
                )
                .key("fullscreen")
                .on_press(|_: &mut State, tx: &mut Tx| tx.toggle_full_screen()),
            )
            .child(
                button("Account")
                    .key("account")
                    .gap(u)
                    .padding(0.75 * u)
                    .radius(0.75 * u)
                    .hover(self.c.surface)
                    .child(self.avatar(2.))
                    .child(self.icon(
                        if open { "caret-up" } else { "caret-down" },
                        1.,
                        self.c.muted,
                    ))
                    .fill(if open {
                        self.c.surface
                    } else {
                        self.c.surface.alpha(0.)
                    })
                    .on_press(|s: &mut State| s.popup("account")),
            )
    }

    pub(super) fn account_menu(&self) -> El {
        let u = self.u;
        let p = &self.m.ctx.profile;
        let guest = p.auth.is_none();
        let desktop = self
            .s
            .menu
            .as_ref()
            .is_some_and(|m| m.anchor == "desktop-actions");
        let small = |key: &str, icon, label: &str| {
            button(label)
                .key(key.to_owned())
                .role("menuitem")
                .h(1.65 * u)
                .gap(0.5 * u)
                .hover(self.c.hover)
                .child(self.icon(icon, 1., self.c.fg))
                .child(self.txt(label, 0.9, 500.).truncate().shrink())
        };
        let login = format!("{} / {}", self.tr("Log in"), self.tr("Sign up"));
        let mut actions = row().flex_wrap().gap(0.55 * u);
        if crate::account::has_profiles(p) {
            actions = actions.child(
                small("switch-profile", "replay", self.tr("Switch profile"))
                    .on_press(|s: &mut State| s.go(Page::Profiles)),
            );
        }
        actions = actions.child(
            small(
                "option-0",
                "exit",
                if guest { &login } else { self.tr("Log out") },
            )
            .on_press(move |s: &mut State| {
                s.menu = None;
                if guest {
                    s.go(Page::Login);
                } else {
                    s.logout();
                }
            }),
        );
        let mut popup = col()
            .key("menu")
            .role("menu")
            .w(22. * u)
            .max_h(self.h - 6.25 * u)
            .anchored_fit("account", Side::Bottom, Align::End, u)
            .radius(u)
            .clip_rounded(u)
            .fill(self.c.popup)
            .shadow(8., 32., Color::srgb(0).alpha(0.4))
            .directional_focus()
            .modal(true, |s: &mut State| s.menu = None)
            .scroll(ScrollSpec::default())
            .child(
                row()
                    .w_full()
                    .px(u)
                    .py(1.5 * u)
                    .gap(u)
                    .center_y()
                    .child(self.avatar(4.))
                    .child(
                        col()
                            .grow(1.)
                            .min_w(0.)
                            .gap(0.45 * u)
                            .child(
                                self.txt(
                                    if guest {
                                        self.tr("Anonymous user")
                                    } else {
                                        menu_user(p)
                                    },
                                    1.,
                                    500.,
                                )
                                .truncate(),
                            )
                            .child(actions),
                    )
                    .child(
                        button(self.tr(if desktop { "Back" } else { "Desktop actions" }))
                            .key("desktop-actions")
                            .size(2.25 * u, 2.25 * u)
                            .radius(u)
                            .help(if desktop { "Back" } else { "Desktop actions" })
                            .hover(self.c.surface)
                            .child(self.icon(
                                if desktop {
                                    "chevron-back"
                                } else {
                                    "more-vertical"
                                },
                                1.25,
                                self.c.muted,
                            ))
                            .on_press(move |s: &mut State| {
                                s.popup(if desktop {
                                    "account"
                                } else {
                                    "desktop-actions"
                                })
                            }),
                    ),
            )
            .child(el().w_full().h(1.).fill(self.c.hover));
        let item = |key: &str, icon, label: &str| {
            button(self.tr(label))
                .key(key.to_owned())
                .role("menuitem")
                .h(4. * u)
                .w_full()
                .px(1.5 * u)
                .gap(u)
                .hover(self.c.surface)
                .child(self.icon(icon, 2., self.c.faint))
                .child(self.label(label, 1., 500.).truncate().grow(1.))
        };
        if desktop {
            if guest {
                for (key, icon, label, open) in [
                    (
                        "browser-login",
                        "open-in-browser",
                        "Continue in browser",
                        true,
                    ),
                    ("qr-login", "link", "Log in with a QR code", false),
                ] {
                    popup = popup.child(item(key, icon, label).on_press(move |s: &mut State| {
                        s.go(Page::Login);
                        s.link_login(open);
                    }));
                }
            }
            return popup
                .child(item("menu-file", "local-import", "Open file…").on_press(
                    |s: &mut State, tx: &mut Tx| {
                        s.menu = None;
                        s.pick_video(tx);
                    },
                ))
                .child(item("menu-refresh", "replay", "Refresh").on_press(State::refresh))
                .child(
                    item("menu-quit", "exit", "Quit")
                        .on_press(|_: &mut State, tx: &mut Tx| tx.quit()),
                );
        }
        popup = popup.child(
            item("menu-settings", "settings", "Settings")
                .on_press(|s: &mut State| s.go(Page::Settings(None))),
        );
        if super::addons::can_manage(p) {
            popup = popup.child(
                item("menu-addons", "addons-outline", "Addons")
                    .on_press(|s: &mut State| s.go(Page::Addons)),
            );
        }
        if p.has_feature::<Desktop>(|f| f.downloads) {
            popup = popup.child(
                item("menu-downloads", "download", "Downloads")
                    .on_press(|s: &mut State| s.go(Page::Downloads)),
            );
        }
        popup
            .child(
                item("play-clipboard", "magnet-link", "Play URL/Magnet link").on_press(
                    |s: &mut State, tx: &mut Tx| {
                        s.menu = None;
                        tx.read_clipboard(|s: &mut State, clip, _| {
                            let text = clip.text().trim();
                            if Url::parse(text).is_ok_and(|url| {
                                matches!(url.scheme(), "http" | "https" | "magnet")
                            }) {
                                s.open_link(text);
                            } else {
                                s.tell("The clipboard does not contain a URL or magnet link.");
                            }
                        });
                    },
                ),
            )
            .child(
                item("menu-help", "help", "Help & Feedback").on_press(|s: &mut State| {
                    s.menu = None;
                    s.external("https://stremio.zendesk.com/");
                }),
            )
    }
}

impl Ui<'_> {
    pub(super) fn logout_warning(&self) -> El {
        let u = self.u;
        let title = "Log out with pending addon changes?";
        col()
            .key("logout-warning")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .fill(Color::srgb(0).alpha(0.58))
            .child(
                col()
                    .role("dialog")
                    .label(self.tr(title))
                    .w((33. * u).min(self.w - 3. * u))
                    .max_h(self.h - 2. * u)
                    .padding(1.75 * u)
                    .gap(1.25 * u)
                    .radius(1.5 * u)
                    .fill(self.c.popup)
                    .directional_focus()
                    .modal(true, |s: &mut State| s.menu = None)
                    .scroll(ScrollSpec::default())
                    .child(self.label(title, 1.3, 600.).wrap())
                    .child(self.label(
                        "Logging out discards pending addon edits on this device for all profiles. Changes already sent to Stremio may still take effect.",
                        1., 400.,
                    ).wrap())
                    .child(row().flex_wrap().gap(u).self_end()
                        .child(self.pill("Cancel").key("cancel-logout").autofocus()
                            .on_press(|s: &mut State| s.menu = None))
                        .child(self.pill("Log out and discard").key("discard-logout")
                            .on_press(State::finish_logout))),
            )
    }

    pub(super) fn gamepad_guide(&self) -> El {
        let u = self.u;
        let w = 36. * u;
        let h = (36. * u).min(self.h - 4. * u);
        let mut panel = super::scroll("gamepad-help")
            .size(w, h)
            .absolute((self.w - w) / 2., (self.h - h) / 2.)
            .padding(1.5 * u)
            .gap(u)
            .role("dialog")
            .label(self.tr("Gamepad controls"))
            .radius(1.5 * u)
            .fill(self.c.popup)
            .shadow(0., 2.7 * u, Color::srgb(0).alpha(0.5))
            .directional_focus()
            .modal(true, |s: &mut State| s.menu = None)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(self.label("Gamepad controls", 1.4, 700.).grow(1.))
                    .child(
                        self.icon_button("close", "Close")
                            .key("close-guide")
                            .on_press(|s: &mut State| s.menu = None),
                    ),
            );
        for (keys, description) in [
            ("D-pad / stick", "Navigate"),
            ("A / ×", "Select"),
            ("B / ○", "Back"),
            ("X / □", "Play or pause"),
            ("Y / △", "Fullscreen"),
            ("LB / RB", "Previous or next control"),
            ("← / →", "Seek during playback"),
            ("↑ / ↓", "Volume during playback"),
            ("Start", "Menu"),
            ("Select / Ctrl + G", "Gamepad controls"),
        ] {
            panel = panel.child(
                row()
                    .w_full()
                    .gap(u)
                    .center_y()
                    .child(self.txt(keys, 1., 600.).w(11.5 * u))
                    .child(
                        self.label(description, 1., 400.)
                            .color(self.c.muted)
                            .shrink()
                            .wrap(),
                    ),
            );
        }
        let enabled = self.m.ctx.profile.settings.gamepad_support;
        panel.child(
            self.pill(if enabled {
                "Disable gamepad support"
            } else {
                "Enable gamepad support"
            })
            .key("toggle-gamepad")
            .fill(self.c.accent)
            .mt(0.6 * u)
            .on_press(|s: &mut State| {
                s.update_settings(|p| p.gamepad_support = !p.gamepad_support);
            }),
        )
    }
}

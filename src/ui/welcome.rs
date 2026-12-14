//! Supporters introduction, shown on the Board until dismissed for this profile.
use super::{Ui, button, scroll};
use crate::{Page, State, engine::Desktop};
use rune::{Align, Color, El, col, el, row};
use stremio_core::types::profile::Profile;

const STEPS: [(&str, &str); 9] = [
    (
        "Welcome to Supporters",
        "Thanks for backing Stremio. Set up the features included with your subscription.",
    ),
    (
        "Make it yours",
        "Pick the look that fits how you browse. You can change this any time from Settings.",
    ),
    (
        "Profiles for everyone",
        "Give each viewer separate addons, catalogs, stream presets and a PIN.",
    ),
    (
        "Organize your catalogs",
        "Hide, reorder, and rename the catalogs on Board and Discover. Keep the rows you care about right at the top.",
    ),
    (
        "Make Cinemeta yours",
        "Set a language, choose custom catalogs and get recommendations based on what you watch.",
    ),
    (
        "Skip intros and outros",
        "Use the skip button when a title has intro or outro markers.",
    ),
    (
        "Watch offline",
        "Save titles to watch later with no connection. Available on the Stremio desktop app.",
    ),
    (
        "Filter your streams",
        "Save preset rules to hide, sort, and highlight streams. Find the right one faster, every time.",
    ),
    (
        "You're all set",
        "Enjoy your Supporters perks. Discover more in Settings whenever you're ready.",
    ),
];

impl State {
    pub(crate) fn show_welcome(&self, profile: &Profile) -> bool {
        self.page == Page::Board
            && self.playing.is_none()
            && !self.session.locked
            && profile.has_premium::<Desktop>()
            && profile.settings.supporters_welcome_dismissed.is_none()
    }

    pub(crate) fn dismiss_welcome(&mut self) {
        self.board.welcome_step = 0;
        self.update_settings(|p| p.supporters_welcome_dismissed = Some(chrono::Utc::now()));
    }

    fn next_welcome(&mut self) {
        if self.board.welcome_step + 1 == STEPS.len() {
            self.dismiss_welcome();
        } else {
            self.board.welcome_step += 1;
        }
    }
}

impl Ui<'_> {
    pub(super) fn welcome(&self) -> El {
        let u = self.u;
        let step = self.s.board.welcome_step;
        let (title, intro) = STEPS[step];
        let width = (self.w * 0.92).min(72. * u);
        let height = (self.h * 0.90).min(56. * u);
        let compact = self.layout_width() <= 640. || height < 35. * u;
        let content_height = height - if compact { 12. * u } else { 13.75 * u };
        let content_width = width - if compact { 2.5 * u } else { 8. * u };
        let mut content = col()
            .w(content_width)
            .min_h(content_height)
            .center()
            .gap(if step < 2 { 1.5 * u } else { 2.25 * u });
        if step != 1 {
            content = content.child(self.welcome_art(step, content_width, compact));
        }
        content = content
            .child(
                self.label(title, if compact { 1.65 } else { 2.75 }, 700.)
                    .max_w(content_width)
                    .align(Align::Center)
                    .wrap(),
            )
            .child(
                self.label(intro, if compact { 0.95 } else { 1.15 }, 400.)
                    .color(self.c.muted)
                    .max_w(content_width.min(44. * u))
                    .align(Align::Center)
                    .wrap(),
            );
        if step == 1 {
            content = content.child(
                col()
                    .w(content_width.min(38. * u))
                    .child(self.navigation_styles()),
            );
        }
        let mut steps = row().gap(0.5 * u).center();
        for i in 0..STEPS.len() {
            steps = steps.child(
                el().size(if i == step { 1.5 * u } else { 0.5 * u }, 0.5 * u)
                    .radius(0.5 * u)
                    .fill(if step == i {
                        self.c.accent
                    } else {
                        self.c.hover
                    }),
            );
        }
        let mut buttons = row().gap(0.75 * u).center();
        if step > 0 {
            buttons = buttons.child(
                self.pill("Back")
                    .key("welcome-back")
                    .border(1., self.c.hover)
                    .h(3.5 * u)
                    .on_press(|s: &mut State| {
                        s.board.welcome_step = s.board.welcome_step.saturating_sub(1)
                    }),
            );
        }
        let next = if step + 1 == STEPS.len() {
            "Get started"
        } else {
            "Continue"
        };
        buttons = buttons.child(
            button(self.tr(next))
                .key("welcome-next")
                .h(3.5 * u)
                .px(2. * u)
                .radius(3.5 * u)
                .autofocus()
                .fill(self.c.accent)
                .child(self.label(next, 1.1, 600.))
                .on_press(State::next_welcome),
        );
        let panel = col()
            .key("supporters-welcome")
            .size(width, height)
            .items_center()
            .radius(u)
            .fill(self.c.popup)
            .shadow(10., 50., Color::srgb(0).alpha(0.45))
            .directional_focus()
            .modal(true, State::dismiss_welcome)
            .child(
                self.icon_button("close", "Close")
                    .key("welcome-close")
                    .self_end()
                    .size(2.75 * u, 2.75 * u)
                    .mt(0.75 * u)
                    .mr(0.75 * u)
                    .on_press(State::dismiss_welcome),
            )
            .child(
                scroll(format!("welcome-{step}"))
                    .items_center()
                    .child(content),
            )
            .child(
                col()
                    .items_center()
                    .pt(if compact { 0.75 * u } else { 1.25 * u })
                    .pb(if compact { 1.5 * u } else { 2.5 * u })
                    .gap(1.5 * u)
                    .child(steps)
                    .child(buttons),
            );
        col()
            .key("welcome-overlay")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .child(
                el().absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .fill(Color::srgb(0).alpha(0.6))
                    .backdrop_blur(6.)
                    .on_press(State::dismiss_welcome),
            )
            .child(panel)
    }

    fn welcome_art(&self, step: usize, width: f32, compact: bool) -> El {
        let u = self.u;
        let card = || {
            row()
                .w_full()
                .center_y()
                .gap(u)
                .padding(u)
                .radius(u)
                .fill(self.c.surface)
        };
        let mut list = col().w(width.min(28. * u)).gap(0.65 * u);
        match step {
            0 => {
                return self.image(
                    "stremur-subscriptions@2x.png",
                    if compact { 14. } else { 26. },
                );
            }
            2 => {
                list = list.w(width.min(22. * u));
                for (name, id) in [("Papa", 0), ("Mama", 3), ("Kid", 7)] {
                    list = list.child(
                        card()
                            .child(self.profile_avatar(3., Some(id), None, id == 0))
                            .child(self.txt(name, 1.1, 600.))
                            .child(el().grow(1.))
                            .child(if id == 0 {
                                self.label("Admin", 0.95, 500.).color(self.c.muted)
                            } else {
                                el()
                            }),
                    );
                }
                list = list.child(
                    card()
                        .child(self.icon("add", 1.25, self.c.muted))
                        .child(self.label("Add profile", 1., 500.)),
                );
            }
            3 => {
                for (title, icon) in [
                    ("Popular Movies", "movies"),
                    ("Top Series", "series"),
                    ("Anime", "star"),
                ] {
                    list = list.child(
                        card()
                            .child(self.icon("drag-handle", 1.25, self.c.muted))
                            .child(self.icon(icon, 1.5, self.c.fg))
                            .child(self.label(title, 1., 500.))
                            .child(el().grow(1.))
                            .child(
                                el().size(2.5 * u, 1.5 * u)
                                    .radius(u)
                                    .fill(self.c.accent)
                                    .child(
                                        el().absolute(1.2 * u, 0.2 * u)
                                            .size(1.1 * u, 1.1 * u)
                                            .radius(u)
                                            .fill(self.c.fg),
                                    ),
                            ),
                    );
                }
            }
            4 => {
                let mut posters = row().w_full().gap(0.5 * u);
                for (a, b) in [
                    (0x2a1d4f, 0x6a2c8f),
                    (0x1d3f4f, 0x2a8f8a),
                    (0x4f2a1d, 0xc75a3a),
                    (0x1d3a2a, 0x4a8f5a),
                    (0x4f1d3a, 0xb03a6a),
                ] {
                    posters = posters.child(
                        el().w(0.)
                            .grow(1.)
                            .h(9. * u)
                            .radius(0.7 * u)
                            .linear_gradient(
                                160f32.to_radians(),
                                [(0., Color::srgb(a)), (1., Color::srgb(b))],
                            ),
                    );
                }
                list = list
                    .w(width.min(34. * u))
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .justify_between()
                            .child(self.label("Recommendations", 1.1, 600.))
                            .child(self.icon("chevron-forward", 1.1, self.c.muted)),
                    )
                    .child(posters);
            }
            5 => {
                list = list
                    .h(14. * u)
                    .padding(1.2 * u)
                    .radius(u)
                    .justify_end()
                    .items_end()
                    .linear_gradient(
                        0.8,
                        [(0., Color::srgb(0x33275e)), (1., Color::srgb(0x0a0711))],
                    )
                    .child(
                        row()
                            .gap(0.6 * u)
                            .px(u)
                            .h(3. * u)
                            .radius(3. * u)
                            .center()
                            .border(1., self.c.fg)
                            .child(self.icon("skip-forward", 1.2, self.c.fg))
                            .child(self.label("Skip intro", 1., 600.)),
                    );
            }
            6 => {
                list = list
                    .w(width.min(34. * u))
                    .fill(self.c.surface)
                    .padding(1.4 * u)
                    .radius(u)
                    .child(
                        row()
                            .gap(u)
                            .center_y()
                            .child(self.icon("download", 1.6, self.c.accent))
                            .child(
                                self.txt("Night of the Living Dead (1968) 1080p", 1., 600.)
                                    .grow(1.)
                                    .truncate(),
                            )
                            .child(self.icon("pause", 1.2, self.c.fg))
                            .child(self.icon("bin", 1.2, self.c.fg)),
                    )
                    .child(
                        row()
                            .w_full()
                            .h(0.35 * u)
                            .radius(u)
                            .fill(self.c.hover)
                            .child(
                                el().w(0.)
                                    .grow(0.624)
                                    .h_full()
                                    .radius(u)
                                    .fill(self.c.accent),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .child(self.txt("1.24 GB / 2.00 GB", 0.9, 400.))
                            .child(self.txt("12.5 MB/s", 0.9, 400.).color(self.c.green)),
                    );
            }
            7 => {
                for (name, include, exclude) in [
                    ("My old TV", "1080p   x264", "x265   HEVC   4K"),
                    ("Laptop", "4K   HEVC   HDR", "720p"),
                    ("Phone", "720p", "4K   HEVC"),
                ] {
                    list = list.child(
                        card()
                            .child(
                                el().size(1.4 * u, 1.4 * u)
                                    .border(2., self.c.accent)
                                    .radius(u),
                            )
                            .child(
                                col().gap(0.45 * u).child(self.txt(name, 1.05, 600.)).child(
                                    row()
                                        .gap(u)
                                        .child(self.txt(include, 0.9, 500.).color(self.c.green))
                                        .child(self.txt(exclude, 0.9, 500.).color(self.c.danger)),
                                ),
                            ),
                    );
                }
            }
            _ => {
                return el()
                    .size(7. * u, 7. * u)
                    .radius(4. * u)
                    .fill(self.c.green)
                    .center()
                    .child(self.icon("checkmark", 3.5, Color::srgb(0xffffff)));
            }
        }
        list
    }
}

use super::{Ui, button};
use crate::{
    State,
    account::{Provider, Purpose},
};
use rune::{
    Align, El, ScrollSpec, SurfaceFit, TextStyle, Tx, col, el, row, secret_input, text_input,
};
use stremio_core::models::common::Loadable;

impl Ui<'_> {
    pub(super) fn login_screen(&self) -> El {
        let u = self.u;
        let a = &self.s.account;
        let narrow = self.layout_width() <= 1000.;
        let width = if narrow {
            (self.w - 3. * u) * if self.layout_width() <= 640. { 1. } else { 0.5 }
        } else {
            22. * u
        };
        let logo_height = if narrow { 4. * u } else { 5. * u };
        let title_size = if narrow { 2.5 } else { 3. };
        let form_line = (1.265 * u).round();
        let bg = el()
            .w_full()
            .h_full()
            .absolute(0., 0.)
            .pixels(&self.s.art.login_backdrop(self.w, self.h, u, self.c.bg));
        let heading = if narrow {
            col().items_start()
        } else {
            col().items_center()
        }
        .key("intro-heading")
        .max_w(self.w - 3. * u)
        .gap(0.5 * u)
        .child(
            el().key("intro-logo")
                .role("button")
                .help(self.tr("Back"))
                .on_press(State::back)
                .size(3.436 * logo_height, logo_height)
                .opacity(0.9)
                .pixels_fit(&self.s.art.asset("logo.png"), SurfaceFit::Fit),
        )
        .child(
            self.label("Freedom to Stream", title_size, 600.)
                .min_h((title_size * u * 1.265).round())
                .wrap()
                .mt(2.5 * u + 3.),
        )
        .child(
            self.label("All the video content you enjoy in one place", 1.5, 400.)
                .font(
                    TextStyle::new(1.5 * u, 400.)
                        .tracking(0.012 * u)
                        .lh((1.5 * u * 1.265).round()),
                )
                .wrap()
                .color(self.c.fg.alpha(0.54)),
        );
        let mut center = if narrow {
            col().items_center().gap(4. * u).py(3. * u)
        } else {
            col().center().gap(5. * u).py(u)
        }
        .w_full()
        .min_h(self.h)
        .child(heading);
        if let Some(error) = &a.error {
            center = center.child(
                self.txt(error, 1., 500.)
                    .key("auth-error")
                    .max_w(40. * u)
                    .wrap()
                    .color(self.c.danger),
            );
        }
        if a.provider.is_some() {
            center = center.child(self.provider_waiting());
        } else if let Some(link) = &a.link {
            let mut body = col().key("link-login").items_center().gap(u);
            if let Some(Loadable::Ready(code)) = &self.m.link.code {
                let url = code.link.clone();
                if let Some(image) = &link.qr {
                    body = body.child(el().key("link-qr").size(15. * u, 15. * u).pixels(image));
                }
                body = body
                    .child(self.txt(&code.code, 1.6, 700.))
                    .child(self.label("Scan the QR code or sign in with your browser.", 1.1, 400.))
                    .child(
                        self.pill("Open Stremio")
                            .key("open-link")
                            .fill(self.c.accent)
                            .on_press(move |s: &mut State| s.external(&url)),
                    );
            } else {
                body = body.child(
                    self.label("Requesting a sign-in link…", 1., 400.)
                        .key("link-loading"),
                );
            }
            center =
                center.child(body.child(self.pill("Back to email").on_press(State::close_link)));
        } else if a.waiting {
            center = center.child(self.label("Signing in and loading addons…", 1.2, 500.));
        } else {
            let mut form = col()
                .key(if a.registering {
                    "register-form"
                } else {
                    "login-form"
                })
                .w(width)
                .gap(u)
                .child(
                    self.field(
                        text_input(&a.email, TextStyle::new(u, 400.))
                            .single_line()
                            .on_edit(|s: &mut State| &mut s.account.email)
                            .on_submit(|_: &mut State, tx| tx.focus("password", false)),
                        "email",
                        "Email",
                    )
                    .h(2. * u + form_line),
                )
                .child(
                    self.field(
                        secret_input(&a.password, TextStyle::new(u, 400.))
                            .single_line()
                            .on_secret_edit(|s: &mut State| &mut s.account.password)
                            .on_submit(|s: &mut State, tx| {
                                if s.account.registering {
                                    tx.focus("confirm", false)
                                } else {
                                    s.login()
                                }
                            }),
                        "password",
                        "Password",
                    )
                    .h(2. * u + form_line),
                );
            if a.registering {
                form = form
                    .child(
                        self.field(
                            secret_input(&a.confirm, TextStyle::new(u, 400.))
                                .single_line()
                                .on_secret_edit(|s: &mut State| &mut s.account.confirm)
                                .on_submit(|s: &mut State, _| s.login()),
                            "confirm",
                            "Confirm password",
                        )
                        .h(2. * u + form_line),
                    )
                    .child(
                        col()
                            .w_full()
                            .child(
                                self.signup_consent(
                                    "terms-consent",
                                    a.terms,
                                    Some(("Terms and Conditions", "https://www.stremio.com/tos")),
                                )
                                .on_press(|s: &mut State| s.account.terms ^= true),
                            )
                            .child(
                                self.signup_consent(
                                    "privacy-consent",
                                    a.privacy,
                                    Some(("Privacy Policy", "https://www.stremio.com/privacy")),
                                )
                                .on_press(|s: &mut State| s.account.privacy ^= true),
                            )
                            .child(
                                self.signup_consent("marketing-consent", a.marketing, None)
                                    .on_press(|s: &mut State| s.account.marketing ^= true),
                            ),
                    );
            } else {
                form = form.child(
                    button("Forgot password")
                        .self_end()
                        .h(u + form_line)
                        .px(u)
                        .child(self.label("Forgot password?", 1., 400.))
                        .on_press(State::reset_password),
                );
            }
            let submit = if a.registering { "Sign up" } else { "Log in" };
            form = form.child(
                self.auth_button(submit)
                    .key("login-submit")
                    .on_press(State::login),
            );
            let mut right = col()
                .w(width)
                .gap(u)
                .child(self.provider_button(Provider::Facebook, Purpose::Login))
                .child(self.provider_button(Provider::Apple, Purpose::Login))
                .child(
                    self.auth_button(if a.registering {
                        "Log in"
                    } else {
                        "Sign up with email"
                    })
                    .key("switch-login")
                    .on_press(|s: &mut State| {
                        s.account.registering ^= true;
                        s.account.confirm.clear_and_hide();
                        s.account.error = None;
                    }),
                );
            if a.registering {
                right = right.child(
                    self.auth_button("Guest login")
                        .key("guest")
                        .on_press(State::home),
                );
            }
            center = if narrow {
                center.child(col().gap(4. * u).items_center().child(right).child(form))
            } else {
                center.child(row().gap(4. * u).items_start().child(form).child(right))
            };
        }
        col()
            .key("account-screen")
            .w_full()
            .h_full()
            .child(bg)
            .child(
                col()
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec::default())
                    .child(center),
            )
    }

    pub(super) fn provider_waiting(&self) -> El {
        col()
            .key("provider-waiting")
            .items_center()
            .gap(self.u)
            .child(
                self.label("Complete sign-in in your browser.", 1.1, 500.)
                    .wrap(),
            )
            .child(
                self.pill("Cancel")
                    .key("cancel-provider")
                    .on_press(State::cancel_provider),
            )
    }

    pub(super) fn provider_button(&self, provider: Provider, purpose: Purpose) -> El {
        let u = self.u;
        let white = rune::Color::srgb(0xe9e9ea);
        let dark = rune::Color::srgb(0x0c0b11);
        let (key, icon, label, fill, hover, fg) = match provider {
            Provider::Facebook => (
                "facebook-login",
                "facebook",
                "Continue with Facebook",
                rune::Color::srgb(0x1877f2),
                rune::Color::srgb(0x166cdf),
                white,
            ),
            Provider::Apple => (
                "apple-login",
                "macos",
                "Continue with Apple",
                white,
                rune::Color::srgb(0xffffff),
                dark,
            ),
        };
        button(self.tr(label))
            .key(key)
            .w_full()
            .h(4. * u)
            .radius(3.5 * u)
            .gap(u)
            .fill(fill)
            .hover(hover)
            .child(self.icon(icon, 2., fg))
            .child(self.label(label, 1.1, 700.).color(fg).shrink().wrap())
            .on_press(move |s: &mut State| match purpose {
                Purpose::Login => s.provider_login(provider, purpose),
                Purpose::Import => s.import_provider(provider),
            })
    }

    fn signup_consent(
        &self,
        key: &'static str,
        checked: bool,
        link: Option<(&str, &'static str)>,
    ) -> El {
        let u = self.u;
        let text = if let Some((title, _)) = link {
            format!(
                "{} {}",
                self.tr("I have read and agree with the Stremio"),
                self.tr(title)
            )
        } else {
            self.tr("I agree to receive marketing communications from Stremio")
                .to_owned()
        };
        let mut label = self
            .txt(&text, 0.9, 400.)
            .font(TextStyle::new(0.9 * u, 400.).lh((1.2 * u).round()))
            .color(self.c.muted)
            .wrap()
            .min_w(0.)
            .w(0.)
            .grow(1.);
        if let Some((title, url)) = link {
            let start = text.len() - self.tr(title).len();
            label = label
                .spans(vec![
                    rune::Span::new(start, text.len()).color(self.c.accent),
                ])
                .link(rune::Link::new(start..text.len(), url).label(self.tr(title)))
                .on_link(|s: &mut State, link, _| s.external(link));
        }
        let mut mark = el()
            .size(1.5 * u, 1.5 * u)
            .center()
            .radius(0.3 * u)
            .fill(if checked {
                self.c.accent
            } else {
                self.c.surface
            });
        if checked {
            mark = mark.child(self.icon("checkmark", 1.1, self.c.fg));
        }
        button(text)
            .key(key)
            .role("checkbox")
            .checked(checked)
            .w_full()
            .min_h(2. * (1.2 * u).round() + 2. * (0.56 * u).round())
            .px(0.3 * u)
            .py(0.45 * u)
            .gap(u)
            .child(mark)
            .child(label)
    }

    fn auth_button(&self, label: &str) -> El {
        button(self.tr(label))
            .w_full()
            .h(4. * self.u)
            .radius(3.5 * self.u)
            .border(2., self.c.fg)
            .hover(self.c.hover)
            .child(
                self.label(label, 1.1, 700.)
                    .align(Align::Center)
                    .shrink()
                    .wrap(),
            )
    }

    pub(super) fn field(&self, field: El, id: &str, label: &str) -> El {
        field
            .key(id.to_owned())
            .label(self.tr(label))
            .placeholder(self.tr(label), self.c.muted)
            .h(3.6 * self.u)
            .px(self.u)
            .align_y(Align::Center)
            .color(self.c.fg)
            .radius(0.75 * self.u)
            .fill(self.c.surface)
    }

    pub(super) fn checkbox(&self, label: &str, active: bool) -> El {
        let mut mark = el()
            .center()
            .size(1.45 * self.u, 1.45 * self.u)
            .border(1., self.c.muted)
            .radius(0.28 * self.u);
        if active {
            mark = mark
                .fill(self.c.accent)
                .child(self.icon("checkmark", 1.1, self.c.fg));
        }
        button(self.tr(label))
            .role("checkbox")
            .checked(active)
            .gap(0.9 * self.u)
            .self_start()
            .child(mark)
            .child(self.label(label, 1., 400.).shrink().wrap())
    }

    pub(super) fn profile_picker(&self) -> El {
        let u = self.u;
        let mut center = col().center().w_full().min_h(self.h).gap(2. * u).py(2. * u);
        if self.s.account.waiting {
            return center.child(self.label("Switching profile…", 1.3, 500.));
        }
        if let Some(error) = &self.s.account.error {
            center = center.child(
                self.txt(error, 1., 500.)
                    .color(self.c.danger)
                    .max_w(32. * u)
                    .wrap(),
            );
        }
        if self.s.account.switch_to.is_some() {
            return center
                .child(self.label("Enter your PIN", 1.5, 600.))
                .child(
                    self.field(
                        secret_input(&self.s.account.password, TextStyle::new(1.2 * u, 500.))
                            .single_line()
                            .on_secret_edit(|s: &mut State| &mut s.account.password)
                            .on_submit(|s: &mut State, _| s.switch_profile()),
                        "profile-pin",
                        "PIN",
                    )
                    .w(18. * u),
                )
                .child(self.pill("Continue").on_press(State::switch_profile))
                .child(self.pill("Cancel").on_press(|s: &mut State| {
                    s.account = Default::default();
                }));
        }
        center = center.child(self.label("Who’s watching?", 2.5, 600.));
        let mut profiles = row()
            .center()
            .flex_wrap()
            .max_w(self.w - 9. * u)
            .gap(2. * u);
        for (i, profile) in self.m.profiles.profiles.iter().enumerate() {
            let id = profile.id.clone();
            let locked = profile.has_pin || profile.locked;
            let mut label = row()
                .gap(0.6 * u)
                .center_y()
                .child(self.txt(&profile.name, 1.2, 500.).truncate());
            if locked {
                label = label.child(self.icon("lock", 1.2, self.c.muted));
            }
            profiles = profiles.child(
                button(&profile.name)
                    .key(format!("profile-{i}"))
                    .child(
                        col()
                            .gap(u)
                            .items_center()
                            .w(10. * u)
                            .child(self.profile_avatar(
                                8.,
                                profile.avatar,
                                profile.gravatar.as_deref(),
                                profile.selected == Some(true),
                            ))
                            .child(label),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| s.select_profile(id.clone(), tx)),
            );
        }
        if self.m.profiles.profiles.is_empty() {
            center = center
                .child(self.label("No profiles available", 1., 400.))
                .child(self.pill("Retry").on_press(State::refresh));
        } else {
            center = center.child(profiles);
        }
        if self.s.session.locked {
            center = center.child(self.pill("Log out").on_press(State::logout));
        } else {
            center = center.child(self.pill("Back").on_press(State::back));
        }
        col()
            .w_full()
            .h_full()
            .scroll(ScrollSpec::default())
            .child(center)
    }
}

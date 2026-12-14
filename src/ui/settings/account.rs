use super::{Tab, Ui};
use crate::{
    Page, State,
    engine::{Desktop, Field},
};
use rune::{El, SecretInput, TextEdit, TextStyle, Tx, col, row, secret_input, text_input};
use std::time::{Duration, Instant};
use stremio_core::{
    models::common::Loadable,
    runtime::msg::{Action, ActionCtx, ActionLoad, ActionProfilesManager},
    types::profile::UserProfile,
};

#[derive(Default)]
pub(super) struct ProfileForm {
    target: Option<UserProfile>,
    name: TextEdit,
    avatar: Option<i32>,
    gravatar_hash: Option<String>,
    gravatar_email: TextEdit,
    pin: SecretInput,
    confirm: SecretInput,
    remove_pin: bool,
    manage: bool,
    copy: bool,
}

impl State {
    fn preview_gravatar(&mut self) {
        let Some(data) = &mut self.settings.profile else {
            return;
        };
        if let Some(hash) = crate::account::gravatar_for(&data.gravatar_email.text) {
            data.gravatar_hash = Some(hash);
            data.gravatar_email.replace_text("");
        } else {
            self.tell("Enter your Gravatar email address.");
        }
    }

    fn save_profile(&mut self) {
        let Some(data) = self.settings.profile.as_ref() else {
            return;
        };
        let name = data.name.text.trim().to_owned();
        if name.is_empty() {
            self.tell("Enter a profile name.");
            return;
        }
        if !data.pin.is_empty() || !data.confirm.is_empty() {
            if !data
                .pin
                .expose_secret(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()))
            {
                self.tell("Enter a four-digit PIN.");
                return;
            }
            if !data.pin.ct_eq(&data.confirm) {
                self.tell("The PINs do not match.");
                return;
            }
        }
        let data = self.settings.profile.take().unwrap();
        let pin = if data.remove_pin {
            Some(String::new())
        } else {
            (!data.pin.is_empty()).then(|| data.pin.expose_secret(str::to_owned))
        };
        let action = if let Some(profile) = data.target {
            let prior = profile
                .gravatar
                .as_deref()
                .and_then(crate::account::gravatar_hash);
            let gravatar_hash =
                (data.gravatar_hash != prior).then(|| data.gravatar_hash.unwrap_or_default());
            ActionProfilesManager::UpdateProfile {
                profile_id: profile.id,
                name: (name != profile.name).then_some(name),
                pin,
                can_manage_addons: (profile.can_manage_addons != data.manage)
                    .then_some(data.manage),
                avatar: data.avatar.filter(|v| Some(*v) != profile.avatar),
                gravatar_hash,
            }
        } else {
            ActionProfilesManager::CreateProfile {
                name: Some(name),
                pin,
                clone_addons: data.copy,
                can_manage_addons: Some(data.manage),
                avatar: data.avatar,
                gravatar_hash: data.gravatar_hash,
            }
        };
        self.core
            .send(Field::Profiles, Action::ProfilesManager(action));
    }
}

impl Ui<'_> {
    pub(super) fn account_settings(&self) -> El {
        let p = &self.m.ctx.profile;
        let Some(auth) = &p.auth else {
            return self.group(
                "",
                col()
                    .child(
                        self.setting(
                            "Guest",
                            self.pill("Log in")
                                .key("settings-login")
                                .fill(self.c.accent)
                                .on_press(|s: &mut State| s.go(Page::Login)),
                        ),
                    )
                    .child(
                        self.paragraph(
                            "Sign in to sync your addons, watch history and library with Stremio.",
                            1.,
                            1.6,
                        )
                        .px(1.25 * self.u)
                        .pb(self.u)
                        .color(self.c.muted),
                    ),
            );
        };
        let mut identity = col().child(
            row()
                .w_full()
                .padding(1.25 * self.u)
                .gap(self.u)
                .center_y()
                .child(self.avatar(3.5))
                .child(self.txt(&auth.user.email, 1., 600.).truncate().grow(1.)),
        );
        if crate::account::has_profiles(p) {
            identity = identity.child(
                self.setting(
                    "Profiles",
                    self.pill("Switch profile")
                        .on_press(|s: &mut State| s.go(Page::Profiles)),
                ),
            );
        }
        identity = identity.child(self.setting(
            "Log out",
            self.pill("Log out").key("log-out").on_press(State::logout),
        ));
        let mut groups = self.groups().child(self.group("", identity));
        if auth.user.is_master_account() {
            let actions = col()
                .child(self.setting(
                    "Account settings",
                    self.pill("Manage").on_press(|s: &mut State| {
                        s.external("https://www.stremio.com/acc-settings")
                    }),
                ))
                .child(self.setting(
                    "Password",
                    self.pill("Reset password").on_press(State::reset_password),
                ));
            let export = match &self.m.export.export_url {
                Some((_, Loadable::Ready(url))) => {
                    let url = url.clone();
                    self.pill("Download")
                        .on_press(move |s: &mut State| s.external(url.as_str()))
                }
                Some((_, Loadable::Loading)) => self.label("Preparing…", 1., 500.),
                _ => self
                    .pill("Request export")
                    .on_press(|s: &mut State| s.core.load(Field::Export, ActionLoad::DataExport)),
            };
            groups = groups
                .child(self.group("Plan and security", actions))
                .child(self.group(
                    "Your data",
                    col().child(self.setting("Export account data", export)),
                ));
        }
        groups
    }

    pub(super) fn profiles_settings(&self) -> El {
        if let Some(tools) = self.profile_tools() {
            return tools;
        }
        let p = &self.m.ctx.profile;
        if let Some(f) = &self.s.settings.profile {
            let u = self.u;
            let mut form = col().padding(1.25 * u).gap(u);
            form = form.child(
                self.field(
                    text_input(&f.name, TextStyle::new(u, 400.))
                        .single_line()
                        .on_edit(|s: &mut State| &mut s.settings.profile.as_mut().unwrap().name),
                    "profile-name",
                    "Profile name",
                )
                .w_full(),
            );
            let mut avatars = row().flex_wrap().w_full().gap(0.65 * u);
            for i in 0..12 {
                let active = f.avatar == Some(i) && f.gravatar_hash.is_none();
                avatars = avatars.child(
                    super::super::button(format!("Avatar {}", i + 1))
                        .key(format!("profile-avatar-{i}"))
                        .checked(active)
                        .radius(2. * u)
                        .hover(self.c.hover)
                        .child(self.profile_avatar(3.5, Some(i), None, active))
                        .on_press(move |s: &mut State| {
                            if let Some(f) = &mut s.settings.profile {
                                f.avatar = Some(i);
                                f.gravatar_hash = None;
                            }
                        }),
                );
            }
            if let Some(hash) = &f.gravatar_hash {
                let gravatar = format!("https://gravatar.com/avatar/{hash}");
                avatars = avatars.child(self.profile_avatar(3.5, None, Some(&gravatar), true));
            }
            form = form
                .child(self.label("Avatar", 1., 500.))
                .child(avatars)
                .child(
                    row()
                        .gap(0.6 * u)
                        .w_full()
                        .center_y()
                        .child(
                            self.field(
                                text_input(&f.gravatar_email, TextStyle::new(u, 400.))
                                    .single_line()
                                    .on_edit(|s: &mut State| {
                                        &mut s.settings.profile.as_mut().unwrap().gravatar_email
                                    })
                                    .on_submit(|s: &mut State, _| s.preview_gravatar()),
                                "gravatar-email",
                                "Gravatar email",
                            )
                            .grow(1.)
                            .min_w(0.),
                        )
                        .child(
                            self.pill("Use Gravatar")
                                .key("profile-gravatar")
                                .on_press(State::preview_gravatar),
                        ),
                )
                .child(
                    self.label(
                        "Previewing a Gravatar sends a hash of the email address to Gravatar.",
                        0.9,
                        400.,
                    )
                    .color(self.c.muted)
                    .wrap(),
                );
            if f.target.is_none() {
                form = form.child(self.switch("clone-addons", "Copy my addons", f.copy, |s| {
                    if let Some(f) = &mut s.settings.profile {
                        f.copy = !f.copy;
                    }
                }));
            }
            if !f.target.as_ref().is_some_and(|p| p.is_master == Some(true)) {
                form = form.child(self.switch(
                    "manage-addons",
                    "Allow managing addons",
                    f.manage,
                    |s| {
                        if let Some(f) = &mut s.settings.profile {
                            f.manage = !f.manage;
                        }
                    },
                ));
            }
            if f.target.as_ref().is_some_and(|p| p.has_pin) {
                form = form.child(self.switch("remove-pin", "Remove PIN", f.remove_pin, |s| {
                    if let Some(f) = &mut s.settings.profile {
                        f.remove_pin = !f.remove_pin;
                        f.pin.clear_and_hide();
                        f.confirm.clear_and_hide();
                    }
                }));
            }
            if !f.remove_pin {
                form = form
                    .child(
                        self.field(
                            secret_input(&f.pin, TextStyle::new(u, 400.))
                                .single_line()
                                .on_secret_edit(|s: &mut State| {
                                    &mut s.settings.profile.as_mut().unwrap().pin
                                }),
                            "new-pin",
                            "New four-digit PIN (optional)",
                        )
                        .w_full(),
                    )
                    .child(
                        self.field(
                            secret_input(&f.confirm, TextStyle::new(u, 400.))
                                .single_line()
                                .on_secret_edit(|s: &mut State| {
                                    &mut s.settings.profile.as_mut().unwrap().confirm
                                }),
                            "confirm-pin",
                            "Confirm PIN",
                        )
                        .w_full(),
                    );
            }
            form = form.child(
                row()
                    .w_full()
                    .gap(u)
                    .child(
                        self.pill("Cancel")
                            .on_press(|s: &mut State| s.settings.profile = None),
                    )
                    .child(
                        self.pill("Save")
                            .fill(self.c.accent)
                            .on_press(State::save_profile),
                    ),
            );
            return self
                .group(
                    if f.target.is_some() {
                        "Edit profile"
                    } else {
                        "New profile"
                    },
                    form,
                )
                .key("profile-form");
        }
        let mut rows = col();
        for (index, profile) in self.m.profiles.profiles.iter().enumerate() {
            let target = profile.clone();
            let mut controls = row().gap(0.5 * self.u);
            if profile.locked {
                controls =
                    controls.child(self.pill("Manage subscription").on_press(|s: &mut State| {
                        s.external("https://www.stremio.com/acc-settings")
                    }));
            } else {
                controls = controls.child(
                    self.pill("Edit")
                        .key(format!("edit-profile-{index}"))
                        .on_press(move |s: &mut State| {
                            s.settings.profile = Some(ProfileForm {
                                target: Some(target.clone()),
                                name: TextEdit::new(&target.name),
                                avatar: target.avatar,
                                gravatar_hash: target
                                    .gravatar
                                    .as_deref()
                                    .and_then(crate::account::gravatar_hash),
                                manage: target.can_manage_addons,
                                ..Default::default()
                            });
                        }),
                );
            }
            if profile.is_master != Some(true) {
                if !profile.locked {
                    controls = controls.child(self.customize_profile(profile, index));
                }
                let id = profile.id.clone();
                let key = format!("delete-profile-{index}");
                let label = format!("Delete {} permanently", profile.name);
                controls = controls.child(
                    self.icon_button("bin", "Delete profile")
                        .key(key.clone())
                        .on_press(move |s: &mut State| {
                            let id = id.clone();
                            s.choices(
                                &key,
                                vec![
                                    super::Choice::new("Cancel", |_| {}),
                                    super::Choice::new(&label, move |s| {
                                        s.core.send(
                                            Field::Profiles,
                                            Action::ProfilesManager(
                                                ActionProfilesManager::DeleteProfile {
                                                    profile_id: id.clone(),
                                                },
                                            ),
                                        );
                                    }),
                                ],
                            );
                        }),
                );
            }
            rows = rows.child(
                self.setting(&profile.name, controls)
                    .key(format!("profile-row-{index}")),
            );
        }
        let count = self.m.profiles.profiles.len();
        if p.has_feature::<Desktop>(|f| count < f.profiles as usize) {
            rows = rows.child(self.setting(
                "New profile",
                self.pill("Add profile").on_press(|s: &mut State| {
                    s.settings.profile = Some(ProfileForm {
                        manage: true,
                        copy: true,
                        ..Default::default()
                    });
                }),
            ));
        }
        rows = rows.child(self.setting("Copy a library and addons", self.begin_import()));
        let lock = self.options(
            "profile-lock",
            "Lock profiles",
            p.settings.profile_lock_timeout,
            vec![
                (Some(0), "On restart".into()),
                (Some(300_000), "5 minutes".into()),
                (Some(600_000), "10 minutes".into()),
                (Some(900_000), "15 minutes".into()),
                (Some(1_800_000), "30 minutes".into()),
                (Some(3_600_000), "1 hour".into()),
                (Some(86_400_000), "24 hours".into()),
                (None, "Never".into()),
            ],
            |s, v| s.profile_lock_timeout = v,
        );
        self.groups()
            .key("managed-profiles")
            .child(self.group("Profiles", rows))
            .child(self.group("Security", col().child(lock)))
            .child(
                self.pill("Switch profile")
                    .self_start()
                    .on_press(|s: &mut State| s.go(Page::Profiles)),
            )
    }

    pub(super) fn integrations(&self) -> El {
        let profile = &self.m.ctx.profile;
        let Some(auth) = &profile.auth else {
            return self.group(
                "",
                col().child(
                    self.setting(
                        "Sign in to connect Trakt and your calendar",
                        self.pill("Log in")
                            .fill(self.c.accent)
                            .on_press(|s: &mut State| s.go(Page::Login)),
                    ),
                ),
            );
        };
        let connected = profile.has_trakt::<Desktop>();
        let pending = self.s.settings.trakt.is_some();
        let user = auth.user.id.to_string();
        let url = format!("https://www.strem.io/calendar/{user}.ics");
        let label = if connected {
            "Disconnect"
        } else if pending {
            "Cancel"
        } else {
            "Connect"
        };
        let connect = self
            .pill(label)
            .key("trakt")
            .on_press(move |s: &mut State| {
                if connected {
                    s.core.account(ActionCtx::LogoutTrakt);
                } else if pending {
                    s.settings.trakt = None;
                } else {
                    s.external(&format!("https://www.strem.io/trakt/auth/{user}"));
                    let now = Instant::now();
                    s.settings.trakt = Some((now, now + Duration::from_secs(5)));
                }
            });
        self.group(
            "",
            col().child(self.setting("Trakt", connect)).child(
                self.setting(
                    "Subscribe to calendar",
                    self.pill("Subscribe")
                        .on_press(move |s: &mut State| s.external(&url)),
                ),
            ),
        )
    }

    fn help_link(&self, title: &str, url: &'static str) -> El {
        let u = self.u;
        super::button(self.tr(title))
            .w_full()
            .min_h(3.5 * u)
            .px(1.25 * u)
            .py(0.4 * u)
            .gap(u)
            .hover(self.c.surface)
            .radius(0.75 * u)
            .child(self.label(title, 1., 500.).wrap().w(0.).grow(1.))
            .child(self.icon("open-in-browser", 1.25, self.c.muted))
            .on_press(move |s: &mut State| s.external(url))
    }

    pub(super) fn help_settings(&self) -> El {
        let u = self.u;
        let mut legal = col();
        for (i, (name, link)) in [
            ("Terms of Service", "https://www.stremio.com/tos"),
            ("Privacy Policy", "https://www.stremio.com/privacy"),
            ("Stremio Core", "https://github.com/Stremio/stremio-core"),
            ("Rune", "https://github.com/anomalyco/rune"),
            ("Stremio Service", "https://www.stremio.com/downloads"),
            (
                "Big Buck Bunny © 2008 Blender Foundation · CC BY 3.0",
                "https://peach.blender.org/about/",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            if i > 0 {
                legal = legal.child(self.setting_divider());
            }
            legal = legal.child(self.help_link(name, link));
        }
        let version = env!("CARGO_PKG_VERSION");
        let build = format!(
            "Linux {} · {}",
            std::env::consts::ARCH,
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
        );
        let details = format!("Stremio Rune {version} / {build} / libmpv");
        let info = |label: &str, value: &str| {
            self.setting(label, self.txt(value, 1., 400.).color(self.c.muted))
                .min_h(3.25 * u)
                .py(0.4 * u)
        };
        let about = col()
            .child(info("App Version", version))
            .child(self.setting_divider())
            .child(info("Build", &build))
            .child(self.setting_divider())
            .child(
                row()
                    .w_full()
                    .min_h(3.75 * u)
                    .pt(0.5 * u)
                    .pb(0.75 * u)
                    .px(1.25 * u)
                    .justify_end()
                    .child(self.pill("Copy details").h(2.75 * u).px(1.25 * u).on_press(
                        move |s: &mut State, tx: &mut Tx| {
                            tx.copy(details.clone());
                            s.tell("Copied");
                        },
                    )),
            );
        self.groups()
            .child(self.group("Help", self.help_link("Contact support", "https://stremio.zendesk.com/hc/en-us")))
            .child(self.group("About Stremio Rune", about))
            .child(self.group("Legal and source", legal))
            .child(self.paragraph("Independent Linux desktop client. Stremio accounts, addons and streams are provided by their respective services.", 1., 1.55)
                .color(self.c.muted))
            .child(self.pill("Shortcuts").self_start()
                .on_press(|s: &mut State| s.settings_tab(Tab::Shortcuts)))
    }
}

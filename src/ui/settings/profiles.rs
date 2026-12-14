//! Primary account tools. A sub-profile has its own add-on collection and
//! catalog preferences. Its data must never fall back to the primary collection.
use super::{Choice, Ui};
use crate::{
    State,
    account::{Provider, Purpose},
    engine::{Desktop, Field, Models},
    ui::addons::{addon_link, receives_watch_activity, redact},
};
use rune::{El, SecretInput, TextEdit, TextStyle, col, row, secret_input, text_input};
use stremio_core::{
    models::{addon_details, common::Loadable},
    runtime::msg::{Action, ActionLoad, ActionProfilesManager, ImportAccountTarget},
    types::{
        addon::Descriptor,
        api::AuthRequest,
        profile::{UserId, UserProfile},
    },
};
use url::Url;

#[derive(Default)]
pub(super) struct Manager {
    selected: Option<UserId>,
    link: TextEdit,
    preview: Option<Url>,
    trusted: bool,
    import: Option<Destination>,
    name: TextEdit,
    email: TextEdit,
    password: SecretInput,
    consent: bool,
    message: Option<String>,
}

#[derive(Clone)]
enum Destination {
    Existing(UserId),
    New,
}

fn primary(m: &Models) -> bool {
    let p = &m.ctx.profile;
    p.auth.as_ref().is_some_and(|a| a.user.is_master_account())
        && p.has_feature::<Desktop>(|f| f.profiles > 1)
}

impl State {
    pub(super) fn manages_profile(&self, model: &Models, id: &UserId) -> bool {
        primary(model)
            && self.settings.manager.selected.as_ref() == Some(id)
            && model.profiles.profiles.iter().any(|p| {
                p.id == *id && !p.locked && p.is_master == Some(false) && p.addons.is_some()
            })
    }

    fn profile_preview(&mut self, transport_url: Url) {
        let form = &mut self.settings.manager;
        form.link.clear();
        form.trusted = false;
        form.preview = Some(transport_url.clone());
        self.core.send(Field::Addon, Action::Unload);
        self.core.load(
            Field::Addon,
            ActionLoad::AddonDetails(addon_details::Selected { transport_url }),
        );
    }

    fn enter_profile_addon(&mut self) {
        if let Some(url) = addon_link(&self.settings.manager.link.text) {
            self.profile_preview(url);
        } else {
            self.tell("Enter a valid addon URL.");
        }
    }

    fn close_profile_preview(&mut self) {
        if self.settings.manager.preview.take().is_some() {
            self.core.send(Field::Addon, Action::Unload);
        }
        self.settings.manager.trusted = false;
    }

    fn change_profile_addon(&mut self, profile_id: UserId, addon: Descriptor, install: bool) {
        let model = self.core.read();
        if !self.manages_profile(&model, &profile_id) {
            return;
        }
        let local = model
            .profiles
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .and_then(|p| p.addons.as_ref())
            .and_then(|addons| {
                addons
                    .iter()
                    .find(|a| a.transport_url == addon.transport_url)
            });
        let action = if install {
            let form = &self.settings.manager;
            if local.is_some()
                || form.preview.as_ref() != Some(&addon.transport_url)
                || addon.manifest.behavior_hints.configuration_required
                || (receives_watch_activity(&addon.manifest) && !form.trusted)
            {
                return;
            }
            ActionProfilesManager::InstallAddonForProfile { profile_id, addon }
        } else {
            let Some(addon) = local.filter(|a| !a.flags.protected).cloned() else {
                return;
            };
            ActionProfilesManager::UninstallAddonForProfile { profile_id, addon }
        };
        drop(model);
        self.close_profile_preview();
        self.core
            .send(Field::Profiles, Action::ProfilesManager(action));
    }

    pub(crate) fn exit_profile_tools(&mut self) -> bool {
        if self.settings.manager.preview.is_some() {
            self.close_profile_preview();
        } else if self.settings.manager.selected.is_some() || self.settings.manager.import.is_some()
        {
            self.settings.manager = Manager::default();
            self.settings.content.cancel_edit();
        } else if self.settings.profile.take().is_none() {
            return false;
        }
        true
    }

    fn import_target(&mut self) -> Option<ImportAccountTarget> {
        let model = self.core.read();
        if !primary(&model) || self.settings.importing || !self.settings.manager.consent {
            return None;
        }
        let form = &mut self.settings.manager;
        match form.import.as_ref() {
            Some(Destination::Existing(id))
                if model
                    .profiles
                    .profiles
                    .iter()
                    .any(|p| &p.id == id && !p.locked) =>
            {
                Some(ImportAccountTarget::Existing {
                    profile_id: id.clone(),
                })
            }
            Some(Destination::New)
                if model.ctx.profile.has_feature::<Desktop>(|f| {
                    model.profiles.profiles.len() < f.profiles as usize
                }) =>
            {
                let name = form.name.text.trim();
                if name.is_empty() {
                    form.message = Some("Enter a profile name.".into());
                    return None;
                }
                Some(ImportAccountTarget::New {
                    name: Some(name.to_owned()),
                    pin: None,
                    avatar: None,
                    gravatar_hash: None,
                    can_manage_addons: None,
                })
            }
            _ => {
                form.message = Some("Choose an available profile.".into());
                None
            }
        }
    }

    pub(crate) fn import_provider(&mut self, provider: Provider) {
        if self.import_target().is_some() {
            let form = &mut self.settings.manager;
            form.password.clear_and_hide();
            form.message = None;
            self.provider_login(provider, Purpose::Import);
        }
    }

    fn import_account(&mut self) {
        let form = &mut self.settings.manager;
        let email = form.email.text.trim().to_owned();
        if !email.contains('@') || form.password.is_empty() {
            form.message = Some("Enter the other account's email and password.".into());
            return;
        }
        let source = AuthRequest::Login {
            email,
            password: form.password.expose_secret(str::to_owned),
            facebook: false,
        };
        self.import_credentials(source);
    }

    pub(crate) fn import_credentials(&mut self, source: AuthRequest) {
        let Some(target) = self.import_target() else {
            return;
        };
        let email = match &source {
            AuthRequest::Login { email, .. } | AuthRequest::Apple { email, .. } => email,
            _ => return,
        };
        let form = &mut self.settings.manager;
        if self
            .core
            .read()
            .ctx
            .profile
            .auth
            .as_ref()
            .is_some_and(|a| email.eq_ignore_ascii_case(&a.user.email))
        {
            form.message = Some("Choose a different Stremio account.".into());
            return;
        }
        form.password.clear_and_hide();
        form.consent = false;
        form.message = None;
        self.settings.importing = true;
        self.core.send(
            Field::Profiles,
            Action::ProfilesManager(ActionProfilesManager::ImportAccount { source, target }),
        );
    }

    pub(crate) fn import_result(&mut self, result: Result<String, String>) {
        if !std::mem::take(&mut self.settings.importing) {
            return;
        }
        match result {
            Ok(summary) => {
                self.settings.manager = Manager::default();
                self.tell(summary);
                self.reload_profiles();
            }
            Err(error) if self.settings.manager.import.is_some() => {
                self.settings.manager.message = Some(error);
            }
            Err(error) => self.tell(error),
        }
    }

    fn reload_profiles(&self) {
        self.core.send(Field::Profiles, Action::Unload);
        self.core
            .load(Field::Profiles, ActionLoad::ProfilesManager(None));
    }
}

impl Ui<'_> {
    pub(super) fn profile_tools(&self) -> Option<El> {
        if !primary(self.m) {
            return Some(self.label("Access denied", 1., 500.));
        }
        if self.s.settings.importing {
            return Some(self.label("Importing account…", 1.1, 500.).key("importing"));
        }
        let data = &self.s.settings.manager;
        if let Some(target) = &data.import {
            return Some(self.import_form(target).key("account-import"));
        }
        let selected = data.selected.as_ref()?;
        let profile = self.m.profiles.profiles.iter().find(|p| &p.id == selected);
        let close = self
            .pill("Done")
            .key("profile-done")
            .on_press(|s: &mut State| {
                s.close_profile_preview();
                s.exit_profile_tools();
            });
        let mut groups = self
            .groups()
            .key("profile-customization")
            .child(self.setting(profile.map_or("Profile", |p| &p.name), close));
        let Some(profile) = profile.filter(|p| p.is_master == Some(false)) else {
            return Some(groups);
        };
        let Some(addons) = profile.addons.as_ref() else {
            return Some(
                groups.child(
                    self.setting(
                        "Waiting for profile data",
                        self.pill("Reload")
                            .on_press(|s: &mut State| s.reload_profiles()),
                    ),
                ),
            );
        };
        let mut rows = col();
        if let Some(url) = &data.preview {
            rows = rows.child(
                self.profile_addon_preview(profile, addons, url)
                    .key("profile-preview-details"),
            );
        } else {
            let mut choices = Vec::new();
            for addon in &self.m.ctx.profile.addons {
                let url = addon.transport_url.clone();
                if !addons.iter().any(|a| a.transport_url == url) {
                    choices.push(Choice::new(&addon.manifest.name, move |s| {
                        s.profile_preview(url.clone())
                    }));
                }
            }
            if !choices.is_empty() {
                rows = rows.child(self.setting(
                    "From my addons",
                    self.dropdown("profile-copy", "Choose addon", choices),
                ));
            }
            rows = rows.child(
                row()
                    .padding(self.u)
                    .w_full()
                    .gap(self.u)
                    .center_y()
                    .child(
                        self.field(
                            text_input(&data.link, TextStyle::new(self.u, 400.))
                                .single_line()
                                .on_edit(|s: &mut State| &mut s.settings.manager.link)
                                .on_submit(|s: &mut State, _| s.enter_profile_addon()),
                            "profile-url",
                            "Paste addon URL",
                        )
                        .w(0.)
                        .grow(1.),
                    )
                    .child(
                        self.pill("Preview")
                            .key("profile-preview")
                            .on_press(State::enter_profile_addon),
                    ),
            );
        }
        for (i, addon) in addons.iter().enumerate() {
            let mut controls = row();
            if !addon.flags.protected {
                let anchor = format!("profile-uninstall-{i}");
                let target = profile.id.clone();
                let addon = addon.clone();
                controls = controls.child(self.pill("Uninstall").key(anchor.clone()).on_press(
                    move |s: &mut State| {
                        let (id, item) = (target.clone(), addon.clone());
                        s.choices(
                            &anchor,
                            vec![
                                Choice::new("Cancel", |_| {}),
                                Choice::new("Uninstall", move |s| {
                                    s.change_profile_addon(id.clone(), item.clone(), false)
                                }),
                            ],
                        );
                    },
                ));
            }
            rows = rows.child(
                self.setting(&addon.manifest.name, controls)
                    .key(format!("managed-addon-{i}")),
            );
        }
        groups = groups.child(self.group("Addons", rows));
        if self
            .m
            .ctx
            .profile
            .has_feature::<Desktop>(|f| f.catalog_weights)
        {
            groups = groups.child(self.catalog_options(Some(profile)));
        }
        Some(groups)
    }

    pub(super) fn customize_profile(&self, profile: &UserProfile, i: usize) -> El {
        let id = profile.id.clone();
        self.icon_button("grid", "Customize profile")
            .key(format!("customize-{i}"))
            .on_press(move |s: &mut State| {
                s.settings.content.cancel_edit();
                s.settings.manager.selected = Some(id.clone());
            })
    }

    fn profile_addon_preview(&self, profile: &UserProfile, addons: &[Descriptor], url: &Url) -> El {
        let form = &self.s.settings.manager;
        let mut details = col().padding(self.u).gap(self.u).w_full().child(
            self.txt(redact(url), 0.9, 400.)
                .color(self.c.muted)
                .truncate(),
        );
        let mut buttons = row().gap(self.u).child(
            self.pill("Cancel")
                .key("profile-addon-cancel")
                .on_press(State::close_profile_preview),
        );
        let content = self.m.addon.remote_addon.as_ref().map(|r| &r.content);
        match content {
            Some(Loadable::Ready(addon)) if &addon.transport_url == url => {
                details = details.child(self.txt(&addon.manifest.name, 1.15, 600.).wrap());
                if let Some(description) = &addon.manifest.description {
                    details = details.child(self.txt(description, 1., 400.).wrap());
                }
                if addons.iter().any(|a| a.transport_url == *url) {
                    details = details.child(self.label("Already installed", 1., 500.));
                } else if addon.manifest.behavior_hints.configuration_required {
                    details = details.child(self.label(
                        "Configure this addon before installing it.",
                        1.,
                        500.,
                    ));
                } else {
                    let trust = receives_watch_activity(&addon.manifest);
                    if trust {
                        details = details.child(
                            self.checkbox(
                                "I trust this addon with my watch activity",
                                form.trusted,
                            )
                            .key("profile-addon-trust")
                            .on_press(|s: &mut State| s.settings.manager.trusted ^= true),
                        );
                    }
                    let (id, item) = (profile.id.clone(), addon.clone());
                    let disabled = trust && !form.trusted;
                    buttons = buttons.child(
                        self.pill("Install")
                            .key("profile-install")
                            .fill(self.c.green)
                            .disabled(disabled)
                            .opacity(if disabled { 0.45 } else { 1. })
                            .on_press(move |s: &mut State| {
                                s.change_profile_addon(id.clone(), item.clone(), true)
                            }),
                    );
                }
            }
            Some(Loadable::Err(_)) => {
                let retry = url.clone();
                details = details.child(self.label("Could not load this addon.", 1., 500.));
                buttons = buttons.child(
                    self.pill("Retry")
                        .key("profile-preview-retry")
                        .on_press(move |s: &mut State| s.profile_preview(retry.clone())),
                );
            }
            _ => details = details.child(self.label("Loading…", 1., 500.)),
        }
        details.child(buttons)
    }

    pub(super) fn begin_import(&self) -> El {
        let initial = self
            .m
            .profiles
            .profiles
            .iter()
            .find(|p| !p.locked && p.is_master == Some(true))
            .map(|p| Destination::Existing(p.id.clone()))
            .unwrap_or(Destination::New);
        self.pill("Import account")
            .key("begin-import")
            .on_press(move |s: &mut State| {
                s.settings.manager = Manager {
                    import: Some(initial.clone()),
                    ..Default::default()
                };
            })
    }

    fn import_form(&self, target: &Destination) -> El {
        if self.s.account.provider.is_some() {
            return self.group("Import account", self.provider_waiting());
        }
        let u = self.u;
        let data = &self.s.settings.manager;
        let mut choices = Vec::new();
        let mut name = "Choose profile";
        for profile in self.m.profiles.profiles.iter().filter(|p| !p.locked) {
            let id = profile.id.clone();
            let active = matches!(target, Destination::Existing(selected) if *selected == id);
            if active {
                name = &profile.name;
            }
            choices.push(
                Choice::new(&profile.name, move |s| {
                    s.settings.manager.import = Some(Destination::Existing(id.clone()));
                    s.settings.manager.consent = false;
                })
                .checked(active),
            );
        }
        let new = matches!(target, Destination::New);
        if self
            .m
            .ctx
            .profile
            .has_feature::<Desktop>(|f| self.m.profiles.profiles.len() < f.profiles as usize)
        {
            if new {
                name = "New profile";
            }
            choices.push(
                Choice::new("New profile", |s| {
                    s.settings.manager.import = Some(Destination::New);
                    s.settings.manager.consent = false;
                })
                .checked(new),
            );
        }
        let mut form = col()
            .gap(u)
            .padding(1.25 * u)
            .child(self.setting("Import into", self.dropdown("import-target", name, choices)));
        if new {
            form = form.child(
                self.field(
                    text_input(&data.name, TextStyle::new(u, 400.))
                        .single_line()
                        .on_edit(|s: &mut State| &mut s.settings.manager.name),
                    "import-name",
                    "Profile name",
                )
                .w_full(),
            );
        }
        form = form
            .child(self.label("Sign in to the Stremio account you want to import. Its library and configured addons will be copied into the selected profile.", 1., 400.).wrap())
            .child(self.field(text_input(&data.email, TextStyle::new(u, 400.)).single_line()
                .on_edit(|s: &mut State| &mut s.settings.manager.email), "import-email", "Email").w_full())
            .child(self.field(secret_input(&data.password, TextStyle::new(u, 400.)).single_line()
                .on_secret_edit(|s: &mut State| &mut s.settings.manager.password), "import-password", "Password").w_full())
            .child(self.checkbox("I want to import my library and addons into this profile", data.consent)
                .key("import-consent").on_press(|s: &mut State| s.settings.manager.consent ^= true));
        if data.consent {
            form = form.child(
                col()
                    .key("import-providers")
                    .w_full()
                    .gap(u)
                    .max_w(26. * u)
                    .child(self.provider_button(Provider::Facebook, Purpose::Import))
                    .child(self.provider_button(Provider::Apple, Purpose::Import)),
            );
        }
        if let Some(message) = &data.message {
            form = form.child(
                self.txt(message, 1., 500.)
                    .key("import-message")
                    .color(self.c.danger)
                    .wrap(),
            );
        }
        self.group(
            "Import account",
            form.child(
                row()
                    .gap(u)
                    .child(
                        self.pill("Cancel")
                            .key("cancel-import")
                            .on_press(|s: &mut State| {
                                s.exit_profile_tools();
                            }),
                    )
                    .child(
                        self.pill("Import")
                            .key("confirm-import")
                            .fill(self.c.accent)
                            .disabled(!data.consent)
                            .opacity(if data.consent { 1. } else { 0.45 })
                            .on_press(State::import_account),
                    ),
            ),
        )
    }
}

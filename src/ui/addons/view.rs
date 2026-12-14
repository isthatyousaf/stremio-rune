use rune::{Align, Color, El, ScrollSpec, SurfaceFit, TextStyle, Tx, col, el, row, text_input};
use stremio_core::{
    models::common::{Loadable, ResourceError},
    runtime::{EnvError, msg::ActionCtx},
    types::addon::Descriptor,
};
use url::Url;

use super::{
    Overlay, all_profiles_available, can_manage, catalog_label, configure_link, joined,
    matches_query, permits, receives_watch_activity, redact, type_label,
};
use crate::{
    State,
    ui::{Choice, Ui, button, capitalized, scroll},
};

const DENIED: &str = "This profile doesn't have permission to manage addons. Ask the account owner to enable \
    “Allow profile to manage addons” for this profile in Manage Profiles.";
const WATCH_WARNING: &str = "This addon receives your watch activity: what you play, pause and stop, and what you add \
    to, remove from or mark as watched in your library. Only install it if you trust it.";
const DISCLAIMER: &str = "Using third-party addons will always be subject to your responsibility and the governing law \
    of the jurisdiction you are located.";

/// Which list the page shows, as upstream picks it: installed first, then a remote catalog.
enum Listing<'a> {
    Installed(Vec<&'a Descriptor>),
    Loading,
    Failed(&'static str),
    Remote {
        items: Vec<&'a Descriptor>,
        loading: bool,
        more: bool,
    },
}

fn name(addon: &Descriptor) -> &str {
    if addon.manifest.name.is_empty() {
        &addon.manifest.id
    } else {
        &addon.manifest.name
    }
}

impl Ui<'_> {
    pub(in crate::ui) fn addons(&self) -> El {
        let u = self.u;
        if !can_manage(&self.m.ctx.profile) {
            return self.empty(DENIED, "empty.png");
        }
        let mut page = col()
            .key("addons")
            .w_full()
            .h_full()
            .min_h(0.)
            .child(self.addons_toolbar());
        if self.s.core.addons_loading() {
            page = page.child(
                row()
                    .key("addons-syncing")
                    .mx(1.5 * u)
                    .mb(u)
                    .padding(u)
                    .gap(u)
                    .radius(0.75 * u)
                    .center_y()
                    .fill(self.c.surface)
                    .child(
                        self.label("Syncing addons for this profile…", 1., 500.)
                            .wrap()
                            .grow(1.)
                            .shrink(),
                    ),
            );
        } else if self.addons_locked() {
            page = page.child(row().key("addons-locked").mx(1.5*u).mb(u).padding(u).gap(u).radius(0.75*u).center_y()
                .fill(self.c.surface)
                .child(self.icon("warning",1.4,self.c.danger))
                .child(self.label("Syncing installed addons from your account failed. Changes are paused until it works.",1.,500.)
                    .wrap().grow(1.).shrink())
                .child(self.pill("Retry").key("addons-sync").on_press(State::sync_addons)));
        } else if self.s.core.addons_unsaved() && self.m.ctx.profile.auth.is_some() {
            page = page.child(
                row().key("addons-unsaved").mx(1.5 * u).mb(u).padding(u).gap(u).radius(0.75 * u).center_y()
                    .fill(self.c.surface)
                    .child(self.icon("warning", 1.4, self.c.danger))
                    .child(self.label("This profile has unconfirmed addon changes. Save them or use the server list.", 1., 500.)
                        .wrap().grow(1.).shrink())
                    .child(self.pill("Resolve").key("resolve-addons")
                        .disabled(!self.s.core.can_resolve_addons())
                        .on_press(|s: &mut State| s.choices("resolve-addons", vec![
                            Choice::new("Cancel", |_| {}),
                            Choice::new("Save changes to this profile", |s| {
                                if s.core.can_resolve_addons() {
                                    s.core.account(ActionCtx::PushAddonsToAPI);
                                }
                            }),
                            Choice::new("Discard local edits", |s| {
                                s.core.discard_addon_changes();
                            }),
                        ]))),
            );
        }
        page = page.child(self.addons_list());
        if let Some(overlay) = &self.s.addons.overlay {
            page = page.child(self.addons_overlay(overlay));
        }
        page
    }

    fn addons_locked(&self) -> bool {
        self.m.ctx.profile.addons_locked && self.m.ctx.profile.auth.is_some()
    }

    fn installed_view(&self) -> bool {
        self.m.installed.selected.is_some() || self.m.remote.selected.is_none()
    }

    fn catalog_choice(&self) -> El {
        let installed = self.installed_view();
        let mut label = "Installed".to_owned();
        let mut choices = Vec::new();
        for catalog in &self.m.remote.selectable.catalogs {
            let request = catalog.request.clone();
            let selected = !installed && catalog.selected;
            if selected {
                label = catalog_label(&catalog.catalog);
            }
            choices.push(
                Choice::new(catalog_label(&catalog.catalog), move |s| {
                    s.show_remote(request.clone())
                })
                .checked(selected),
            );
        }
        choices.push(Choice::new("Installed", |s| s.show_installed(None)).checked(installed));
        self.dropdown("addons-catalog", &label, choices)
    }

    fn type_choice(&self) -> El {
        let mut label = "Select type".to_owned();
        let mut choices = Vec::new();
        if self.installed_view() {
            for t in &self.m.installed.selectable.types {
                let title = t
                    .r#type
                    .as_deref()
                    .map_or_else(|| "All".to_owned(), type_label);
                if t.selected {
                    label = title.clone();
                }
                let kind = t.r#type.clone();
                choices.push(
                    Choice::new(title, move |s| s.show_installed(kind.clone())).checked(t.selected),
                );
            }
        } else {
            if let Some(selected) = &self.m.remote.selected {
                label = type_label(&selected.request.path.r#type);
            }
            for t in &self.m.remote.selectable.types {
                let request = t.request.clone();
                choices.push(
                    Choice::new(type_label(&t.r#type), move |s| {
                        s.show_remote(request.clone())
                    })
                    .checked(t.selected),
                );
            }
        }
        self.dropdown("addons-type", &label, choices)
    }

    fn addons_toolbar(&self) -> El {
        let u = self.u;
        let narrow = self.layout_width() <= 640.;
        let mut bar = row().w_full().padding(1.5 * u).gap(1.5 * u).center_y();
        if !narrow {
            bar = bar.child(self.catalog_choice()).child(self.type_choice());
        }
        bar = bar
            .child(el().grow(1.))
            .child(
                button("Add addon")
                    .key("addons-add")
                    .h(3. * u)
                    .px(1.5 * u)
                    .gap(0.5 * u)
                    .radius(3. * u)
                    .fill(self.c.green)
                    .hover(self.c.hover)
                    .child(self.icon("add", 1.2, self.c.fg))
                    .child(self.label("Add addon", 1., 700.))
                    .on_press(|s: &mut State| {
                        s.menu = None;
                        s.addons.overlay = Some(Overlay::Add { error: None });
                    }),
            )
            .child(
                row()
                    .h(3. * u)
                    .w(18. * u)
                    .min_w(8. * u)
                    .shrink()
                    .radius(3. * u)
                    .fill(self.c.surface)
                    .px(1.5 * u)
                    .gap(u)
                    .center_y()
                    .child(
                        text_input(&self.s.addons.query, TextStyle::new(u, 400.))
                            .key("addons-search")
                            .single_line()
                            .role("searchbox")
                            .label(self.tr("Search addons"))
                            .placeholder(self.tr("Search addons"), self.c.muted)
                            .grow(1.)
                            .h_full()
                            .align_y(Align::Center)
                            .color(self.c.fg)
                            .on_edit(|s: &mut State| &mut s.addons.query),
                    )
                    .child(self.icon("search", 1.3, self.c.muted)),
            );
        if narrow {
            bar = bar.child(
                self.icon_button("filters", "All filters")
                    .key("addons-filters")
                    .fill(self.c.surface)
                    .on_press(|s: &mut State| s.addons.overlay = Some(Overlay::Filters)),
            );
        }
        bar
    }

    fn listing(&self) -> Listing<'_> {
        let query = &self.s.addons.query.text;
        if self.installed_view() {
            return Listing::Installed(
                self.m
                    .installed
                    .catalog
                    .iter()
                    .filter(|a| matches_query(a, query))
                    .collect(),
            );
        }
        let pages = &self.m.remote.catalog;
        let mut items = Vec::new();
        let mut loading = pages.is_empty();
        for (i, page) in pages.iter().enumerate() {
            match &page.content {
                Some(Loadable::Ready(list)) => {
                    items.extend(list.iter().filter(|a| matches_query(a, query)))
                }
                Some(Loadable::Err(ResourceError::EmptyContent)) if i == 0 => {
                    return Listing::Failed("No addons in this catalog.");
                }
                Some(Loadable::Err(_)) if i == 0 => {
                    return Listing::Failed(
                        "Could not load addons. Check your connection and try again.",
                    );
                }
                Some(Loadable::Err(_)) => {}
                _ => loading = true,
            }
        }
        if loading && items.is_empty() {
            return Listing::Loading;
        }
        let more = !loading && self.m.remote.selectable.next_page.is_some();
        Listing::Remote {
            items,
            loading,
            more,
        }
    }

    fn addons_list(&self) -> El {
        let u = self.u;
        let message = |text: &str| {
            col()
                .key("addons-message")
                .grow(1.)
                .w_full()
                .center()
                .padding(2. * u)
                .gap(1.5 * u)
                .child(
                    self.label(text, 2., 400.)
                        .align(Align::Center)
                        .wrap()
                        .max_w(self.w * 0.7),
                )
        };
        let mut list = scroll("addons-list").px(1.5 * u).pb(1.5 * u).gap(1.5 * u);
        let placeholders = |mut list: El| {
            for i in 0..6 {
                list = list.child(self.addon_placeholder(i));
            }
            list
        };
        match self.listing() {
            Listing::Installed(items) => {
                if self.m.ctx.profile.addons.is_empty() {
                    return message("No addons were installed!");
                }
                if self.m.installed.catalog.is_empty() {
                    return message("No addons were installed for this type!");
                }
                if items.is_empty() {
                    return message("No addons match your search.");
                }
                for (i, addon) in items.into_iter().enumerate() {
                    list = list.child(self.addon_card(i, addon));
                }
            }
            Listing::Loading => list = placeholders(list),
            Listing::Failed(text) => {
                let mut column = message(text);
                if let Some(request) = self.m.remote.selected.as_ref().map(|s| s.request.clone()) {
                    column = column.child(self.pill("Retry").key("addons-retry").on_press(
                        move |s: &mut State| {
                            s.core.send(
                                crate::engine::Field::Remote,
                                stremio_core::runtime::msg::Action::Unload,
                            );
                            s.show_remote(request.clone());
                        },
                    ));
                }
                return column;
            }
            Listing::Remote {
                items,
                loading,
                more,
            } => {
                if items.is_empty() && !loading && !more {
                    return message("No addons match your search.");
                }
                for (i, addon) in items.into_iter().enumerate() {
                    list = list.child(self.addon_card(i, addon));
                }
                if loading {
                    list = placeholders(list);
                }
                if more {
                    list = list.child(
                        row()
                            .key("addons-more-row")
                            .w_full()
                            .center()
                            .child(
                                self.pill("Load more")
                                    .key("addons-more")
                                    .on_press(State::next_addons),
                            )
                            .on_visible(|s: &mut State, visible, tx| {
                                if visible {
                                    s.next_addons();
                                }
                                tx.live_only();
                            }),
                    );
                }
            }
        }
        list
    }

    fn addon_placeholder(&self, i: usize) -> El {
        let u = self.u;
        let bar = |w: f32, h: f32| el().w(w).h(h).radius(0.4 * u).fill(self.c.surface);
        let card = row()
            .key(format!("addon-placeholder-{i}"))
            .w_full()
            .padding(1.5 * u)
            .gap(1.5 * u)
            .radius(u)
            .fill(self.c.surface)
            .clip_rounded(u)
            .child(el().size(8. * u, 8. * u).radius(u).fill(self.c.surface))
            .child(
                col()
                    .grow(1.)
                    .shrink()
                    .min_w(0.)
                    .gap(u)
                    .child(bar(16. * u, 1.6 * u))
                    .child(bar(8. * u, u))
                    .child(bar(24. * u, u)),
            );
        if self.layout_width() <= 640. {
            return card;
        }
        card.child(
            col()
                .w(17. * u)
                .gap(u)
                .child(bar(17. * u, 3.5 * u))
                .child(bar(17. * u, 3.5 * u)),
        )
    }

    fn logo(&self, addon: &Descriptor, size: f32) -> El {
        let side = size * self.u;
        let logo = el().size(side, side).center();
        match addon.manifest.logo.as_ref() {
            Some(url) if !self.s.art.missing(Some(url)) => logo.child(
                self.s
                    .art
                    .picture(Some(url), SurfaceFit::Fit)
                    .size(side - self.u, side - self.u),
            ),
            _ => logo.child(self.icon("addons", size * 0.75, self.c.fg)),
        }
    }

    fn pill_button(&self, key: String, label: &str, primary: bool) -> El {
        let u = self.u;
        let b = button(self.tr(label))
            .key(key)
            .h(3.5 * u)
            .px(u)
            .radius(4. * u)
            .child(self.label(label, 1.1, 700.));
        if primary {
            b.fill(self.c.accent).hover(self.c.hover)
        } else {
            b.border(2., self.c.fg).hover(self.c.surface)
        }
    }

    fn addon_card(&self, i: usize, addon: &Descriptor) -> El {
        let u = self.u;
        let narrow = self.layout_width() <= 640.;
        let m = &addon.manifest;
        let hints = &m.behavior_hints;
        let installed = self
            .m
            .ctx
            .profile
            .addons
            .iter()
            .find(|a| a.transport_url == addon.transport_url);
        let mut info = row()
            .grow(1.)
            .shrink()
            .min_w(0.)
            .px(0.5 * u)
            .flex_wrap()
            .items_start()
            .child(self.txt(name(addon), 1.6, 400.).px(0.5 * u).max_lines(2))
            .child(
                self.txt(format!("v.{}", m.version), 1., 400.)
                    .px(0.5 * u)
                    .mt(0.55 * u)
                    .opacity(0.6),
            );
        if !m.types.is_empty() {
            info = info.child(
                self.txt(
                    joined(
                        &m.types
                            .iter()
                            .map(|kind| capitalized(kind))
                            .collect::<Vec<_>>(),
                    ),
                    1.,
                    400.,
                )
                .w_full()
                .mt(0.5 * u)
                .px(0.5 * u)
                .opacity(0.4)
                .truncate(),
            );
        }
        if let Some(description) = m.description.as_deref().filter(|d| !d.is_empty()) {
            info = info.child(
                self.txt(description, 1., 400.)
                    .mt(0.5 * u)
                    .w_full()
                    .px(0.5 * u)
                    .wrap()
                    .max_lines(6),
            );
        }
        let mut actions = row().gap(u).center_y();
        if hints.configurable && !hints.configuration_required {
            let link = configure_link(&addon.transport_url);
            actions = actions.child(
                button("Configure")
                    .key(format!("addon-{i}-configure"))
                    .help("Configure")
                    .size(3.5 * u, 3.5 * u)
                    .radius(4. * u)
                    .fill(self.c.accent)
                    .hover(self.c.hover)
                    .child(self.icon("settings", 1.6, self.c.fg))
                    .on_press(move |s: &mut State| s.external(&link)),
            );
        }
        let open = addon.transport_url.clone();
        let main = match installed {
            Some(local) if local.flags.protected => self
                .pill_button(format!("addon-{i}-action"), "Uninstall", false)
                .opacity(0.3)
                .disabled(true)
                .help("This addon is protected and can't be uninstalled"),
            Some(_) => {
                let url = open.clone();
                self.pill_button(format!("addon-{i}-action"), "Uninstall", false)
                    .opacity(0.5)
                    .on_press(move |s: &mut State| s.open_addon(url.clone()))
            }
            None if hints.configuration_required => {
                let link = configure_link(&addon.transport_url);
                self.pill_button(format!("addon-{i}-action"), "Configure", true)
                    .on_press(move |s: &mut State| s.external(&link))
            }
            None => {
                let url = open.clone();
                self.pill_button(format!("addon-{i}-action"), "Install", true)
                    .on_press(move |s: &mut State| s.open_addon(url.clone()))
            }
        };
        actions = actions.child(main.grow(1.));
        let shared = addon.clone();
        let mut share = button("Share addon")
            .key(format!("addon-{i}-share"))
            .h(3.5 * u)
            .px(u)
            .gap(u)
            .radius(4. * u)
            .hover(self.c.surface)
            .child(self.icon("share", 1.5, self.c.fg))
            .on_press(move |s: &mut State| {
                s.addons.overlay = Some(Overlay::Share(Box::new(shared.clone())))
            });
        if !narrow {
            share = share.child(self.label("Share addon", 1.1, 700.));
        }
        let buttons = if narrow {
            row()
                .w_full()
                .mt(u)
                .gap(u)
                .center_y()
                .child(actions.grow(1.))
                .child(share)
        } else {
            col()
                .w(17. * u)
                .gap(u)
                .child(actions.w_full())
                .child(share.w_full())
        };
        let mut card = button(name(addon))
            .key(format!("addon-{i}"))
            .w_full()
            .padding(1.5 * u + (0.15 * u).floor())
            .radius(u)
            .items_start()
            .fill(self.c.surface)
            .hover(self.c.surface)
            .on_press(move |s: &mut State| s.open_addon(open.clone()));
        if narrow {
            card = card.flex_wrap();
        }
        card.child(self.logo(addon, 8.)).child(info).child(buttons)
    }

    /// A dialog over the whole window, laid out as upstream's ModalDialog.
    fn dialog(
        &self,
        key: &str,
        title: &str,
        body: El,
        buttons: Vec<El>,
        background: Option<&Url>,
    ) -> El {
        let u = self.u;
        let mut panel = col()
            .key(key.to_owned())
            .w((36. * u).min(self.w - 4. * u))
            .max_h(self.h - 4. * u)
            .padding(2. * u)
            .gap(1.5 * u)
            .radius(u)
            .fill(self.c.popup)
            .clip_rounded(u)
            .shadow(8., 32., Color::srgb(0).alpha(0.5))
            .directional_focus()
            .modal(true, |s: &mut State| {
                s.close_addon_overlay();
            });
        if background.is_some() {
            panel = panel.child(
                self.s
                    .art
                    .picture(background, SurfaceFit::Fill)
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .opacity(0.12),
            );
        }
        panel = panel
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(self.label(title, 1.5, 600.).grow(1.).truncate())
                    .child(
                        self.icon_button("close", "Close")
                            .key("addon-close")
                            .on_press(|s: &mut State| {
                                s.close_addon_overlay();
                            }),
                    ),
            )
            .child(
                col()
                    .w_full()
                    .min_h(0.)
                    .shrink()
                    .gap(u)
                    .scroll(ScrollSpec::default())
                    .child(body),
            );
        if !buttons.is_empty() {
            let mut actions = row().w_full().gap(u).flex_wrap();
            for b in buttons {
                actions = actions.child(b.grow(1.));
            }
            panel = panel.child(actions);
        }
        // Step out of the shell's content column so the dialog dims the whole window.
        el().absolute(-self.rail_width(), -self.bar_height())
            .size(self.w, self.h)
            .center()
            .fill(Color::srgb(0).alpha(0.6))
            .child(panel)
    }

    fn action(&self, key: &str, label: &str, primary: bool) -> El {
        let u = self.u;
        let b = button(self.tr(label))
            .key(key.to_owned())
            .h(3.5 * u)
            .px(1.5 * u)
            .radius(3.5 * u)
            .child(self.label(label, 1.1, 700.));
        if primary {
            b.fill(self.c.accent).hover(self.c.hover)
        } else {
            b.fill(self.c.surface).hover(self.c.hover)
        }
    }

    fn addons_overlay(&self, overlay: &Overlay) -> El {
        let u = self.u;
        match overlay {
            Overlay::Add { error } => {
                let mut body = col().w_full().gap(u)
                    .child(self.label("You can add an addon via an external link, which will appear under Installed addons.",1.,400.).wrap())
                    .child(self.field(text_input(&self.s.addons.url, TextStyle::new(u,400.)).single_line().autofocus()
                        .on_edit(|s: &mut State| &mut s.addons.url)
                        .on_submit(|s: &mut State, _| s.submit_addon_url()), "addon-url", "Paste addon URL").w_full());
                if let Some(error) = error {
                    body = body.child(self.txt(error, 1., 500.).color(self.c.danger));
                }
                self.dialog(
                    "addon-add",
                    "Add addon",
                    body,
                    vec![
                        self.action("addon-cancel", "Cancel", false)
                            .on_press(|s: &mut State| {
                                s.close_addon_overlay();
                            }),
                        self.action("addon-submit", "Add", true)
                            .on_press(State::submit_addon_url),
                    ],
                    None,
                )
            }
            Overlay::Filters => self.dialog(
                "addon-filters",
                "Addons filters",
                col()
                    .w_full()
                    .gap(u)
                    .child(self.catalog_choice().w_full())
                    .child(self.type_choice().w_full()),
                vec![],
                None,
            ),
            Overlay::Share(addon) => {
                let url = addon.transport_url.to_string();
                let shown = redact(&addon.transport_url);
                let configured = shown != url;
                let mut body = col()
                    .w_full()
                    .gap(1.5 * u)
                    .child(
                        row()
                            .gap(1.5 * u)
                            .center_y()
                            .child(self.logo(addon, 5.))
                            .child(self.txt(name(addon), 1.4, 600.).grow(1.).shrink().wrap())
                            .child(
                                self.txt(format!("v.{}", addon.manifest.version), 1., 400.)
                                    .opacity(0.6),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .gap(u)
                            .center_y()
                            .pl(u)
                            .radius(0.75 * u)
                            .fill(self.c.surface)
                            .child(self.txt(shown, 1., 400.).grow(1.).shrink().truncate())
                            .child(self.action("addon-copy", "Copy", true).on_press(
                                move |s: &mut State, tx: &mut Tx| {
                                    tx.copy(url.clone());
                                    s.tell("Addon link copied");
                                },
                            )),
                    );
                if configured {
                    body = body.child(self.txt("Copy includes the full configured URL. Anyone with this link may gain access to your service.", 1., 500.)
                        .key("addon-share-warning").role("alert").wrap().w_full());
                }
                self.dialog("addon-share", "Share addon", body, vec![], None)
            }
            Overlay::Details {
                all_profiles,
                trusted,
            } => self.details(*all_profiles, *trusted),
        }
    }

    fn details(&self, all_profiles: bool, trusted: bool) -> El {
        let u = self.u;
        let d = &self.m.addon;
        let local = d.local_addon.as_ref();
        let content = d.remote_addon.as_ref().map(|r| &r.content);
        let remote = match content {
            Some(Loadable::Ready(addon)) => Some(addon),
            _ => None,
        };
        let origin = d
            .selected
            .as_ref()
            .map(|s| s.transport_url.origin().ascii_serialization())
            .unwrap_or_default();
        let cancel = || {
            self.action("addon-cancel", "Cancel", false)
                .on_press(|s: &mut State| {
                    s.close_addon_overlay();
                })
        };
        let notice = |text: String| {
            col()
                .key("addon-loading")
                .w_full()
                .py(2. * u)
                .center()
                .child(self.txt(text, 1.2, 500.).align(Align::Center).wrap())
        };
        let addon = match (content, remote.or(local)) {
            _ if d.selected.is_none() => {
                return self.dialog(
                    "addon-details",
                    "Stremio Addon",
                    notice("Loading addon manifest".into()),
                    vec![cancel()],
                    None,
                );
            }
            (None | Some(Loadable::Loading), _) => {
                return self.dialog(
                    "addon-details",
                    "Stremio Addon",
                    notice(format!("Loading addon manifest from {origin}")),
                    vec![cancel()],
                    None,
                );
            }
            (Some(Loadable::Err(error)), None) => {
                let reason = match error {
                    EnvError::Fetch(message) => message.clone(),
                    EnvError::Serde(_) => "The address did not return an addon manifest.".into(),
                    error => error.message(),
                };
                let failed = col()
                    .key("addon-failed")
                    .w_full()
                    .gap(u)
                    .py(u)
                    .items_center()
                    .child(
                        self.txt(
                            format!("Failed to get addon manifest from {origin}"),
                            1.2,
                            500.,
                        )
                        .align(Align::Center)
                        .wrap(),
                    )
                    .child(
                        self.txt(reason, 1., 400.)
                            .color(self.c.muted)
                            .align(Align::Center)
                            .wrap(),
                    );
                return self.dialog(
                    "addon-details",
                    "Stremio Addon",
                    failed,
                    vec![
                        cancel(),
                        self.action("addon-retry", "Retry", true)
                            .on_press(State::retry_addon),
                    ],
                    None,
                );
            }
            (Some(Loadable::Ready(addon)), _) | (_, Some(addon)) => addon,
        };
        let p = permits(local, remote);
        let m = &addon.manifest;
        let section = |head: &str, value: String| {
            row()
                .w_full()
                .gap(0.5 * u)
                .flex_wrap()
                .child(self.txt(head, 1., 600.))
                .child(
                    self.txt(value, 1., 400.)
                        .color(self.c.muted)
                        .wrap()
                        .shrink(),
                )
        };
        let mut info = col().key("addon-info").w_full().gap(1.2 * u).child(
            row()
                .gap(1.5 * u)
                .center_y()
                .child(self.logo(addon, 5.))
                .child(
                    col()
                        .grow(1.)
                        .shrink()
                        .gap(0.3 * u)
                        .child(self.txt(name(addon), 1.6, 600.).wrap())
                        .child(self.txt(format!("v.{}", m.version), 1., 400.).opacity(0.6)),
                ),
        );
        if let Some(description) = m.description.as_deref().filter(|d| !d.is_empty()) {
            info = info.child(self.txt(description, 1., 400.).wrap());
        }
        info = info.child(section("URL:", redact(&addon.transport_url)));
        if !m.types.is_empty() {
            info = info.child(section("Supported types:", joined(&m.types)));
        }
        if receives_watch_activity(m) {
            info = info.child(
                row()
                    .w_full()
                    .gap(u)
                    .padding(u)
                    .radius(0.75 * u)
                    .fill(self.c.surface)
                    .items_start()
                    .child(self.icon("eye", 1.5, self.c.fg))
                    .child(self.txt(WATCH_WARNING, 1., 400.).wrap().grow(1.).shrink()),
            );
        }
        if !addon.flags.official {
            info = info.child(self.txt(DISCLAIMER, 0.9, 400.).color(self.c.muted).wrap());
        }
        if local.is_some() && remote.is_none() {
            info = info.child(
                self.label(
                    "The latest manifest could not be loaded. Showing the installed version.",
                    0.9,
                    500.,
                )
                .color(self.c.danger)
                .wrap(),
            );
        }
        if p.protected {
            info = info.child(
                self.label(
                    "This addon is protected and can't be uninstalled.",
                    0.9,
                    500.,
                )
                .color(self.c.muted),
            );
        }
        let unresolved = self.s.core.addons_unsaved();
        let locked = self.addons_locked() || self.s.core.addons_loading() || unresolved;
        if locked {
            info = info.child(
                self.label(
                    if unresolved && !self.addons_locked() {
                        "Resolve your unsaved changes in Addons before editing this profile."
                    } else {
                        "Addon changes are paused until your addons sync from your account."
                    },
                    0.9,
                    500.,
                )
                .color(self.c.danger)
                .wrap(),
            );
        }
        if p.needs_trust && !locked {
            info = info.child(
                self.checkbox("I trust this addon with my watch activity", trusted)
                    .key("addon-trust")
                    .on_press(|s: &mut State| {
                        if let Some(Overlay::Details { trusted, .. }) = &mut s.addons.overlay {
                            *trusted ^= true;
                        }
                    }),
            );
        }
        if all_profiles_available(self.m) && (p.install || p.uninstall) && !locked {
            info = info.child(
                self.checkbox(
                    if p.uninstall {
                        "Uninstall from all profiles"
                    } else {
                        "Apply this change to all profiles"
                    },
                    all_profiles,
                )
                .key("addon-all-profiles")
                .on_press(|s: &mut State| {
                    if let Some(Overlay::Details { all_profiles, .. }) = &mut s.addons.overlay {
                        *all_profiles ^= true;
                    }
                }),
            );
        }
        let blocked = p.needs_trust && !trusted;
        let mut buttons = vec![cancel()];
        if p.configure
            && let Some(selected) = &d.selected
        {
            let link = configure_link(&selected.transport_url);
            buttons.push(self.action("addon-configure", "Configure", false).on_press(
                move |s: &mut State| {
                    s.external(&link);
                    s.close_addon_overlay();
                },
            ));
        }
        if !locked {
            if p.uninstall {
                let local = local.cloned();
                let label = if all_profiles {
                    "Uninstall on all profiles"
                } else {
                    "Uninstall"
                };
                buttons.push(
                    self.action("addon-uninstall", label, false)
                        .border(2., self.c.fg)
                        .on_press(move |s: &mut State| {
                            s.toggle_addon(None, local.clone(), all_profiles)
                        }),
                );
            } else if p.install {
                let remote = remote.cloned();
                let label = if all_profiles {
                    "Install on all profiles"
                } else {
                    "Install"
                };
                let b = self.action("addon-install", label, true);
                buttons.push(if blocked {
                    b.opacity(0.4).disabled(true)
                } else {
                    b.on_press(move |s: &mut State| {
                        s.toggle_addon(remote.clone(), None, all_profiles)
                    })
                });
            }
            if p.upgrade
                && let (Some(remote), Some(local)) = (remote, local)
            {
                let mut upgraded = remote.clone();
                upgraded.flags = local.flags.clone();
                let b = self.action("addon-upgrade", "Upgrade", true);
                buttons.push(if blocked || all_profiles {
                    b.opacity(0.4).disabled(true)
                } else {
                    b.on_press(move |s: &mut State| {
                        s.close_addon_overlay();
                        s.core.account(ActionCtx::UpgradeAddon(upgraded.clone()))
                    })
                });
            }
        }
        let background = remote.and_then(|r| r.manifest.background.as_ref());
        self.dialog("addon-details", "Stremio Addon", info, buttons, background)
    }
}

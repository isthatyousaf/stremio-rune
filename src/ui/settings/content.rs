use super::{Choice, Ui, button};

mod presets;
use crate::{
    State,
    engine::{Desktop, Field},
};
use rune::{El, SurfaceFit, TextEdit, TextStyle, col, el, row, text_input};
use stremio_core::{
    models::common::{
        SPOTLIGHT_CATALOGS_COUNT, board_plan, spotlight_items, spotlight_requests_from_plan,
    },
    runtime::msg::{Action, ActionCtx, ActionProfilesManager},
    types::content_settings::{ContentSettingsGroup, ContentSettingsKey},
    types::profile::{UserId, UserProfile},
};

#[derive(Default)]
pub(super) struct Content {
    group: usize,
    edit: Option<ContentSettingsKey>,
    title: TextEdit,
    preset: presets::Draft,
}

impl Content {
    pub(super) fn cancel_edit(&mut self) {
        self.edit = None;
        self.title.clear();
    }
}

enum Change {
    Position(usize),
    Visibility(bool),
    Title(Option<String>),
}

impl State {
    fn edit_catalog(&self, target: Option<UserId>, key: ContentSettingsKey, change: Change) {
        let model = self.core.read();
        let active = &model.ctx.profile;
        if !active.has_feature::<Desktop>(|f| f.catalog_weights) {
            return;
        }
        let bucket = if let Some(id) = &target {
            if !self.manages_profile(&model, id) {
                return;
            }
            let Some(data) = model
                .profiles
                .profiles
                .iter()
                .find(|profile| profile.id == *id)
                .and_then(|profile| profile.content_settings.as_ref())
            else {
                return;
            };
            data
        } else {
            if !crate::ui::addons::can_manage(active) {
                return;
            }
            &model.ctx.content_settings
        };
        if !bucket.items.contains_key(&key)
            || matches!(change, Change::Position(index) if index >= bucket.items.keys().filter(|k| k.group == key.group).count())
        {
            return;
        }
        drop(model);
        if let Some(profile_id) = target {
            let action = match change {
                Change::Position(position) => {
                    ActionProfilesManager::UpdateContentPositionForProfile {
                        profile_id,
                        key,
                        position,
                    }
                }
                Change::Visibility(state) => {
                    ActionProfilesManager::UpdateContentVisibilityForProfile {
                        profile_id,
                        key,
                        state,
                    }
                }
                Change::Title(title) => ActionProfilesManager::UpdateContentTitleForProfile {
                    profile_id,
                    key,
                    title,
                },
            };
            self.core
                .send(Field::Profiles, Action::ProfilesManager(action));
        } else {
            let action = match change {
                Change::Position(position) => ActionCtx::UpdateContentPosition { key, position },
                Change::Visibility(state) => ActionCtx::UpdateContentVisibility { key, state },
                Change::Title(title) => ActionCtx::UpdateContentTitle { key, title },
            };
            self.core.account(action);
        }
    }
}

impl Ui<'_> {
    pub(super) fn spotlight_settings(&self) -> El {
        let p = &self.m.ctx.profile;
        let plan = board_plan(p, &self.m.ctx.content_settings);
        let spotlight = spotlight_requests_from_plan(p, &plan);
        let u = self.u;
        let mut picks = Vec::new();
        for (_, catalog, request) in &plan {
            let label = format!(
                "{} · {}",
                catalog.name.as_deref().unwrap_or(&catalog.id),
                catalog.r#type
            );
            let selected = spotlight.contains(request);
            let mut updated = spotlight.clone();
            if selected {
                updated.retain(|r| r != request);
            } else {
                updated.push(request.clone());
            }
            picks.push(
                Choice::new(label, move |s| {
                    if updated.len() > SPOTLIGHT_CATALOGS_COUNT {
                        s.tell("Choose up to three catalogs.");
                        return;
                    }
                    s.update_settings(|p| p.board_spotlight.catalogs = updated.clone());
                })
                .checked(selected),
            );
        }
        picks.push(Choice::new("Reset", |s| {
            s.update_settings(|p| p.board_spotlight.catalogs.clear())
        }));

        // Reuse the Board pages, including the default catalog choices while
        // Spotlight is off. Opening Settings should not refetch the catalog.
        let pages = spotlight.iter().filter_map(|request| {
            self.m
                .board
                .spotlight
                .iter()
                .chain(self.m.board.catalogs.iter().filter_map(|c| c.first()))
                .find(|page| &page.request == request)
        });
        let items = spotlight_items(pages);
        let titles = spotlight
            .iter()
            .map(|r| self.catalog_title(r, false))
            .collect::<Vec<_>>()
            .join(", ");
        let mut card = col()
            .key("spotlight-preview")
            .w_full()
            .aspect_ratio(2.5)
            .radius(u)
            .clip_rounded(u)
            .fill(self.c.surface)
            .padding(1.5 * u)
            .gap(0.6 * u);
        if let Some((_, first)) = items.first() {
            card = card
                .child(
                    self.s
                        .art
                        .picture(first.background.as_ref(), SurfaceFit::Fill)
                        .absolute(0., 0.)
                        .w_full()
                        .h_full(),
                )
                .child(el().absolute(0., 0.).w_full().h_full().linear_gradient(
                    std::f32::consts::FRAC_PI_2,
                    [(0., self.c.bg.alpha(0.86)), (1., self.c.bg.alpha(0.14))],
                ))
                .child(el().absolute(0., 0.).w_full().h_full().linear_gradient(
                    0.,
                    [(0., self.c.bg.alpha(0.75)), (0.7, self.c.bg.alpha(0.))],
                ))
                .child(
                    row()
                        .self_end()
                        .h(1.7 * u)
                        .radius(u)
                        .px(0.7 * u)
                        .center_y()
                        .fill(self.c.bg.alpha(0.55))
                        .child(self.txt(format!("{} titles", items.len()), 0.75, 600.)),
                )
                .child(el().grow(1.))
                .child(self.title_art(first, 11. * u, 3. * u).self_start());
        } else {
            card = card
                .child(el().grow(1.))
                .child(self.label("Spotlight", 1.1, 600.));
        }
        let mut row_info = row()
            .w_full()
            .gap(0.3 * u)
            .center_y()
            .child(self.txt(titles, 0.95, 500.).truncate().w(0.).grow(1.));
        for i in 0..items.len() {
            row_info = row_info.child(
                el().size(if i == 0 { 2. * u } else { 1.1 * u }, 0.18 * u)
                    .radius(0.1 * u)
                    .fill(if i == 0 { self.c.fg } else { self.c.faint }),
            );
        }
        let mut options = col()
            .w_full()
            .child(self.setting(
                "Spotlight catalogs",
                self.dropdown(
                    "spotlight-picks",
                    &format!("{} catalogs", spotlight.len()),
                    picks,
                ),
            ))
            .child(
                col()
                    .px(1.25 * u)
                    .w_full()
                    .mb(0.75 * u)
                    .child(card.child(row_info)),
            )
            .child(
                self.toggle("spotlight-rows", "Show their rows on the Board", |p| {
                    &mut p.board_spotlight.show_catalog_rows
                }),
            );
        if !p.settings.board_spotlight.enabled {
            options = options.opacity(0.4).inert();
        }
        let rows = col()
            .child(self.toggle("spotlight", "Show Spotlight", |p| {
                &mut p.board_spotlight.enabled
            }))
            .child(options);
        self.group("Board", rows)
    }

    pub(super) fn content_settings(&self) -> El {
        let profile = &self.m.ctx.profile;
        let mut result = self.groups();
        if profile.has_feature::<Desktop>(|f| f.catalog_weights)
            && crate::ui::addons::can_manage(profile)
        {
            result = result.child(self.catalog_options(None));
        }
        if profile.has_feature::<Desktop>(|f| f.stream_presets) {
            result = result.child(self.stream_presets());
        }
        result
    }

    pub(super) fn catalog_options(&self, target_profile: Option<&UserProfile>) -> El {
        let target_id = target_profile.map(|p| p.id.clone());
        let (bucket, addons) = match target_profile {
            Some(p) => match (&p.content_settings, &p.addons) {
                (Some(bucket), Some(addons)) => (bucket, addons),
                _ => return el(),
            },
            None => (&self.m.ctx.content_settings, &self.m.ctx.profile.addons),
        };
        let data = &self.s.settings.content;
        let mut header = row().w_full().gap(self.u).padding(self.u);
        let groups = [
            ContentSettingsGroup::Board,
            ContentSettingsGroup::Search,
            ContentSettingsGroup::Streams,
        ];
        for (i, group) in groups.iter().enumerate() {
            let mut tag = self
                .pill(&group.to_string())
                .on_press(move |s: &mut State| {
                    s.settings.content.group = i;
                    s.settings.content.edit = None;
                });
            if data.group == i {
                tag = tag.fill(self.c.accent);
            }
            header = header.child(tag);
        }
        let mut rows = col().child(header);
        let mut items = bucket
            .items
            .iter()
            .filter(|(_, v)| v.group == groups[data.group])
            .collect::<Vec<_>>();
        items.sort_by_key(|(_, v)| v.position);
        for (index, (key, item)) in items.iter().copied().enumerate() {
            let Some(addon) = addons.iter().find(|a| a.transport_url == key.transport_url) else {
                continue;
            };
            let default = addon
                .manifest
                .catalogs
                .iter()
                .find(|c| Some(&c.id) == key.id.as_ref() && Some(&c.r#type) == key.r#type.as_ref())
                .and_then(|c| c.name.as_deref())
                .unwrap_or(&addon.manifest.name);
            let name = item.title.as_deref().unwrap_or(default);
            let title = match &key.r#type {
                Some(kind) => format!("{name} · {kind}"),
                None => name.to_owned(),
            };
            let mut controls = row().gap(0.3 * self.u).center_y();
            for (icon, label, dir) in [
                ("chevron-up", "Move up", -1),
                ("chevron-down", "Move down", 1),
            ] {
                if let Some(position) = index.checked_add_signed(dir).filter(|n| *n < items.len()) {
                    let key = key.clone();
                    let profile_id = target_id.clone();
                    controls = controls.child(
                        self.icon_button(icon, label)
                            .key(format!("catalog-{index}-{icon}"))
                            .on_press(move |s: &mut State| {
                                s.edit_catalog(
                                    profile_id.clone(),
                                    key.clone(),
                                    Change::Position(position),
                                );
                            }),
                    );
                }
            }
            let target = key.clone();
            let initial = name.to_owned();
            controls = controls.child(
                self.icon_button("edit", "Rename")
                    .key(format!("rename-{index}"))
                    .on_press(move |s: &mut State| {
                        s.settings.content.edit = Some(target.clone());
                        s.settings.content.title.replace_text(&initial);
                    }),
            );
            let target = key.clone();
            let profile_id = target_id.clone();
            let state = item.hidden;
            controls = controls.child(
                self.icon_button(
                    if state { "eye-off" } else { "eye" },
                    if state { "Show" } else { "Hide" },
                )
                .key(format!("visibility-{index}"))
                .on_press(move |s: &mut State| {
                    s.edit_catalog(
                        profile_id.clone(),
                        target.clone(),
                        Change::Visibility(state),
                    )
                }),
            );
            rows = rows.child(self.setting(&title, controls));
            if data.edit.as_ref() == Some(key) {
                let key = key.clone();
                let profile_id = target_id.clone();
                rows = rows.child(
                    row()
                        .w_full()
                        .px(self.u)
                        .gap(self.u)
                        .child(
                            self.field(
                                text_input(&data.title, TextStyle::new(self.u, 400.))
                                    .single_line()
                                    .on_edit(|s: &mut State| &mut s.settings.content.title),
                                "catalog-name",
                                "Name",
                            )
                            .grow(1.),
                        )
                        .child(self.pill("Save").key("rename-save").on_press(
                            move |s: &mut State| {
                                let title = s.settings.content.title.text.trim();
                                s.edit_catalog(
                                    profile_id.clone(),
                                    key.clone(),
                                    Change::Title((!title.is_empty()).then(|| title.into())),
                                );
                                s.settings.content.edit = None;
                            },
                        )),
                );
            }
        }
        if target_profile.is_none() && self.m.ctx.profile.has_premium::<Desktop>() {
            rows = rows.child(
                self.setting(
                    "Cinemeta configuration",
                    self.pill("Configure")
                        .key("configure-cinemeta")
                        .on_press(|s: &mut State| {
                            // Let the site sign in. Keep account keys out of command lines and history.
                            s.external("https://cinemeta-config.strem.io/");
                        }),
                ),
            );
        }
        self.group("Organize content", rows)
    }
}

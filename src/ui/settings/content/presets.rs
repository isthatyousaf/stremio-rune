use super::{Choice, State, Ui, button};
use rune::{El, TextEdit, TextStyle, col, row, text_input};
use stremio_core::runtime::msg::ActionCtx;

#[derive(Default)]
pub(super) struct Draft {
    editing: bool,
    name: TextEdit,
    include: Tags,
    exclude: Tags,
}

#[derive(Default)]
struct Tags {
    field: TextEdit,
    values: Vec<String>,
}

impl Tags {
    fn add(&mut self) {
        for value in self
            .field
            .text
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !self
                .values
                .iter()
                .any(|tag| tag.eq_ignore_ascii_case(value))
            {
                self.values.push(value.to_owned());
            }
        }
        self.field.clear();
    }

    fn toggle(&mut self, value: &str) {
        if let Some(index) = self
            .values
            .iter()
            .position(|tag| tag.eq_ignore_ascii_case(value))
        {
            self.values.remove(index);
        } else {
            self.values.push(value.to_owned());
        }
    }

    fn empty(&self) -> bool {
        self.values.is_empty()
            && self
                .field
                .text
                .split(',')
                .all(|part| part.trim().is_empty())
    }
}

impl Draft {
    fn ready(&self) -> bool {
        !self.name.text.trim().is_empty() && !(self.include.empty() && self.exclude.empty())
    }

    fn tags(&mut self, include: bool) -> &mut Tags {
        if include {
            &mut self.include
        } else {
            &mut self.exclude
        }
    }
}

impl State {
    fn save_preset(&mut self) {
        let draft = &mut self.settings.content.preset;
        if !draft.ready() {
            return;
        }
        draft.include.add();
        draft.exclude.add();
        let draft = std::mem::take(draft);
        self.core.account(ActionCtx::CreateStreamPreset(
            draft.name.text.trim().to_owned(),
            draft.include.values,
            draft.exclude.values,
        ));
    }
}

impl Ui<'_> {
    pub(super) fn stream_presets(&self) -> El {
        let u = self.u;
        let mut rows = col().padding(u).gap(u);
        let mut entries = self.m.ctx.stream_presets.presets.iter().collect::<Vec<_>>();
        entries.sort_by_key(|(_, preset)| &preset.name);
        rows = rows
            .child(self.label("Presets follow your account. The one you activate applies only on this device.", 0.96, 400.).wrap().color(self.c.muted))
            .child(self.label("Your Presets", 0.875, 600.));
        if entries.is_empty() {
            rows = rows.child(
                row()
                    .key("no-presets")
                    .center()
                    .py(4.5 * u)
                    .radius(u)
                    .fill(self.c.surface)
                    .child(self.label("No Presets", 1., 400.)),
            );
        }
        for (index, (id, preset)) in entries.into_iter().enumerate() {
            let mut select = button(&preset.name)
                .key(format!("select-preset-{index}"))
                .w(0.)
                .grow(1.)
                .radius(u)
                .padding(u)
                .gap(u)
                .fill(self.c.surface)
                .hover(self.c.hover)
                .on_press({
                    let id = id.clone();
                    move |s: &mut State| s.core.account(ActionCtx::SelectStreamPreset(id.clone()))
                });
            if preset.selected {
                select = select
                    .fill(self.c.accent)
                    .child(self.icon("checkmark", 1.4, self.c.fg));
            }
            let mut details = col()
                .key("details")
                .w(0.)
                .grow(1.)
                .gap(0.35 * u)
                .child(self.txt(&preset.name, 1.05, 600.).truncate());
            for (label, values) in [("Include", &preset.include), ("Exclude", &preset.exclude)] {
                if !values.is_empty() {
                    details = details.child(
                        self.txt(
                            format!("{} · {}", self.tr(label), values.join(", ")),
                            0.9,
                            400.,
                        )
                        .wrap(),
                    );
                }
            }
            let id = id.clone();
            let anchor = format!("remove-preset-{index}");
            rows = rows.child(
                row()
                    .key(format!("preset-row-{index}"))
                    .w_full()
                    .center_y()
                    .gap(u)
                    .child(select.child(details))
                    .child(
                        self.icon_button("bin", "Delete Preset")
                            .key(anchor.clone())
                            .on_press(move |s: &mut State| {
                                let id = id.clone();
                                s.choices(
                                    &anchor,
                                    vec![
                                        Choice::new("Cancel", |_| {}),
                                        Choice::new("Delete Preset", move |s| {
                                            s.core
                                                .account(ActionCtx::DeleteStreamPreset(id.clone()))
                                        }),
                                    ],
                                );
                            }),
                    ),
            );
        }
        let draft = &self.s.settings.content.preset;
        if draft.editing {
            rows =
                rows.child(self.label("Create New Preset", 1., 600.).key("draft-title"))
                    .child(self.label("Preset Name", 0.9, 500.).key("draft-name-label"))
                    .child(
                        self.field(
                            text_input(&draft.name, TextStyle::new(u, 400.))
                                .single_line()
                                .on_edit(|s: &mut State| &mut s.settings.content.preset.name)
                                .on_submit(|_: &mut State, tx| tx.focus("preset-include", false)),
                            "preset-name",
                            "Input Preset Name",
                        )
                        .w_full(),
                    )
                    .child(self.preset_tags(true).key("draft-include"))
                    .child(self.preset_tags(false).key("draft-exclude"))
                    .child(
                        row()
                            .key("draft-actions")
                            .w_full()
                            .justify_end()
                            .gap(u)
                            .child(self.pill("Cancel").key("cancel-preset").on_press(
                                |s: &mut State| s.settings.content.preset = Draft::default(),
                            ))
                            .child(
                                self.pill("Create")
                                    .key("create-preset")
                                    .fill(self.c.accent)
                                    .disabled(!draft.ready())
                                    .opacity(if draft.ready() { 1. } else { 0.45 })
                                    .on_press(|s: &mut State| s.save_preset()),
                            ),
                    );
        } else {
            rows = rows.child(
                button(self.tr("Create New Preset"))
                    .key("new-preset")
                    .self_start()
                    .radius(1.5 * u)
                    .fill(self.c.accent)
                    .hover(self.c.hover)
                    .gap(0.5 * u)
                    .px(1.5 * u)
                    .py(0.7 * u)
                    .child(self.icon("add", 1., self.c.fg))
                    .child(self.label("Create New Preset", 1., 500.))
                    .on_press(|s: &mut State, tx: &mut rune::Tx| {
                        s.settings.content.preset.editing = true;
                        tx.focus("preset-name", false);
                    }),
            );
        }
        self.group("Filter streams", rows)
    }

    fn preset_tags(&self, include: bool) -> El {
        let u = self.u;
        let draft = &self.s.settings.content.preset;
        let (tags, key, label, hint, common) = if include {
            (
                &draft.include,
                "preset-include",
                "Include",
                "Input tag to include",
                ["4k", "1080p", "bluray", "720p"],
            )
        } else {
            (
                &draft.exclude,
                "preset-exclude",
                "Exclude",
                "Input tag to exclude",
                ["cam", "hdts", "telesync", "screener"],
            )
        };
        let mut chips = row().flex_wrap().gap(0.5 * u).w_full();
        let extra = tags
            .values
            .iter()
            .map(String::as_str)
            .filter(|value| !common.iter().any(|c| c.eq_ignore_ascii_case(value)));
        for (index, tag) in common.into_iter().chain(extra).enumerate() {
            let selected = tags.values.iter().any(|v| v.eq_ignore_ascii_case(tag));
            let value = tag.to_owned();
            let mut chip = button(tag)
                .key(format!("{key}-tag-{index}"))
                .px(0.85 * u)
                .py(0.5 * u)
                .gap(0.4 * u)
                .radius(2. * u)
                .fill(self.c.surface)
                .hover(self.c.hover)
                .child(self.txt(tag, 0.95, 500.).truncate())
                .on_press(move |s: &mut State| {
                    s.settings.content.preset.tags(include).toggle(&value)
                });
            if selected {
                chip = chip
                    .fill(self.c.accent)
                    .child(self.icon("close", 1., self.c.fg));
            }
            chips = chips.child(chip);
        }
        col()
            .w_full()
            .gap(0.75 * u)
            .child(self.label(label, 0.9, 500.))
            .child(
                row()
                    .w_full()
                    .gap(u)
                    .center_y()
                    .child(
                        self.field(
                            text_input(&tags.field, TextStyle::new(u, 400.))
                                .single_line()
                                .on_edit(move |s: &mut State| {
                                    &mut s.settings.content.preset.tags(include).field
                                })
                                .on_submit(move |s: &mut State, _| {
                                    s.settings.content.preset.tags(include).add()
                                }),
                            key,
                            hint,
                        )
                        .w(0.)
                        .grow(1.),
                    )
                    .child(
                        self.icon_button("add", "Add Tags")
                            .key(format!("{key}-add"))
                            .on_press(move |s: &mut State| {
                                s.settings.content.preset.tags(include).add()
                            }),
                    ),
            )
            .child(chips)
    }
}

#[cfg(test)]
mod tests {
    use super::Draft;

    #[test]
    fn preset_requires_a_name_and_at_least_one_pattern_and_preserves_priority() {
        let mut draft = Draft::default();
        draft.name.replace_text(" Cinema ");
        draft.include.field.replace_text(" , ,  ");
        assert!(!draft.ready());
        draft.include.field.replace_text(" 4K , 1080p, 4k ");
        assert!(draft.ready());
        draft.include.add();
        assert_eq!(draft.include.values, ["4K", "1080p"]);
        draft.include.toggle("4k");
        draft.include.toggle("1080p");
        assert!(!draft.ready());
        draft.exclude.toggle("cam");
        assert!(draft.ready());
        draft.name.clear();
        assert!(!draft.ready());
    }
}

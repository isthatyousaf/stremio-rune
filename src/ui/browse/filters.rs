use super::{Choice, ResourceRequest, State, Ui, button, capitalized, scroll};
use rune::{Align, El, TextStyle, Tx, col, el, row, text_input};

struct Filter {
    name: String,
    options: Vec<Choice>,
    active: bool,
}

impl Filter {
    fn selected(&self) -> &str {
        self.options
            .iter()
            .find(|c| c.selected)
            .map_or(&self.name, |c| &c.label)
    }
}

fn option(label: String, selected: bool, request: &ResourceRequest) -> Choice {
    let request = request.clone();
    Choice::new(label, move |s| s.discover(Some(request.clone()))).checked(selected)
}

fn overview(s: &mut State) {
    s.input.clear();
    s.popup("discover-filters");
}

impl Ui<'_> {
    fn catalog_filters(&self) -> Vec<Filter> {
        let sel = &self.m.discover.selectable;
        let mut filters = vec![
            Filter {
                name: "Type".into(),
                active: false,
                options: sel
                    .types
                    .iter()
                    .map(|c| option(capitalized(&c.r#type), c.selected, &c.request))
                    .collect(),
            },
            Filter {
                name: "Catalog".into(),
                active: false,
                options: sel
                    .catalogs
                    .iter()
                    .map(|c| option(c.catalog.clone(), c.selected, &c.request))
                    .collect(),
            },
        ];
        for extra in &sel.extra {
            let name = capitalized(&extra.name);
            filters.push(Filter {
                active: extra
                    .options
                    .iter()
                    .any(|o| o.selected && o.value.is_some()),
                options: extra
                    .options
                    .iter()
                    .map(|o| {
                        option(
                            o.value.clone().unwrap_or_else(|| name.clone()),
                            o.selected,
                            &o.request,
                        )
                    })
                    .collect(),
                name,
            });
        }
        filters
    }

    pub(super) fn discover_toolbar(&self, guide: bool) -> El {
        let u = self.u;
        let mut bar = row().w_full().center_y().padding(1.5 * u).gap(1.5 * u);
        let filters = self.catalog_filters();
        if self.layout_width() <= 1000. {
            let mut open = button(self.tr("Catalog filters"))
                .key("discover-filters")
                .h(3.25 * u)
                .px(u)
                .gap(0.6 * u)
                .radius(0.75 * u)
                .fill(self.c.surface)
                .hover(self.c.hover)
                .child(self.icon("filters", 1.25, self.c.fg))
                .child(self.label("Filters", 1., 400.))
                .on_press(overview);
            let count = filters.iter().filter(|f| f.active).count();
            if count > 0 {
                open = open.child(
                    row()
                        .center()
                        .min_w(1.4 * u)
                        .h(1.4 * u)
                        .radius(u)
                        .fill(self.c.accent)
                        .child(self.txt(count.to_string(), 0.8, 700.)),
                );
            }
            return bar
                .child(
                    col()
                        .min_w(0.)
                        .grow(1.)
                        .gap(0.25 * u)
                        .child(
                            self.label(filters[0].selected(), 0.85, 400.)
                                .color(self.c.fg.alpha(0.55))
                                .truncate(),
                        )
                        .child(self.label(filters[1].selected(), 1.15, 600.).truncate()),
                )
                .child(open);
        }
        let mut extras = vec![];
        let keys = ["discover-type", "discover-catalog", "discover-extra"];
        for (i, filter) in filters.into_iter().enumerate() {
            if i < 2 || (i == 2 && !guide) {
                let label = filter.selected().to_owned();
                bar = bar.child(self.dropdown(keys[i], &label, filter.options));
            } else {
                extras.push(Choice::new(filter.name, move |s| {
                    s.choices("filter-options", filter.options.clone())
                }));
            }
        }
        if !extras.is_empty() {
            bar = bar.child(el().grow(1.)).child(
                self.icon_button("filters", "All filters")
                    .key("filter-options")
                    .on_press(move |s: &mut State| s.choices("filter-options", extras.clone())),
            );
        }
        bar
    }

    pub(in crate::ui) fn discover_filters(&self, anchor: &str) -> El {
        let filters = self.catalog_filters();
        let selected = anchor
            .strip_prefix("discover-filter-")
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|i| filters.get(i));
        let u = self.u;
        let w = self.w.min(42. * u);
        let lines = selected.map_or(filters.len(), |f| f.options.len());
        let natural = 12. * u + 4. * u * (lines + usize::from(selected.is_some())) as f32;
        let h = (self.h - 0.75 * u).min(if self.w > self.h { natural } else { 44. * u });
        let mut sheet = col()
            .key("discover-filter-sheet")
            .role("dialog")
            .label(self.tr("Catalog filters"))
            .size(w, h)
            .absolute((self.w - w) / 2., self.h - h)
            .padding(u)
            .gap(0.75 * u)
            .fill(self.c.popup)
            .radius(1.5 * u)
            .directional_focus()
            .modal(true, |s: &mut State| s.menu = None);
        let mut list = scroll(format!("{anchor}-list")).gap(0.25 * u);
        if let Some(filter) = selected {
            sheet = sheet
                .child(
                    button(self.tr("Back"))
                        .key("filter-back")
                        .h(3.25 * u)
                        .w_full()
                        .gap(0.75 * u)
                        .radius(0.75 * u)
                        .hover(self.c.surface)
                        .child(self.icon("chevron-back", 1.25, self.c.fg))
                        .child(self.label(&filter.name, 1.4, 600.).grow(1.).truncate())
                        .on_press(overview),
                )
                .child(
                    row()
                        .h(3.25 * u)
                        .w_full()
                        .px(u)
                        .gap(u)
                        .center_y()
                        .fill(self.c.surface)
                        .radius(0.75 * u)
                        .child(self.icon("search", 1.25, self.c.muted))
                        .child(
                            text_input(&self.s.input, TextStyle::new(u, 400.))
                                .key("filter-search")
                                .role("searchbox")
                                .label(self.tr("Search"))
                                .single_line()
                                .align_y(Align::Center)
                                .grow(1.)
                                .h_full()
                                .color(self.c.fg)
                                .placeholder(self.tr("Search"), self.c.muted)
                                .on_edit(|s: &mut State| &mut s.input),
                        ),
                );
            let query = self.s.input.text.trim().to_lowercase();
            for (i, opt) in filter.options.iter().enumerate() {
                let label = self.tr(&opt.label);
                if !label.to_lowercase().contains(&query) {
                    continue;
                }
                let (choose, checked) = (opt.action.clone(), opt.selected);
                let mut entry = button(label)
                    .key(format!("filter-option-{i}"))
                    .checked(checked)
                    .w_full()
                    .h(3.75 * u)
                    .px(u)
                    .radius(0.75 * u)
                    .hover(self.c.surface)
                    .child(self.txt(label, 1.1, 500.).truncate().grow(1.))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        overview(s);
                        if !checked {
                            choose(s, tx);
                        }
                    });
                if checked {
                    entry = entry.child(self.icon("checkmark", 1.4, self.c.accent));
                }
                list = list.child(entry);
            }
        } else {
            sheet = sheet.child(
                row()
                    .w_full()
                    .h(3.25 * u)
                    .gap(0.75 * u)
                    .px(u)
                    .center_y()
                    .child(self.icon("filters", 1.55, self.c.fg))
                    .child(self.label("Filters", 1.4, 600.)),
            );
            for (i, filter) in filters.iter().enumerate() {
                list = list.child(
                    button(self.tr(&filter.name))
                        .key(format!("discover-filter-{i}"))
                        .w_full()
                        .h(3.75 * u)
                        .px(u)
                        .gap(0.75 * u)
                        .radius(0.75 * u)
                        .hover(self.c.surface)
                        .child(self.label(&filter.name, 1.1, 500.).truncate().grow(1.))
                        .child(
                            self.label(filter.selected(), 1., 400.)
                                .truncate()
                                .max_w(w * 0.48)
                                .color(self.c.muted),
                        )
                        .child(self.icon("chevron-forward", 1.25, self.c.muted))
                        .on_press(move |s: &mut State| {
                            s.input.clear();
                            s.popup(&format!("discover-filter-{i}"));
                        }),
                );
            }
        }
        sheet.child(list).child(
            self.pill("Done")
                .key("filters-done")
                .w_full()
                .fill(self.c.accent)
                .on_press(|s: &mut State| s.menu = None),
        )
    }
}

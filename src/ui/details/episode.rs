//! Stremio's manual episode search is available even if metadata lists no videos.
use super::{Page, State, Ui, button};
use rune::{Align, El, TextEdit, TextStyle, col, row, text_input};

#[derive(Default)]
pub(crate) struct EpisodePicker {
    initial: Option<(u32, u32)>,
    season: TextEdit,
    episode: TextEdit,
}

impl EpisodePicker {
    pub(crate) fn new(id: &str, video: Option<&str>) -> Self {
        let initial = video.and_then(|video| {
            let (season, episode) = video.strip_prefix(id)?.strip_prefix(':')?.split_once(':')?;
            Some((season.parse().ok()?, episode.parse().ok()?))
        });
        let (season, episode) = initial.unwrap_or((1, 1));
        Self {
            initial,
            season: TextEdit::new(season.to_string()),
            episode: TextEdit::new(episode.to_string()),
        }
    }

    fn field(&mut self, season: bool) -> &mut TextEdit {
        if season {
            &mut self.season
        } else {
            &mut self.episode
        }
    }

    fn adjust(&mut self, season: bool, change: i32) {
        let min = u32::from(!season);
        let field = self.field(season);
        let value = field.text.trim().parse::<u32>().unwrap_or(min);
        field.replace_text(value.saturating_add_signed(change).max(min).to_string());
    }

    fn selection(&self) -> Option<String> {
        let season = self.season.text.trim().parse::<u32>().ok()?;
        let episode = self.episode.text.trim().parse::<u32>().ok()?;
        (episode > 0 && self.initial != Some((season, episode)))
            .then(|| format!("{season}:{episode}"))
    }
}

impl State {
    fn lookup_episode(&mut self) {
        if let Page::Details { kind, id, .. } = &self.page
            && let Some(number) = self.episode_picker.selection()
        {
            self.go(Page::details(kind, id, Some(&format!("{id}:{number}"))));
        }
    }
}

impl Ui<'_> {
    pub(super) fn episode_search(&self) -> El {
        let u = self.u;
        let picker = &self.s.episode_picker;
        let mut form = col()
            .key("episode-search")
            .w_full()
            .items_center()
            .gap(u)
            .py(u);
        for (season, label, field, key) in [
            (true, "Season", &picker.season, "pick-season"),
            (false, "Episode", &picker.episode, "pick-episode"),
        ] {
            let step = |icon, delta, label, suffix| {
                button(label)
                    .key(format!("{key}-{suffix}"))
                    .size(3.5 * u, 3.5 * u)
                    .radius(2. * u)
                    .fill(self.c.surface)
                    .hover(self.c.hover)
                    .child(self.icon(icon, 1.5, self.c.fg))
                    .on_press(move |s: &mut State| s.episode_picker.adjust(season, delta))
            };
            form = form.child(
                row()
                    .radius(2. * u)
                    .fill(self.c.surface)
                    .center_y()
                    .child(step(
                        "remove",
                        -1,
                        if season {
                            "Previous season"
                        } else {
                            "Previous episode"
                        },
                        "less",
                    ))
                    .child(
                        col()
                            .w(7. * u)
                            .items_center()
                            .child(self.label(label, 0.8, 400.).color(self.c.muted))
                            .child(
                                text_input(field, TextStyle::new(1.125 * u, 500.))
                                    .single_line()
                                    .key(key)
                                    .label(self.tr(label))
                                    .w_full()
                                    .h(1.5 * u)
                                    .align(Align::Center)
                                    .color(self.c.fg)
                                    .on_edit(move |s: &mut State| s.episode_picker.field(season))
                                    .on_submit(|s: &mut State, _| s.lookup_episode()),
                            ),
                    )
                    .child(step(
                        "add",
                        1,
                        if season {
                            "Next season"
                        } else {
                            "Next episode"
                        },
                        "more",
                    )),
            );
        }
        let disabled = picker.selection().is_none();
        form.child(
            button(self.tr("Show Streams"))
                .key("lookup-episode")
                .px(1.5 * u)
                .h(3. * u)
                .radius(1.5 * u)
                .hover(self.c.hover)
                .child(self.label("Show Streams", 0.9375, 600.))
                .fill(self.c.accent)
                .opacity(if disabled { 0.5 } else { 1. })
                .disabled(disabled)
                .on_press(State::lookup_episode),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::EpisodePicker;

    #[test]
    fn preserves_custom_ids_and_allows_specials_but_no_episode_zero() {
        let mut input = EpisodePicker::new("show:a", Some("show:a:2:9"));
        assert_eq!(input.selection(), None);
        input.adjust(true, -2);
        assert_eq!(input.selection().as_deref(), Some("0:9"));
        input.adjust(false, -30);
        assert_eq!(input.selection().as_deref(), Some("0:1"));
        input.episode.replace_text("0");
        assert_eq!(input.selection(), None);
        input.episode.replace_text("hello");
        assert_eq!(input.selection(), None);
        assert_eq!(
            EpisodePicker::new("catalog", None).selection().as_deref(),
            Some("1:1")
        );
    }
}

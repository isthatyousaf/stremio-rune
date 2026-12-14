use rune::{Color, El, GrowthSpec, TextStyle, Tx, col, row, text_input};
use std::sync::Arc;

use super::{Ui, button};
use crate::{
    State,
    playback::{Line, Playing, time},
    ui::scroll,
};

impl Ui<'_> {
    pub(super) fn transcript_panel(&self, p: &Playing) -> El {
        let (u, w, h, c, fullscreen) = (self.u, self.w, self.h, self.c, self.fullscreen);
        let offline = self.offline;
        let width = (0.5 * w).clamp(33. * u, 40. * u);
        let height = (0.55 * h).max(22. * u).min(h - 4. * u);
        let mut panel = col()
            .key("transcript-menu")
            .role("dialog")
            .label(self.tr("Live Sync"))
            .size(width, height)
            .absolute((w - width) / 2., (3. * u).min(h - height))
            .gap(u)
            .radius(u)
            .fill(c.popup)
            .padding(1.5 * u)
            .shadow(0., 2.7 * u, Color::srgb(0).alpha(0.4))
            .directional_focus()
            .modal(true, |s: &mut State| s.menu = None)
            .child(
                row()
                    .key("sync-header")
                    .w_full()
                    .gap(u)
                    .center_y()
                    .child(
                        col()
                            .grow(1.)
                            .min_w(0.)
                            .gap(0.25 * u)
                            .child(self.label("Live Sync", 1.35, 700.))
                            .child(
                                self.label("Select the line you hear now.", 0.95, 400.)
                                    .color(c.muted)
                                    .wrap(),
                            ),
                    )
                    .child(
                        self.icon_button("close", "Close")
                            .on_press(|s: &mut State| s.menu = None),
                    ),
            );
        let Some(lines) = p.transcript() else {
            return panel.child(self.label("Loading subtitles…", 1., 500.));
        };
        if lines.is_empty() {
            return panel.child(
                self.label("No preview available for this subtitle format.", 1., 500.)
                    .wrap(),
            );
        }
        let lines = lines.clone();
        let position = (p.position() - p.state.subtitle_delay).max(0.);
        let active = lines
            .partition_point(|l| l.start <= position)
            .saturating_sub(1);
        let query = &self.s.input.text;
        let filtered = p.matching_lines(query);
        let count = filtered
            .as_ref()
            .map_or(lines.len(), |indices| indices.len());
        let current = if filtered.is_some() { 0 } else { active };
        let track_height = 3.6 * u;
        let search = self
            .field(
                text_input(&self.s.input, TextStyle::new(u, 400.))
                    .single_line()
                    .on_edit(|s: &mut State| &mut s.input),
                "caption-search",
                "Search subtitles",
            )
            .grow(1.)
            .min_w(0.);
        let search_bar = row()
            .key("sync-search")
            .w_full()
            .center_y()
            .gap(0.5 * u)
            .child(search)
            .child(
                self.icon_button("reset", "Current subtitle")
                    .key("jump-current")
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.input.clear();
                        tx.scroll_to_instant(
                            "transcript",
                            0.,
                            (active as f32 - 1.).max(0.) * track_height,
                        );
                    }),
            );
        panel = panel.child(search_bar);
        let area = scroll("transcript").on_layout_tx(move |_: &mut State, _, tx| {
            tx.scroll_to_instant(
                "transcript",
                0.,
                (current as f32 - 1.).max(0.) * track_height,
            );
            tx.live_only();
        });
        if count == 0 {
            panel = panel.child(area.child(self.label("No results", 1., 500.)));
        } else {
            let keys = filtered.clone();
            let visible = col()
                .key("cue-list")
                .growth(GrowthSpec::default())
                .w_full()
                .virtual_rows(
                    count,
                    track_height,
                    move |_: &State, i| {
                        format!("caption-row-{}", keys.as_ref().map_or(i, |v| v[i])).into()
                    },
                    move |s: &State, i| {
                        let Some(p) = s.playing.as_ref() else {
                            return col();
                        };
                        let index = filtered.as_ref().map_or(i, |v| v[i]);
                        let m = s.core.read();
                        let ui = Ui {
                            s,
                            m: &m,
                            u,
                            w,
                            h,
                            c,
                            fullscreen,
                            offline,
                        };
                        ui.cue(
                            &lines,
                            index,
                            p.position() - p.state.subtitle_delay,
                            track_height,
                        )
                    },
                );
            panel = panel.child(area.child(visible));
        }
        panel.child(self.stepper(
            "live-delay",
            "Subtitle delay",
            &format!("{:+.2} s", p.state.subtitle_delay),
            |s, d| {
                if let Some(p) = &mut s.playing {
                    p.move_subtitles(
                        if d == 0 {
                            -p.state.subtitle_delay
                        } else {
                            f64::from(d) * 0.25
                        },
                        &s.core,
                    );
                }
            },
        ))
    }

    fn cue(&self, lines: &Arc<[Line]>, index: usize, now: f64, height: f32) -> El {
        let line = &lines[index];
        let start = line.start;
        let selected = (start..=line.end).contains(&now);
        let mut row = button(&line.text)
            .w_full()
            .h(height)
            .gap(self.u)
            .px(self.u)
            .radius(0.75 * self.u)
            .checked(selected)
            .hover(self.c.hover)
            .child(self.txt(time(start), 0.9, 500.).color(self.c.muted))
            .child(
                self.txt(&line.text, 1.05, 500.)
                    .min_w(0.)
                    .grow(1.)
                    .truncate(),
            )
            .on_press(move |s: &mut State| {
                if let Some(p) = &mut s.playing {
                    p.move_subtitles(p.position() - start - p.state.subtitle_delay, &s.core);
                }
            });
        if selected {
            row = row.fill(self.c.accent.alpha(0.35));
        }
        row
    }
}

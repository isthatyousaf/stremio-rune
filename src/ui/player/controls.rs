use super::{Ui, button};
use crate::{
    State,
    playback::{Clock, InfoPanel, Playing, time},
};
use rune::{Align, Color, Cursor, El, Phase, col, el, row};
use stremio_core::{models::common::Loadable, types::player::VideoScale};

impl Ui<'_> {
    pub(in crate::ui) fn control(&self, icon: &'static str, label: &str, key: &str) -> El {
        let size = if self.w < 56. * self.u { 3.75 } else { 4. };
        button(self.tr(label))
            .key(key.to_owned())
            .help(self.tr(label))
            .size(size * self.u, size * self.u)
            .hover(self.c.surface)
            .radius(0.75 * self.u)
            .child(self.icon(icon, 2.2, self.c.fg))
    }

    pub(super) fn meter(&self, width: f32, ratio: f64, buffer: f64, seek: bool) -> El {
        let u = self.u;
        let x = width * ratio.clamp(0., 1.) as f32;
        let track = if seek { 0.4 } else { 0.35 } * u;
        let thumb = if seek { 1.2 } else { 1. } * u;
        row()
            .w(width)
            .h(if seek { 2.5 } else { 2. } * u)
            .center_y()
            .cursor(Cursor::Pointer)
            .child(
                el().w(width)
                    .h(track)
                    .radius(u)
                    .fill(self.c.faint)
                    .child(
                        el().absolute(0., 0.)
                            .w(width * buffer.clamp(0., 1.) as f32)
                            .h_full()
                            .radius(u)
                            .fill(self.c.faint),
                    )
                    .child(
                        el().absolute(0., 0.)
                            .w(x)
                            .h_full()
                            .radius(u)
                            .fill(self.c.accent),
                    )
                    .child(
                        el().absolute(x - thumb / 2., (track - thumb) / 2.)
                            .size(thumb, thumb)
                            .radius(u)
                            .fill(self.c.accent)
                            .border(0.22 * u, Color::srgb(0x977dff)),
                    ),
            )
    }

    fn seek_bar(&self, p: &Playing) -> El {
        let u = self.u;
        let pos = p.seek_preview.unwrap_or_else(|| p.position());
        let duration = p.state.duration.unwrap_or_default();
        let live = self.m.player.live.is_some()
            || self
                .m
                .player
                .meta_item
                .as_ref()
                .and_then(|m| m.content.as_ref()?.ready())
                .is_some_and(|item| item.is_live());
        let end_width = if matches!(p.clock, Clock::EndsAt) {
            11.5
        } else {
            6.25
        } * u;
        let width = (self.w - 12.15 * u - end_width).max(1.);
        let value = if live && duration <= 0. {
            1.
        } else {
            pos / duration.max(1.)
        };
        let mut progress = self
            .meter(
                width,
                value,
                p.state.buffered_until.unwrap_or_default() / duration.max(1.),
                true,
            )
            .key("seek")
            .role("slider")
            .label(self.tr("Seek"))
            .range_value(pos.clamp(0., duration.max(1.)), 0., duration.max(1.))
            .range_step(5.)
            .a11y_value(time(pos))
            .on_step(move |s: &mut State, steps, _| {
                if duration > 0.
                    && let Some(p) = &mut s.playing
                {
                    p.seek(p.position() + f64::from(steps) * 5.);
                }
            })
            .on_set_value(move |s: &mut State, value, _| {
                if duration > 0.
                    && let Some(p) = &mut s.playing
                {
                    p.seek(value);
                }
            })
            .on_pointer_move_local(move |s: &mut State, e, _| {
                if let Some(p) = &mut s.playing {
                    p.hover_position = Some((e.x / width).clamp(0., 1.));
                    p.reveal();
                }
            })
            .on_hover_change(|s: &mut State, inside, _| {
                if !inside && let Some(p) = &mut s.playing {
                    p.hover_position = None;
                }
            })
            .on_drag(move |s: &mut State, d, tx| {
                if duration <= 0. || d.cancelled() {
                    if let Some(p) = &mut s.playing {
                        p.seek_preview = None;
                    }
                    return;
                }
                if let Some(p) = &mut s.playing {
                    let target = duration * f64::from((d.x / d.w).clamp(0., 1.));
                    if d.phase == Phase::Up {
                        p.seek(target);
                    } else {
                        p.seek_preview = Some(target);
                        p.reveal();
                    }
                }
                tx.set_cursor(Some(Cursor::Pointer));
            });
        if duration > 0.
            && let Some(ratio) = p.hover_position
            && p.seek_preview.is_none()
        {
            progress = progress.child(
                row()
                    .key("seek-tooltip")
                    .absolute(width * ratio - 3.5 * u, -2.8 * u)
                    .size(7. * u, 2.25 * u)
                    .center()
                    .radius(0.65 * u)
                    .fill(self.c.popup)
                    .child(self.txt(time(duration * f64::from(ratio)), 1.1, 500.)),
            );
        }
        let start = if live {
            row().w(5.75 * u).center().child(
                self.label("LIVE", 0.8, 700.)
                    .px(0.6 * u)
                    .py(0.2 * u)
                    .radius(0.25 * u)
                    .fill(Color::srgb(0xe50914)),
            )
        } else {
            self.txt(time(pos), 1.1, 500.)
                .key("elapsed")
                .w(5.75 * u)
                .align(Align::Center)
        };
        let end = if live {
            if duration > 0. && duration - pos > 4. {
                button(self.tr("Go live"))
                    .key("go-live")
                    .w(end_width)
                    .child(self.label("Go live", 1., 600.))
                    .on_press(move |s: &mut State| {
                        if let Some(p) = &mut s.playing {
                            p.seek((duration - 1.).max(0.));
                            if p.state.paused {
                                p.toggle();
                            }
                        }
                    })
            } else {
                el().w(end_width)
            }
        } else {
            let label = p
                .clock
                .label(pos, duration, p.state.speed, self.tr("Ends at"));
            button(&label)
                .key("duration")
                .w(end_width)
                .h(2.5 * u)
                .child(self.txt(&label, 1.1, 500.).shrink().truncate())
                .on_press(|s: &mut State| {
                    if let Some(p) = &mut s.playing {
                        p.clock.cycle();
                        p.reveal();
                    }
                })
        };
        row()
            .w_full()
            .gap(1.2 * u)
            .center_y()
            .child(start)
            .child(progress)
            .child(end)
    }

    pub(super) fn controls(&self, p: &Playing) -> El {
        let u = self.u;
        let b = Color::srgb(0);
        let state = &p.state;
        let mut bar = row().w_full().center_y().gap(0.25 * u).child(
            self.control(
                if state.paused { "play" } else { "pause" },
                if state.paused { "Play" } else { "Pause" },
                "pause",
            )
            .on_press(|s: &mut State| {
                if let Some(p) = &mut s.playing {
                    p.toggle();
                }
            }),
        );
        if p.queue().is_some_and(|q| q.current > 0) {
            bar = bar.child(
                self.control("skip-back", "Previous video", "previous")
                    .on_press(State::previous_video),
            );
        }
        if p.next_title(self.m).is_some() {
            bar = bar.child(
                self.control("next", "Next video", "next")
                    .on_press(State::next_video),
            );
        }
        let icon = if state.muted || state.volume <= 0. {
            "volume-mute"
        } else if state.volume < 35. {
            "volume-low"
        } else if state.volume < 75. {
            "volume-medium"
        } else {
            "volume-high"
        };
        let volume = if state.muted { 0. } else { state.volume };
        bar = bar.child(
            self.control(icon, if state.muted { "Unmute" } else { "Mute" }, "mute")
                .on_press(|s: &mut State| {
                    if let Some(p) = &mut s.playing {
                        p.mute();
                    }
                }),
        );
        let volume_width = (self.w - 52. * u).clamp(0., 10. * u);
        if volume_width > 3. * u {
            bar = bar.child(el().w(0.25 * u)).child(
                self.meter(volume_width, volume / 100., 0., false)
                    .key("volume")
                    .role("slider")
                    .label(self.tr("Volume"))
                    .h(4. * u)
                    .range_value(volume, 0., 100.)
                    .range_step(5.)
                    .on_step(|s: &mut State, n, _| {
                        if let Some(p) = &mut s.playing {
                            p.volume(p.state.volume + 5. * f64::from(n));
                        }
                    })
                    .on_set_value(|s: &mut State, value, _| {
                        if let Some(p) = &mut s.playing {
                            p.volume(value);
                        }
                    })
                    .on_drag(|s: &mut State, d, _| {
                        if !d.cancelled()
                            && let Some(p) = &mut s.playing
                        {
                            p.volume(100. * f64::from((d.x / d.w).clamp(0., 1.)));
                        }
                    }),
            );
        }
        bar = bar.child(el().grow(1.));
        if let Some(remote) = &p.cast.remote {
            bar = bar.child(self.remote_controls(remote));
        } else {
            if p.torrent.is_some() {
                bar = bar.child(
                    self.control("network", "Streaming statistics", "statistics")
                        .on_press(|s: &mut State| {
                            if let Some(p) = &mut s.playing {
                                p.toggle_info(InfoPanel::Streaming);
                            }
                        }),
                );
            }
            bar = bar
                .child(
                    self.control("speed", "Playback speed", "speed")
                        .on_press(|s: &mut State| s.popup("speed")),
                )
                .child(
                    self.control("cast", "Cast to device", "cast")
                        .on_press(State::cast_menu),
                );
            let scale = match p.scale {
                VideoScale::Contain => "video-scale-fit",
                VideoScale::Cover => "video-scale-crop",
                VideoScale::Fill => "video-scale-stretch",
            };
            bar = bar
                .child(
                    self.control("subtitles", "Subtitles", "subtitles")
                        .on_press(|s: &mut State| s.popup("subtitles")),
                )
                .child(
                    self.control("audio-tracks", "Audio tracks", "audio")
                        .on_press(|s: &mut State| s.popup("audio")),
                );
            if p.queue().is_some() {
                bar = bar.child(
                    self.control("list", "Play queue", "queue")
                        .on_press(State::toggle_drawer),
                );
            } else if self
                .m
                .player
                .meta_item
                .as_ref()
                .is_some_and(|m| m.content.as_ref().is_some_and(Loadable::is_ready))
            {
                bar = bar.child(
                    self.control("episodes", "Episodes and details", "player-episodes")
                        .on_press(State::toggle_drawer),
                );
            }
            bar =
                bar.child(self.control(scale, "Video scaling", "scale").on_press(
                    |s: &mut State| {
                        if let Some(p) = &mut s.playing {
                            p.cycle_scale(&s.core);
                        }
                    },
                ))
                .child(
                    self.control("more-horizontal", "More", "player-options")
                        .on_press(|s: &mut State| s.popup("player-options")),
                );
        }
        col()
            .key("player-controls")
            .absolute(0., self.h - 10. * u)
            .w_full()
            .h(10. * u)
            .px(2. * u)
            .pt(3. * u)
            .linear_gradient(0., [(0., b.alpha(0.35)), (1., b.alpha(0.))])
            .child(self.seek_bar(p))
            .child(bar)
    }
}

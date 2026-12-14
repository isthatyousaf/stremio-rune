use rune::{Align, Color, El, FileDialogOptions, Phase, Tx, col, el, row};
use rune_playback::{Track, TrackKind};
use std::collections::BTreeMap;
use stremio_core::{
    models::common::Loadable,
    types::{resource::Subtitles, streams::AudioTrack},
};

use super::{Ui, button, track_label};
use crate::{
    State,
    playback::{Playing, language_code, web},
    ui::{Menu, languages::language_name, scroll},
};

#[derive(Clone, Copy)]
enum Caption<'a> {
    Track(&'a Track),
    Addon(&'a Subtitles),
}

impl Caption<'_> {
    fn action(self) -> impl Fn(&mut State) + use<> {
        let (track, sub) = match self {
            Self::Track(t) => (Some(t.id), None),
            Self::Addon(sub) => (None, Some(sub.clone())),
        };
        move |s| {
            if let Some(p) = &mut s.playing {
                if let Some(sub) = &sub {
                    p.fetch_subtitle(sub.clone(), &s.core, s.wake.clone());
                } else {
                    p.subtitle_choice(track, &s.core);
                }
            }
        }
    }
    fn selected(self, p: &Playing) -> bool {
        match self {
            Self::Track(t) => t.selected,
            Self::Addon(sub) => p.addon_track(sub).is_some_and(|id| {
                p.state
                    .selected_track(TrackKind::Subtitle)
                    .is_some_and(|t| t.id == id)
            }),
        }
    }
}

impl Ui<'_> {
    pub(in crate::ui) fn player_menu(&self, p: &Playing, anchor: &str) -> Option<El> {
        Some(match anchor {
            "subtitles" => self.caption_menu(p),
            "live-sync" => self.transcript_panel(p),
            "audio" => self.audio_menu(p),
            "speed" => self.speed_menu(p),
            "player-options" => self.list_menu(
                &Menu {
                    anchor: anchor.into(),
                    items: self.player_options(p),
                },
                Some("More"),
            ),
            _ => return None,
        })
    }

    fn panel(&self, key: &'static str, width: f32, height: f32) -> El {
        let u = self.u;
        let width = (width * u).min(self.w - 4. * u);
        let height = (height * u).min((self.h - 13. * u).max(8. * u));
        row()
            .key(key)
            .role("menu")
            .size(width, height)
            .absolute(
                (self.w - width - 4. * u).max((self.w - width) * 0.5),
                (self.h - height - 7.5 * u).max(0.),
            )
            .radius(u)
            .fill(self.c.popup)
            .shadow(0., 2.7 * u, Color::srgb(0).alpha(0.4))
            .directional_focus()
            .modal(true, |s: &mut State| s.menu = None)
    }

    fn panel_heading(&self, title: &str) -> El {
        self.label(title, 1., 700.)
            .w_full()
            .px(2. * self.u)
            .py(1.5 * self.u)
            .truncate()
    }

    fn track_item(&self, key: &str, title: &str, detail: &str, selected: bool) -> El {
        let u = self.u;
        let mut lines = col()
            .min_w(0.)
            .grow(1.)
            .gap(0.25 * u)
            .child(self.txt(title, 1.1, 400.).truncate());
        if !detail.is_empty() {
            lines = lines.child(self.txt(detail, 0.92, 400.).color(self.c.muted).truncate());
        }
        let mut item = button(title)
            .key(key.to_owned())
            .role("menuitem")
            .checked(selected)
            .help(if detail.is_empty() {
                title.to_owned()
            } else {
                format!("{title} · {detail}")
            })
            .h(if detail.is_empty() { 3.5 } else { 4. } * u)
            .w_full()
            .gap(u)
            .px(1.5 * u)
            .radius(0.75 * u)
            .hover(self.c.hover)
            .child(lines);
        if selected {
            item = item.fill(self.c.surface).child(
                el().key(format!("{key}-selected"))
                    .size(0.5 * u, 0.5 * u)
                    .radius(u)
                    .fill(self.c.accent),
            );
        }
        item
    }

    pub(super) fn stepper(
        &self,
        key: &str,
        name: &str,
        value: &str,
        adjust: impl Fn(&mut State, i32) + Copy + 'static,
    ) -> El {
        let u = self.u;
        let adjuster = |direction: i32, icon: &'static str| {
            button(format!(
                "{} {name}",
                if direction < 0 {
                    "Decrease"
                } else {
                    "Increase"
                }
            ))
            .key(format!("{key}-{icon}"))
            .size(3.5 * u, 3.5 * u)
            .radius(2. * u)
            .fill(self.c.surface)
            .hover(self.c.hover)
            .child(self.icon(icon, 1.5, self.c.fg))
            .on_press(move |s: &mut State| adjust(s, direction))
        };
        col()
            .w_full()
            .gap(0.5 * u)
            .child(self.label(name, 1., 400.).color(self.c.muted).truncate())
            .child(
                row()
                    .center_y()
                    .w_full()
                    .h(3.5 * u)
                    .radius(2. * u)
                    .fill(self.c.surface)
                    .child(adjuster(-1, "remove"))
                    .child(
                        button(self.tr("Reset"))
                            .key(format!("{key}-reset"))
                            .help(self.tr("Reset"))
                            .grow(1.)
                            .min_w(0.)
                            .h_full()
                            .child(self.txt(value, 1., 500.).truncate())
                            .on_press(move |s: &mut State| adjust(s, 0)),
                    )
                    .child(adjuster(1, "add")),
            )
    }

    fn speed_menu(&self, p: &Playing) -> El {
        let u = self.u;
        let speed = p.state.speed;
        let mut options = row().w_full().gap(0.25 * u);
        for rate in [0.5, 1., 1.25, 1.5, 1.75, 2., 4.] {
            let selected = (rate - speed).abs() < 0.01;
            let title = format!("{rate}x");
            let mut item = button(&title)
                .key(format!("speed-{rate}"))
                .role("menuitem")
                .checked(selected)
                .grow(1.)
                .h(2.4 * u)
                .radius(0.75 * u)
                .hover(self.c.hover)
                .child(self.txt(title, 1., 500.).color(if selected {
                    self.c.accent
                } else {
                    self.c.fg
                }))
                .on_press(move |s: &mut State| {
                    if let Some(p) = &mut s.playing {
                        p.speed(rate, &s.core);
                    }
                });
            if selected {
                item = item.fill(self.c.surface);
            }
            options = options.child(item);
        }
        self.panel("speed-menu", 30., 11.).child(
            col()
                .w_full()
                .center()
                .gap(0.6 * u)
                .padding(u)
                .child(self.label("Playback speed", 1., 700.))
                .child(self.txt(format!("{speed}x"), 1., 700.))
                .child(
                    self.meter(27. * u, (speed - 0.1) / 3.9, 0., false)
                        .key("rate")
                        .role("slider")
                        .label(self.tr("Playback speed"))
                        .range_value(speed, 0.1, 4.)
                        .range_step(0.05)
                        .on_set_value(|s: &mut State, value, _| {
                            if let Some(p) = &mut s.playing {
                                p.speed(value.clamp(0.1, 4.), &s.core);
                            }
                        })
                        .on_step(|s: &mut State, n, _| {
                            if let Some(p) = &mut s.playing {
                                p.speed(
                                    (p.state.speed + 0.05 * f64::from(n)).clamp(0.1, 4.),
                                    &s.core,
                                );
                            }
                        })
                        .on_drag(|s: &mut State, d, _| {
                            if let Some(p) = &mut s.playing {
                                let value =
                                    (2. + f64::from((d.x / d.w).clamp(0., 1.)) * 78.).round() / 20.;
                                if d.cancelled() {
                                    let _ = p.player.set_speed(
                                        p.stream_state.playback_speed.unwrap_or(1.) as f64,
                                    );
                                } else if d.phase == Phase::Up {
                                    p.speed(value, &s.core);
                                } else {
                                    let _ = p.player.set_speed(value);
                                }
                            }
                        }),
                )
                .child(options),
        )
    }

    fn audio_menu(&self, p: &Playing) -> El {
        let u = self.u;
        let mut audio = scroll("audio-list").px(u).pb(u).gap(0.5 * u);
        let mut count = 0;
        for t in p.state.tracks_of(TrackKind::Audio) {
            let (id, language) = (t.id, t.language.clone());
            let code = language.as_deref().map(language_code).unwrap_or_default();
            let title = language_name(&code)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{} {id}", self.tr("Track")));
            audio = audio.child(
                self.track_item(&format!("audio-{id}"), &title, &track_label(t), t.selected)
                    .on_press(move |s: &mut State| {
                        if let Some(p) = &mut s.playing {
                            let _ = p.player.select_audio_track(Some(id));
                            p.stream_state.audio_track = Some(AudioTrack {
                                id: id.to_string(),
                                language: language.clone(),
                            });
                            p.save(&s.core);
                        }
                    }),
            );
            count += 1;
        }
        audio = audio.child(
            self.track_item(
                "audio-off",
                self.tr("Off"),
                "",
                p.state.selected_track(TrackKind::Audio).is_none(),
            )
            .on_press(|s: &mut State| {
                if let Some(p) = &mut s.playing {
                    let _ = p.player.select_audio_track(None);
                    p.stream_state.audio_track = None;
                    p.save(&s.core);
                }
            }),
        );
        let delay = p.stream_state.audio_delay.unwrap_or_default();
        self.panel("audio-menu", 18., 17. + 4.5 * count as f32)
            .child(
                col()
                    .w_full()
                    .h_full()
                    .child(self.panel_heading("Audio Tracks"))
                    .child(audio.child(self.stepper(
                        "audio-delay",
                        "Audio delay",
                        &format!("{:+.1} s", delay as f64 / 1000.),
                        |s, d| {
                            if let Some(p) = &mut s.playing {
                                let current = p.stream_state.audio_delay.unwrap_or_default();
                                let delay = if d == 0 {
                                    0
                                } else {
                                    current
                                        .saturating_add(i64::from(d) * 100)
                                        .clamp(-3_600_000, 3_600_000)
                                };
                                let _ = p.player.set_audio_delay(delay as f64 / 1000.);
                                p.stream_state.audio_delay = Some(delay);
                                p.save(&s.core);
                            }
                        },
                    ))),
            )
    }

    fn caption_menu(&self, p: &Playing) -> El {
        let u = self.u;
        let mut groups: BTreeMap<String, Vec<Caption>> = BTreeMap::new();
        let mut tracks = p
            .state
            .tracks_of(TrackKind::Subtitle)
            .filter(|track| !p.loaded_subtitle(track.id))
            .collect::<Vec<_>>();
        tracks.sort_by_key(|t| !t.external);
        for track in tracks {
            let lang = if track.external {
                "local".into()
            } else {
                language_code(track.language.as_deref().unwrap_or("und"))
            };
            groups.entry(lang).or_default().push(Caption::Track(track));
        }
        let mut seen = std::collections::HashSet::new();
        for sub in p
            .selection
            .stream
            .subtitles
            .iter()
            .chain(
                self.m
                    .player
                    .subtitles
                    .iter()
                    .filter_map(|page| page.content.as_ref().and_then(Loadable::ready))
                    .flatten(),
            )
            .filter(|sub| web(&sub.url) && seen.insert(&sub.url))
        {
            groups
                .entry(language_code(&sub.lang))
                .or_default()
                .push(Caption::Addon(sub));
        }
        let selected = groups
            .iter()
            .find(|(_, options)| options.iter().any(|o| o.selected(p)))
            .map(|(code, _)| code);
        let settings = &self.m.ctx.profile.settings;
        let primary = settings.subtitles_language.as_deref().map(language_code);
        let secondary = settings
            .secondary_subtitles_language
            .as_deref()
            .map(language_code);
        let interface = language_code(&settings.interface_language);
        let mut codes = groups
            .keys()
            .filter(|code| {
                !settings.subtitles_hide_other_langs
                    || *code == "local"
                    || [primary.as_ref(), secondary.as_ref(), selected].contains(&Some(code))
            })
            .collect::<Vec<_>>();
        codes.sort_by_key(|code| {
            if *code == "local" {
                0
            } else if Some(*code) == primary.as_ref() {
                1
            } else if **code == interface {
                2
            } else {
                3
            }
        });
        let list = |name| scroll(name).px(u).pb(u).gap(0.5 * u);
        let mut languages = list("caption-languages").child(
            self.track_item(
                "sub-off",
                self.tr("Off"),
                "",
                selected.is_none() && !p.loading_subtitle(),
            )
            .on_press(|s: &mut State| {
                if let Some(p) = &mut s.playing {
                    p.subtitle_choice(None, &s.core);
                }
            }),
        );
        for (i, code) in codes.into_iter().enumerate() {
            let title = match code.as_str() {
                "local" => self.tr("Local"),
                "und" | "" => self.tr("Unknown"),
                code => language_name(code).unwrap_or(code),
            };
            languages = languages.child(
                self.track_item(
                    &format!("sub-language-{i}"),
                    title,
                    "",
                    selected == Some(code),
                )
                .on_press(groups[code][0].action()),
            );
        }
        languages = languages.child(
            button(self.tr("Load subtitles from file…"))
                .key("sub-file")
                .w_full()
                .min_h(3.5 * u)
                .gap(0.6 * u)
                .px(u)
                .radius(0.75 * u)
                .hover(self.c.hover)
                .child(self.icon("add", 1.5, self.c.fg))
                .child(
                    self.label("Load subtitles from file…", 0.92, 500.)
                        .grow(1.)
                        .min_w(0.)
                        .wrap(),
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.menu = None;
                    tx.open_file(
                        FileDialogOptions::new()
                            .filter("Subtitles", &["srt", "vtt", "ass", "ssa", "sub", "sup"]),
                        |s: &mut State, answer, _| {
                            if let Ok(Some(path)) = answer {
                                s.open_subtitle(&path);
                            }
                        },
                    );
                }),
        );
        let mut variants = list("caption-variants");
        if let Some(code) = selected {
            for (i, variant) in groups[code].iter().enumerate() {
                let (source, label) = match variant {
                    Caption::Track(t) => (
                        self.tr(if t.external { "Local" } else { "Embedded" }),
                        track_label(t),
                    ),
                    Caption::Addon(sub) => (
                        sub.url.host_str().unwrap_or("Addon"),
                        sub.label
                            .as_ref()
                            .cloned()
                            .unwrap_or_else(|| format!("{} {}", self.tr("Variant"), i + 1)),
                    ),
                };
                variants = variants.child(
                    self.track_item(
                        &format!("sub-variant-{i}"),
                        source,
                        &label,
                        variant.selected(p),
                    )
                    .on_press(variant.action()),
                );
            }
        } else {
            let title = if p.loading_subtitle() {
                "Loading subtitles…"
            } else {
                "Subtitles are disabled"
            };
            variants = variants.child(
                self.label(title, 1., 500.)
                    .wrap()
                    .px(u)
                    .align(Align::Center),
            );
        }
        let base_size = settings.subtitles_size as f32;
        let base_offset = settings.subtitles_offset as f32;
        let size = p.stream_state.subtitle_size.unwrap_or(base_size);
        let offset = p.stream_state.subtitle_offset.unwrap_or(base_offset);
        let mut settings = scroll("caption-settings").px(1.5 * u).pb(u).gap(0.9 * u);
        if self.m.ctx.profile.has_premium::<crate::engine::Desktop>() {
            let mut actions = row().w_full().gap(0.75 * u);
            let auto = self.m.player.auto_sync_ready(&self.m.ctx.profile);
            if auto {
                actions = actions.child(
                    self.pill(if p.syncing() { "Syncing" } else { "Auto Sync" })
                        .key("auto-sync")
                        .grow(1.)
                        .on_press(State::start_auto_sync),
                );
            }
            if p.can_show_transcript() {
                actions = actions.child(
                    self.pill("Live Sync")
                        .key("live-sync")
                        .grow(1.)
                        .on_press(State::open_transcript),
                );
            }
            if auto || p.can_show_transcript() {
                settings = settings.child(actions);
            }
        }
        let settings = settings
            .child(self.stepper(
                "sub-delay",
                "Subtitle delay",
                &format!("{:+.1} s", p.state.subtitle_delay),
                |s, d| {
                    if let Some(p) = &mut s.playing {
                        p.move_subtitles(
                            if d == 0 {
                                -p.state.subtitle_delay
                            } else {
                                f64::from(d) * 0.1
                            },
                            &s.core,
                        );
                    }
                },
            ))
            .child(self.stepper(
                "sub-size",
                "Subtitle size",
                &format!("{size:.0}%"),
                move |s, d| {
                    if let Some(p) = &mut s.playing {
                        p.size_subtitles(
                            if d == 0 {
                                base_size - size
                            } else {
                                d as f32 * 25.
                            },
                            &s.core,
                        );
                    }
                },
            ))
            .child(self.stepper(
                "sub-position",
                "Vertical position",
                &format!("{offset:.0}%"),
                move |s, d| {
                    if let Some(p) = &mut s.playing {
                        p.position_subtitles(
                            if d == 0 {
                                base_offset - offset
                            } else {
                                d as f32
                            },
                            &s.core,
                        );
                    }
                },
            ));
        let unit = u.min((self.w - 4. * u) / 56.);
        let section = |width, title, items| {
            col()
                .w(width * unit)
                .h_full()
                .child(self.panel_heading(title))
                .child(items)
        };
        self.panel("caption-menu", 56., 25.)
            .child(section(16., "Subtitles Languages", languages))
            .child(section(16., "Subtitles Variants", variants))
            .child(section(24., "Subtitles Settings", settings))
    }
}

use super::{super::languages::LANGUAGES, Ui};
use crate::State;
use rune::{Align, Color, El, SurfaceFit, col, el, row};
use rune::{TextStyle, Tx, text_input};
use stremio_core::types::profile::Settings;

fn palette(transparent: bool) -> Vec<(String, String)> {
    let mut colors = vec![
        ("#FFFFFF", "White"),
        ("#000000", "Black"),
        ("#FFFF00", "Yellow"),
        ("#00FFFF", "Cyan"),
        ("#00FF00", "Green"),
        ("#FF0000", "Red"),
        ("#FF00FF", "Magenta"),
        ("#0000FF", "Blue"),
    ];
    if transparent {
        colors.insert(0, ("#00000000", "Transparent"));
        colors.insert(2, ("#00000080", "Translucent black"));
    }
    colors
        .into_iter()
        .map(|(code, name)| (code.to_string(), name.to_string()))
        .collect()
}

fn color_code(value: &str) -> String {
    if value.len() == 9 && value.ends_with("FF") {
        value[..7].to_string()
    } else {
        value.to_string()
    }
}

fn time_choices(times: &[u32]) -> Vec<(u32, String)> {
    times
        .iter()
        .map(|&t| (t * 1000, format!("{t} s")))
        .collect()
}

fn preview_color(value: &str, default: Color) -> Color {
    let Some(raw) = value.strip_prefix('#') else {
        return default;
    };
    let Ok(num) = u32::from_str_radix(raw, 16) else {
        return default;
    };
    match raw.len() {
        6 => Color::srgb(num),
        8 => Color::srgb(num >> 8).alpha((num & 255) as f32 / 255.),
        _ => default,
    }
}

impl Ui<'_> {
    fn lang_setting(
        &self,
        key: &str,
        label: &str,
        choose: fn(&mut Settings) -> &mut Option<String>,
    ) -> El {
        let mut values = LANGUAGES
            .iter()
            .map(|(code, label)| (Some(code.clone()), label.clone()))
            .collect::<Vec<_>>();
        values.sort_by(|a, b| a.1.cmp(&b.1));
        values.insert(0, (None, "None".into()));
        let current = choose(&mut self.m.ctx.profile.settings.clone()).clone();
        let matches = |v: &Option<String>| {
            v == &current
                || v.as_deref().zip(current.as_deref()).is_some_and(|(a, b)| {
                    crate::playback::language_code(a) == crate::playback::language_code(b)
                })
        };
        let name = values
            .iter()
            .find(|(v, _)| matches(v))
            .map(|(_, n)| n.as_str())
            .unwrap_or("None")
            .to_owned();
        let items = values
            .into_iter()
            .map(|(v, name)| {
                let selected = matches(&v);
                super::Choice::new(name, move |s| s.update_settings(|p| *choose(p) = v.clone()))
                    .checked(selected)
            })
            .collect();
        self.setting(label, self.dropdown(key, self.tr(&name), items))
    }

    fn caption_preview(&self, p: &Settings) -> El {
        let u = self.u;
        let color = preview_color(&p.subtitles_text_color, Color::srgb(0xffffff));
        let background = preview_color(&p.subtitles_background_color, Color::srgb(0).alpha(0.));
        let outline = preview_color(&p.subtitles_outline_color, Color::srgb(0));
        let size = (p.subtitles_size / 25).clamp(1, 12) as f32 * self.w.min(self.h) / 100.;
        let shift = p.subtitles_offset.min(90) as f32 / 100.;
        let chrome = if self.layout_width() <= 1000. {
            4.
        } else {
            25.
        };
        let width = (self.w - self.rail_width() - chrome * u).clamp(1., 46. * u);
        let height = width * 9. / 16.;
        let mut line = self
            .label(
                "I'll be there in a minute.",
                size / u,
                if p.subtitles_bold { 700. } else { 400. },
            )
            .align(Align::Center)
            .wrap()
            .max_w(width)
            .color(color)
            .fill(background)
            .opacity(p.subtitles_opacity.min(100) as f32 / 100.)
            .padding(0.2 * size);
        let r = 0.15 * u;
        for x in [-r, 0., r] {
            for y in [-r, 0., r] {
                if x != 0. || y != 0. {
                    line = line.text_shadow(x, y, r, outline);
                }
            }
        }
        col()
            .key("subtitle-preview")
            .w_full()
            .h(height)
            .pixels_fit(&self.s.art.asset("subtitles_preview.jpg"), SurfaceFit::Fill)
            .child(el().grow(1.))
            .child(row().w_full().center().child(line))
            .child(el().h(height * shift))
    }

    pub(super) fn playback_settings(&self) -> El {
        let p = &self.m.ctx.profile.settings;
        let sizes = [50, 60, 75, 90, 100, 110, 125, 150, 175, 200, 250]
            .into_iter()
            .map(|v| (v, format!("{v}%")))
            .collect();
        let positions = (0..=20).map(|i| (i * 5, format!("{}%", i * 5))).collect();
        let opacity = (1..=10).map(|i| (i * 10, format!("{}%", i * 10))).collect();
        let fonts = [
            "Roboto",
            "Plus Jakarta Sans",
            "Noto Sans",
            "DejaVu Sans",
            "Arial",
            "Liberation Sans",
            "Ubuntu",
            "monospace",
        ]
        .into_iter()
        .map(|name| (name.to_string(), name.to_string()))
        .collect();
        let subs = col()
            .clip_rounded(1.25 * self.u)
            .child(self.caption_preview(p))
            .child(
                self.lang_setting("sub-language", "Default Subtitles Language", |p| {
                    &mut p.subtitles_language
                }),
            )
            .child(
                self.lang_setting("sub-alt", "Secondary Subtitles Language", |p| {
                    &mut p.secondary_subtitles_language
                }),
            )
            .child(self.toggle(
                "sub-hide",
                "Show only preferred languages for subtitles",
                |p| &mut p.subtitles_hide_other_langs,
            ))
            .child(self.options(
                "sub-size",
                "Default Subtitles Size",
                p.subtitles_size,
                sizes,
                |p, v| p.subtitles_size = v,
            ))
            .child(self.options(
                "sub-pos",
                "Vertical Position",
                p.subtitles_offset,
                positions,
                |p, v| p.subtitles_offset = v,
            ))
            .child(self.options(
                "sub-font",
                "Font",
                p.subtitles_font.clone(),
                fonts,
                |p, v| p.subtitles_font = v,
            ))
            .child(self.options(
                "sub-color",
                "Text color",
                color_code(&p.subtitles_text_color),
                palette(false),
                |p, v| p.subtitles_text_color = v,
            ))
            .child(self.options(
                "sub-bg",
                "Background color",
                color_code(&p.subtitles_background_color),
                palette(true),
                |p, v| p.subtitles_background_color = v,
            ))
            .child(self.options(
                "sub-outline",
                "Outline color",
                color_code(&p.subtitles_outline_color),
                palette(true),
                |p, v| p.subtitles_outline_color = v,
            ))
            .child(self.options(
                "sub-opacity",
                "Opacity",
                p.subtitles_opacity,
                opacity,
                |p, v| p.subtitles_opacity = v,
            ))
            .child(
                self.toggle("sub-auto", "Select subtitles automatically", |p| {
                    &mut p.subtitles_auto_select
                }),
            )
            .child(self.toggle("sub-bold", "Bold", |p| &mut p.subtitles_bold))
            .child(
                self.toggle("sub-ass", "Preserve ASS subtitle styling", |p| {
                    &mut p.ass_subtitles_styling
                }),
            );
        let audio = col()
            .child(self.lang_setting("audio-language", "Audio language", |p| {
                &mut p.audio_language
            }))
            .child(self.lang_setting("audio-alt", "Secondary audio", |p| {
                &mut p.secondary_audio_language
            }));
        let times = &[1, 2, 3, 5, 10, 15, 20, 30, 45, 60, 90, 120];
        let controls = col()
            .child(self.options(
                "seek-step",
                "Seek with arrow keys",
                p.seek_time_duration,
                time_choices(times),
                |p, v| p.seek_time_duration = v,
            ))
            .child(self.options(
                "seek-short",
                "Seek with Shift + arrow keys",
                p.seek_short_time_duration,
                time_choices(times),
                |p, v| p.seek_short_time_duration = v,
            ))
            .child(self.toggle("show-clock", "Show clock", |p| &mut p.show_clock_in_player))
            .child(
                self.toggle("loading-stats", "Show loading statistics", |p| {
                    &mut p.player_loading_statistics
                }),
            );
        let autoplay = col()
            .child(self.toggle("binge", "Auto-play next video", |p| &mut p.binge_watching))
            .child(self.options(
                "next-duration",
                "Next video popup duration",
                p.next_video_notification_duration,
                time_choices(&[0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 60, 90, 120]),
                |p, v| p.next_video_notification_duration = v,
            ));
        let external = col()
            .child(self.options(
                "external",
                "Play in external player",
                p.player_type.clone(),
                vec![
                    (None, "Off".into()),
                    (Some("mpv".into()), "mpv".into()),
                    (Some("vlc".into()), "VLC".into()),
                    (Some("m3u".into()), "M3U playlist".into()),
                ],
                |p, v| p.player_type = v,
            ))
            .child(self.switch(
                "external-mpv-config",
                "Use my config and scripts in external mpv",
                self.s.device.external_mpv_config,
                State::toggle_external_mpv_config,
            ))
            .child(
                self.txt(
                    "External mpv scripts and logs can access the full stream URL.",
                    0.9,
                    400.,
                )
                .color(self.c.muted)
                .wrap()
                .w_full()
                .px(1.25 * self.u)
                .pb(self.u),
            );
        self.groups()
            .child(self.group("Subtitles", subs))
            .child(self.group("Audio", audio))
            .child(self.group("Controls", controls))
            .child(self.group("Auto-play", autoplay))
            .child(self.group("Advanced", external))
    }

    pub(super) fn device_settings(&self) -> El {
        let mut config = row().gap(self.u).center_y().child(
            self.pill("Select…")
                .key("select-mpv")
                .disabled(self.s.device.importing())
                .on_press(|s: &mut State, tx: &mut Tx| s.pick_mpv(tx)),
        );
        if !self.s.device.tuning.is_empty() {
            config = config.child(
                self.pill("Reset")
                    .key("reset-mpv")
                    .on_press(|s: &mut State| s.reset_mpv()),
            );
        }
        let mode = self.s.device.video_mode;
        let outputs = crate::device::VideoMode::ALL
            .into_iter()
            .map(|value| {
                super::Choice::new(value.label(), move |s| s.set_video_mode(value))
                    .checked(value == mode)
            })
            .collect();
        let playback = col()
            .child(self.toggle("surround", "Surround sound", |p| &mut p.surround_sound))
            .child(self.toggle("passthrough", "Audio passthrough", |p| {
                &mut p.audio_passthrough
            }))
            .child(self.toggle("hwdec", "Hardware decoding", |p| &mut p.hardware_decoding))
            .child(self.setting("Video renderer", self.dropdown("video-renderer", self.tr(mode.label()), outputs))
                .help("Automatic uses HDR on compatible Wayland desktops and maps HDR to SDR on other displays. Restart after changing desktop HDR. Renderer changes apply to the next video."))
            .child(
                self.toggle("gpu-video", "Vulkan HDR fallback", |p| {
                    &mut p.gpu_video_processing
                })
                .disabled(!self.m.ctx.profile.settings.hardware_decoding)
                .help("Use Vulkan for HDR conversion if Rune switches to the software renderer. The GPU renderer already converts HDR."),
            )
            .child(self.toggle("pause-minimized", "Pause when minimized", |p| {
                &mut p.pause_on_minimize
            }))
            .child(self.setting("Custom mpv config", config));
        self.groups().child(self.group("Playback", playback)).child(
            self.group(
                "Desktop app",
                col()
                    .child(self.toggle("quit-close", "Quit on close", |p| &mut p.quit_on_close))
                    .child(
                        self.toggle("escape-fullscreen", "Exit fullscreen with Escape", |p| {
                            &mut p.esc_exit_fullscreen
                        }),
                    )
                    .child(self.discord_settings()),
            ),
        )
    }

    fn discord_settings(&self) -> El {
        let enabled =
            self.m.ctx.profile.settings.discord_rpc_enabled && self.s.device.discord_id.is_some();
        let mut controls = col().child(self.switch(
            "discord",
            "Show watching activity on Discord",
            enabled,
            move |s| {
                if enabled {
                    s.set_discord(None);
                } else {
                    s.settings.discord_setup = !s.settings.discord_setup;
                }
            },
        ));
        if self.s.settings.discord_setup && !enabled {
            let u = self.u;
            controls = controls.child(col().key("discord-setup").w_full().px(1.25*u).gap(0.75*u).pb(u)
                .child(self.label("Share catalog titles and playback progress with Discord on this computer. Use the public Application ID from your Discord application.", 0.95, 400.).color(self.c.muted).wrap())
                .child(self.field(
                    text_input(&self.s.settings.discord_id, TextStyle::new(u, 400.)).single_line()
                        .on_edit(|s: &mut State| &mut s.settings.discord_id),
                    "discord-id", "Application ID"
                ).w_full())
                .child(row().w_full().flex_wrap().gap(0.5*u)
                    .child(self.pill("Developer Portal").on_press(|s: &mut State| s.external("https://discord.com/developers/applications")))
                    .child(self.pill("Cancel").key("cancel-discord").on_press(|s: &mut State| {
                        s.settings.discord_id.clear();
                        s.settings.discord_setup = false;
                    }))
                    .child(self.pill("Enable").key("enable-discord").fill(self.c.accent).on_press(|s: &mut State| {
                        s.set_discord(Some(s.settings.discord_id.text.clone()));
                        if s.device.discord_id.is_some() {
                            s.settings.discord_setup = false;
                            s.settings.discord_id.clear();
                        }
                    }))));
        }
        controls
    }

    fn shortcut_row(&self, label: &str, alternatives: &[&str]) -> El {
        let u = self.u;
        let mut combos = row().flex_wrap().justify_end().shrink().min_w(0.);
        for (i, keys) in alternatives.iter().enumerate() {
            let mut combo = row().center_y().my(0.5 * u);
            if i > 0 {
                combo = combo.child(
                    row()
                        .w(3.5 * u)
                        .center()
                        .child(self.label("or", 1., 400.).color(self.c.muted)),
                );
            }
            let mut plus = false;
            for key in keys.split_ascii_whitespace() {
                if matches!(key, "to" | "Hold") {
                    combo = combo.child(self.label(key, 1., 400.).mx(0.75 * u));
                    plus = false;
                    continue;
                }
                if plus {
                    combo = combo.child(row().w(2.5 * u).center().child(self.txt("+", 1., 400.)));
                }
                combo = combo.child(
                    row()
                        .min_w(2.5 * u)
                        .h(2.5 * u)
                        .px(u)
                        .center()
                        .radius(0.25 * u)
                        .shadow(4., 1., Color::srgb(0).alpha(0.55))
                        .fill(self.c.surface)
                        .child(self.txt(key, 1., 500.)),
                );
                plus = true;
            }
            combos = combos.child(combo);
        }
        row()
            .w_full()
            .min_h(3.75 * u)
            .pt(0.1 * u)
            .pb(0.4 * u)
            .px(1.25 * u)
            .gap(1.5 * u)
            .center_y()
            .child(
                self.label(label, 1., 500.)
                    .min_w(8. * u)
                    .grow(1.)
                    .shrink()
                    .wrap(),
            )
            .child(combos)
    }

    fn shortcut_group(&self, title: &str, rows: &[(&str, &[&str])]) -> El {
        let mut content = col();
        for (i, (label, keys)) in rows.iter().enumerate() {
            if i > 0 {
                content = content.child(self.setting_divider());
            }
            content = content.child(self.shortcut_row(label, keys));
        }
        self.group(title, content)
    }

    pub(super) fn shortcuts(&self) -> El {
        self.groups()
            .child(self.shortcut_group(
                "General",
                &[
                    ("Interface zoom", &["Ctrl -", "Ctrl +", "Ctrl 0"]),
                    ("Navigate Between Menus", &["1 to 6"]),
                    ("Go to Search", &["0"]),
                    ("Navigate History", &["Backspace", "Ctrl Backspace"]),
                    ("Toggle Fullscreen", &["F"]),
                    ("Show Shortcuts", &["Ctrl /"]),
                    ("Gamepad Guide", &["Ctrl G"]),
                ],
            ))
            .child(self.shortcut_group(
                "Player",
                &[
                    ("Pause or play", &["Space", "K"]),
                    ("Seek", &["←", "→"]),
                    ("Reload stream", &["Ctrl R", "F5"]),
                    ("Short seek", &["Shift ←", "Shift →"]),
                    ("Seek 10 seconds", &["J", "L"]),
                    ("Jump to percentage", &["0 to 9"]),
                    ("Volume", &["↑", "↓"]),
                    ("Mute", &["M"]),
                    ("Playback speed", &["[", "]"]),
                    ("Temporary 2× speed", &["Hold Space"]),
                    ("Subtitles", &["S"]),
                    ("Toggle subtitles", &["C"]),
                    ("Default Subtitles Size", &["-", "+"]),
                    ("Subtitle delay", &["G", "H"]),
                    ("Audio tracks", &["A"]),
                    ("Playback speed menu", &["R"]),
                    ("Video scaling", &["V"]),
                    ("Episodes and details", &["I"]),
                    ("Playback information", &["Shift I"]),
                    ("Streaming statistics", &["D"]),
                    ("Next video", &["Shift N"]),
                    ("Fullscreen", &["F"]),
                ],
            ))
            .child(self.shortcut_group(
                "Desktop",
                &[
                    ("Search", &["Ctrl K", "Ctrl F"]),
                    ("Open file…", &["Ctrl O"]),
                    ("Refresh", &["Ctrl R", "F5"]),
                    ("Back", &["Esc", "Alt ←"]),
                    ("Forward", &["Alt →"]),
                    ("Fullscreen", &["F11"]),
                    ("Quit", &["Ctrl Q"]),
                ],
            ))
    }
}

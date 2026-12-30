mod controls;
mod info;
mod menus;
mod prompts;
mod transcript;

use rune::{Color, El, SurfaceFit, Tx, col, el, row};
use rune_playback::Track;
use stremio_core::{models::common::Loadable, types::player::VideoScale};

use super::{Choice, Ui, button};
use crate::{
    State,
    playback::{InfoPanel, Playing, web},
};

pub(super) fn track_label(track: &Track) -> String {
    let mut parts = Vec::new();
    if let Some(lang) = &track.language {
        parts.push(lang.to_uppercase());
    }
    if let Some(title) = &track.title {
        parts.push(title.clone());
    }
    if let Some(codec) = &track.codec {
        parts.push(codec.to_uppercase());
    }
    if parts.is_empty() {
        format!("Track {}", track.id)
    } else {
        parts.join(" · ")
    }
}

impl Ui<'_> {
    pub(super) fn player_view(&self, p: &Playing) -> El {
        let u = self.u;
        let black = Color::srgb(0);
        let fit = match p.scale {
            VideoScale::Contain => SurfaceFit::Fit,
            VideoScale::Cover => SurfaceFit::Fill,
            VideoScale::Fill => SurfaceFit::Stretch,
        };
        let mut window = col()
            .key("player")
            .w_full()
            .h_full()
            .fill(black)
            .clip_soft(0.)
            .on_pointer_move(|s: &mut State, _| {
                if let Some(p) = &mut s.playing {
                    p.reveal();
                }
            })
            .on_layout_tx(|s: &mut State, [_, _, w, h], tx| {
                if let Some(p) = &s.playing {
                    p.player.set_max_frame_size(
                        (w * tx.scale()).round() as u32,
                        (h * tx.scale()).round() as u32,
                    );
                    tx.live_only();
                }
            });
        let video = el().key("video").w_full().h_full();
        let video = if p.state.renderer.shared() {
            video.native_surface(&p.surface, fit)
        } else {
            video.pixels_fit(&p.pixels, fit)
        };
        let video = video
            .on_press(|s: &mut State| {
                if let Some(p) = &mut s.playing {
                    p.toggle();
                }
            })
            .on_double_press(|_: &mut State, tx: &mut Tx| tx.toggle_full_screen());
        window = window.child(video);
        if let Some(remote) = &p.cast.remote {
            window = window.child(
                col()
                    .key("casting")
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .center()
                    .gap(u)
                    .fill(black.alpha(0.84))
                    .child(self.icon("cast-connected", 5., self.c.accent))
                    .child(
                        self.txt(format!("Casting to {}", remote.name), 1.55, 600.)
                            .max_w(self.w * 0.7)
                            .truncate(),
                    )
                    .child(
                        self.pill("Stop casting")
                            .key("cast-stop")
                            .on_press(State::cast_menu),
                    ),
            );
        }
        let state = &p.state;
        if let Some(error) = p.load_error() {
            let mut buttons = row()
                .gap(u)
                .child(
                    self.pill("Retry")
                        .key("retry-media")
                        .on_press(|s: &mut State| s.retry_media()),
                )
                .child(
                    self.pill("Back")
                        .key("leave-media")
                        .on_press(State::close_player),
                );
            if let Some(meta) = &p.selection.meta_request {
                let page = crate::Page::details(
                    &meta.path.r#type,
                    &meta.path.id,
                    p.selection
                        .stream_request
                        .as_ref()
                        .map(|r| r.path.id.as_str()),
                );
                buttons = buttons.child(
                    self.pill("Other streams")
                        .key("alternate-streams")
                        .on_press(move |s: &mut State| s.go(page.clone())),
                );
            }
            let service =
                p.url.origin() == self.m.ctx.profile.settings.streaming_server_url.origin();
            let youtube = crate::links::youtube_watch_url(&p.selection.stream);
            let message = if service && !self.m.server.settings.is_ready() {
                buttons = buttons.child(
                    self.pill("Streaming settings")
                        .on_press(|s: &mut State| s.streaming_page()),
                );
                "The streaming server is unavailable. Start Stremio Service or check your server URL."
            } else if youtube.is_some() {
                "This YouTube video could not play here. Retry or open it in your browser."
            } else {
                error.as_str()
            };
            if let Some(url) = youtube {
                buttons = col().center().gap(u).child(buttons).child(
                    self.pill("Open on YouTube")
                        .key("open-youtube")
                        .on_press(move |s: &mut State| s.external(url.as_str())),
                );
            }
            window = window.child(
                col()
                    .key("player-error")
                    .fill(black.alpha(0.8))
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .center()
                    .gap(1.5 * u)
                    .child(self.icon("warning", 4., self.c.muted))
                    .child(self.label("Playback error", 1.6, 600.))
                    .child(
                        self.txt(message, 1., 400.)
                            .color(self.c.muted)
                            .wrap()
                            .max_w(self.w * 0.7),
                    )
                    .child(buttons),
            );
        } else if p.slow_seek {
            let seeking = format!("Still seeking to {}", crate::playback::time(p.position()));
            window = window.child(
                col()
                    .key("slow-seek")
                    .absolute(self.w / 2. - 9. * u, self.h / 2. - 4. * u)
                    .w(18. * u)
                    .center()
                    .gap(u)
                    .padding(u)
                    .radius(u)
                    .fill(black.alpha(0.8))
                    .child(self.txt(seeking, 1.1, 500.))
                    .child(
                        self.pill("Reload stream")
                            .key("reload-after-seek")
                            .on_press(State::retry_media),
                    ),
            );
        } else if state.loading || state.buffering {
            let message = state
                .buffering_percent
                .map(|v| format!("Buffering {v}%"))
                .unwrap_or_else(|| "Loading…".to_owned());
            window = window.child(
                col()
                    .key("buffering")
                    .absolute(0., self.h / 2. - 3. * u)
                    .w_full()
                    .center()
                    .gap(u)
                    .child(self.image("stremio_symbol.png", 4.))
                    .child(self.txt(message, 1.1, 500.)),
            );
        } else if state.eof {
            window = window.child(
                button("Replay")
                    .key("replay")
                    .absolute(self.w / 2. - 3. * u, self.h / 2. - 3. * u)
                    .size(6. * u, 6. * u)
                    .radius(3. * u)
                    .fill(black.alpha(0.65))
                    .child(self.icon("replay", 3., self.c.fg))
                    .on_press(|s: &mut State| {
                        if let Some(p) = &mut s.playing {
                            p.toggle();
                        }
                    }),
            );
        }
        if p.info == Some(InfoPanel::Playback) && p.cast.remote.is_none() {
            window = window.child(self.video_info(p));
        }
        if let Some(request) = &p.torrent
            && p.show_statistics(|| self.m.ctx.profile.settings.player_loading_statistics)
        {
            let mut info = col()
                .key("network-info")
                .absolute(self.w - 25. * u, 6.5 * u)
                .w(23. * u)
                .radius(u)
                .padding(1.5 * u)
                .gap(0.7 * u)
                .fill(self.c.popup.alpha(0.96))
                .child(self.label("Streaming statistics", 1.2, 600.));
            let stats = self
                .m
                .server
                .statistics
                .as_ref()
                .and_then(Loadable::ready)
                .filter(|v| v.info_hash.eq_ignore_ascii_case(&request.info_hash));
            if let Some(v) = stats {
                use super::service::bytes;
                for (label, value) in [
                    ("Peers", v.peers.to_string()),
                    (
                        "Download speed",
                        format!("{}/s", bytes(v.download_speed as u64)),
                    ),
                    (
                        "Upload speed",
                        format!("{}/s", bytes(v.upload_speed as u64)),
                    ),
                    ("Downloaded", bytes(v.downloaded)),
                    ("Uploaded", bytes(v.uploaded)),
                ] {
                    info = info.child(
                        row()
                            .w_full()
                            .justify_between()
                            .child(self.label(label, 0.96, 400.).color(self.c.muted))
                            .child(self.txt(value, 0.96, 600.)),
                    );
                }
            } else {
                info = info.child(
                    self.label(
                        if self.m.server.settings.is_ready() {
                            "Waiting for torrent information…"
                        } else {
                            "Server offline"
                        },
                        0.95,
                        400.,
                    )
                    .color(self.c.muted),
                );
            }
            window = window.child(info);
        }
        if p.volume_changed.is_some() {
            let volume = if state.muted { 0. } else { state.volume };
            window = window.child(
                row()
                    .key("volume-indicator")
                    .absolute(0., self.h - 13.5 * u)
                    .w_full()
                    .center()
                    .child(
                        row()
                            .gap(0.65 * u)
                            .px(1.25 * u)
                            .h(3.1 * u)
                            .radius(2. * u)
                            .center_y()
                            .fill(black.alpha(0.62))
                            .child(self.icon(
                                if volume <= 0. {
                                    "volume-mute"
                                } else {
                                    "volume-high"
                                },
                                1.65,
                                self.c.fg,
                            ))
                            .child(self.txt(format!("{volume:.0}%"), 1.2, 600.)),
                    ),
            );
        }
        if p.speeding() {
            window = window.child(
                row().absolute(0., 6. * u).w_full().center().child(
                    self.label("2×  ▶▶", 1.2, 600.)
                        .px(u)
                        .py(0.6 * u)
                        .radius(u)
                        .fill(black.alpha(0.65)),
                ),
            );
        }
        if p.loading_subtitle() && p.controls {
            window = window.child(
                row()
                    .absolute(0., self.h - 13. * u)
                    .w_full()
                    .center()
                    .child(
                        self.label("Loading subtitles…", 1., 500.)
                            .padding(0.65 * u)
                            .radius(u)
                            .fill(black.alpha(0.6)),
                    ),
            );
        }
        if let Some(prompt) = self.playback_prompt(p) {
            window = window.child(prompt);
        }
        if p.controls || self.s.menu.is_some() {
            let mut header = row()
                .key("player-header")
                .absolute(0., 0.)
                .w_full()
                .h(8. * u)
                .px(1.3 * u)
                .gap(u)
                .pb(2.75 * u)
                .center_y()
                .linear_gradient(
                    std::f32::consts::PI,
                    [(0., black.alpha(0.35)), (1., black.alpha(0.))],
                )
                .child(
                    self.control("chevron-back", "Back", "exit-player")
                        .on_press(State::close_player),
                )
                .child(
                    self.txt(p.heading(self.m), 1.25, 500.)
                        .key("player-title")
                        .grow(1.)
                        .truncate(),
                );
            if self.m.ctx.profile.settings.show_clock_in_player {
                header = header.child(self.txt(
                    chrono::Local::now().format("%H:%M").to_string(),
                    1.15,
                    500.,
                ));
            }
            window = window.child(
                header.child(
                    self.control(
                        if self.fullscreen {
                            "minimize"
                        } else {
                            "maximize"
                        },
                        "Toggle fullscreen",
                        "player-fullscreen",
                    )
                    .on_press(|_: &mut State, tx: &mut Tx| tx.toggle_full_screen()),
                ),
            );
            window = window.child(self.controls(p));
        }
        if p.drawer {
            window = window.child(self.episode_drawer(p));
        }
        if !matches!(p.cast.panel, crate::casting::Panel::Closed) {
            window = window.child(self.cast_panel(p));
        }
        window
    }

    fn player_options(&self, p: &Playing) -> Vec<Choice> {
        let mut options = vec![Choice::new("Restart video", |s| {
            if let Some(p) = &mut s.playing {
                p.seek(0.);
                let _ = p.player.set_paused(false);
            }
        })];
        if !p.state.loading {
            options.push(Choice::new("Reload stream", State::retry_media));
        }
        let private = crate::engine::server::downloader(&p.url).unwrap_or(true);
        if web(&p.url) && !private {
            let url = p.url.clone();
            options.push(Choice::with_tx("Copy stream link", move |s, tx| {
                tx.copy(url.as_str());
                s.tell("Link copied");
            }));
            options.push(Choice::download(
                p.url.clone(),
                p.title.clone(),
                &p.selection.stream,
            ));
        }
        if !private
            && p.selection
                .stream
                .behavior_hints
                .proxy_headers
                .as_ref()
                .is_none_or(|h| h.request.is_empty())
        {
            for (kind, label) in [
                ("mpv", "Open in mpv"),
                ("vlc", "Open in VLC"),
                ("m3u", "Save M3U playlist…"),
            ] {
                let (url, position) = (p.url.clone(), p.position());
                options.push(Choice::new(label, move |s| {
                    s.use_external_player(kind, &url, Some(position));
                }));
            }
        }
        let size = p
            .stream_state
            .subtitle_size
            .unwrap_or(self.m.ctx.profile.settings.subtitles_size as f32);
        for delta in [-10., 10.] {
            let next = (size + delta).clamp(20., 300.);
            options.push(Choice::new(
                format!("Subtitle size · {next:.0}%"),
                move |s| {
                    if let Some(p) = &mut s.playing {
                        p.size_subtitles(delta, &s.core);
                    }
                },
            ));
        }
        options.push(
            Choice::new("Playback information", |s| {
                if let Some(p) = &mut s.playing {
                    p.toggle_info(InfoPanel::Playback);
                }
            })
            .checked(p.info == Some(InfoPanel::Playback)),
        );
        options
    }
}

impl State {
    pub(crate) fn open_subtitle(&mut self, path: &std::path::Path) {
        if let Some(p) = &mut self.playing
            && let Err(message) = p.local_subtitle(path)
        {
            self.tell(message);
        }
    }
}

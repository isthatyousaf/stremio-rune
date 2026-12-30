//! Live, source-independent diagnostics. Never display stream URLs or headers.
use rune::{El, col, row};
use rune_playback::{Renderer, TrackKind};

use super::{Playing, Ui};
use crate::{State, playback::web, ui::service::bytes};

impl Ui<'_> {
    pub(super) fn video_info(&self, p: &Playing) -> El {
        let s = &p.state;
        let u = self.u;
        let w = (31. * u).min(self.w - 4. * u);
        let (width, height) = s.video_size.unwrap_or_default();
        let mut info = col()
            .key("playback-info")
            .absolute(2. * u, 6. * u)
            .w(w)
            .padding(1.25 * u)
            .gap(0.58 * u)
            .radius(u)
            .fill(self.c.popup.alpha(0.96))
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(self.label("Playback information", 1.15, 650.))
                    .child(
                        self.icon("close", 1.35, self.c.muted)
                            .key("hide-playback-info")
                            .on_press(|s: &mut State| {
                                if let Some(p) = &mut s.playing {
                                    p.info = None;
                                }
                            }),
                    ),
            );
        let renderer = match s.renderer {
            Renderer::DmaBuf | Renderer::Hdr(_) => "OpenGL → Vulkan · DMA-BUF",
            Renderer::OpenGl => "OpenGL · frame copy",
            Renderer::Software => "Software",
        };
        let range = match s.transfer.as_deref() {
            _ if s.color_matrix.as_deref() == Some("dolbyvision") => "Dolby Vision",
            Some("pq") => "HDR · PQ",
            Some("hlg") => "HDR · HLG",
            _ => "SDR",
        };
        let codec = |kind| {
            s.selected_track(kind)
                .and_then(|t| t.codec.as_deref())
                .map_or_else(|| "–".to_owned(), str::to_uppercase)
        };
        let fps = s
            .frame_rate
            .map_or(String::new(), |f| format!(" · {f:.2} fps"));
        let decoder = s.hwdec.as_deref().unwrap_or("Software");
        let sync = s
            .av_sync
            .map_or_else(|| "–".into(), |t| format!("{:+.0} ms", t * 1000.));
        let mut values = vec![
            ("Video", format!("{width} × {height}{fps}")),
            ("Source", format!("{} · {range}", codec(TrackKind::Video))),
            ("Decoder", decoder.to_owned()),
            ("Renderer", renderer.to_owned()),
        ];
        if let Renderer::Hdr(peak) = s.renderer {
            values.push(("Output", format!("HDR · scRGB · {peak} nits")));
        } else if range != "SDR" {
            let reason = if p.video_mode != crate::device::VideoMode::Auto {
                "renderer setting"
            } else if self.s.display.peak().is_none() {
                "no HDR display signal"
            } else if !self.s.display.linear() {
                "window format"
            } else {
                "GPU fallback"
            };
            values.push(("Output", format!("SDR · {reason}")));
        }
        if s.color_matrix.as_deref() == Some("dolbyvision") {
            let label = match (s.output_matrix.as_deref(), s.output_transfer.as_deref()) {
                (Some("bt.2020-ncl"), Some("pq")) => "BT.2020 PQ",
                (Some("bt.709"), Some("bt.1886" | "srgb")) => "BT.709 SDR",
                _ => "Unavailable",
            };
            values.push(("DV conversion", label.to_owned()));
        }
        if let Some(name) = &s.gpu {
            values.push(("GPU", name.split('/').next().unwrap_or(name).to_owned()));
        }
        if web(&p.url) {
            let value = match p.download() {
                Some((rate, real_debrid)) => {
                    let rate =
                        rate.map_or_else(|| "Measuring…".to_owned(), |n| format!("{}/s", bytes(n)));
                    let source = if real_debrid { " · Real-Debrid" } else { "" };
                    format!("{rate}{source}")
                }
                None => "Unavailable".to_owned(),
            };
            values.push(("Download speed", value));
        }
        values.extend([
            ("Audio", codec(TrackKind::Audio)),
            ("A/V sync", sync),
            ("Speed", format!("{:.2}×", s.speed)),
            (
                "Frames",
                format!(
                    "{} · {} dropped",
                    s.rendered_frames,
                    s.dropped_frames + s.decoder_drops
                ),
            ),
        ]);
        for (label, value) in values {
            info = info.child(
                row()
                    .w_full()
                    .justify_between()
                    .child(self.label(label, 0.95, 450.).color(self.c.muted))
                    .child(self.txt(value, 0.95, 600.).max_w(w - 10. * u).truncate()),
            );
        }
        info
    }
}

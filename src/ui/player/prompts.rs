//! Intro, credits, and upcoming programs use the timestamps supplied by Core.
use super::{Playing, State, Ui, button};
use chrono::Utc;
use rune::{Align, El, SurfaceFit, col, el, row};
use stremio_core::types::{player::IntroOutro, profile::Settings};
use url::Url;

#[derive(Debug, PartialEq)]
enum Prompt {
    Intro(u64),
    Credits,
    Next,
}

fn at_position(
    time: u64,
    duration: u64,
    markers: Option<&IntroOutro>,
    has_next: bool,
    settings: &Settings,
) -> Option<Prompt> {
    if time >= duration {
        return None;
    }
    if let Some(intro) = markers.and_then(|m| m.intro.as_ref())
        && (intro.from..intro.to).contains(&time)
        && time - intro.from < 15_000
    {
        return Some(Prompt::Intro(intro.to.min(duration)));
    }
    let credits = markers
        .and_then(|m| m.outro)
        .is_some_and(|start| start > 0 && start <= time && duration - start >= 5_000);
    if has_next && settings.binge_watching {
        let notify = u64::from(settings.next_video_notification_duration);
        if notify > 0 && (credits || duration - time <= notify) {
            return Some(Prompt::Next);
        }
    } else if credits {
        return Some(Prompt::Credits);
    }
    None
}

impl Ui<'_> {
    pub(super) fn playback_prompt(&self, p: &Playing) -> Option<El> {
        if p.drawer
            || p.state.eof
            || p.state.loading
            || self.s.menu.is_some()
            || p.cast.remote.is_some()
            || !matches!(p.cast.panel, crate::casting::Panel::Closed)
        {
            return None;
        }
        let player = &self.m.player;
        let settings = &self.m.ctx.profile.settings;
        if let Some(live) = &player.live {
            let current = live.current_program.as_ref()?;
            let remaining = (current.epg_info.as_ref()?.end_time - Utc::now()).num_milliseconds();
            if !settings.binge_watching
                || remaining <= 0
                || remaining > i64::from(settings.next_video_notification_duration)
                || p.dismissed_program.as_ref() == Some(&current.id)
            {
                return None;
            }
            return Some(self.next_prompt(
                p,
                &live.next_program.as_ref()?.title,
                Some(current.id.clone()),
            ));
        }
        let next = p.next_title(self.m);
        let duration = (p.state.duration? * 1000.) as u64;
        let time = (p.position() * 1000.) as u64;
        let markers = player.series_info.as_ref().and(player.intro_outro.as_ref());
        let prompt = at_position(time, duration, markers, next.is_some(), settings)?;
        if matches!(prompt, Prompt::Intro(_)) && p.intro_cancelled
            || !matches!(prompt, Prompt::Intro(_)) && p.next_cancelled
        {
            return None;
        }
        Some(match prompt {
            Prompt::Intro(end) => self.skip_prompt(true, end),
            Prompt::Credits => self.skip_prompt(false, duration),
            Prompt::Next => self.next_prompt(p, next?, None),
        })
    }

    fn skip_prompt(&self, intro: bool, end: u64) -> El {
        let u = self.u;
        let (label, key) = if intro {
            ("Skip intro", "skip-intro")
        } else {
            ("Skip outro", "skip-outro")
        };
        let action = |label: &str| {
            button(self.tr(label))
                .h(3.5 * u)
                .px(u)
                .gap(0.5 * u)
                .radius(1.75 * u)
                .fill(self.c.popup)
                .hover(self.c.accent)
        };
        row()
            .key("skip-prompt")
            .absolute(2. * u, self.h - 13.5 * u)
            .w(self.w - 4. * u)
            .gap(0.5 * u)
            .justify_end()
            .child(
                action("Dismiss")
                    .key("dismiss-skip")
                    .child(self.label("Dismiss", 1., 500.))
                    .on_press(move |s: &mut State| {
                        if let Some(p) = &mut s.playing {
                            if intro {
                                p.intro_cancelled = true;
                            } else {
                                p.next_cancelled = true;
                            }
                        }
                    }),
            )
            .child(
                action(label)
                    .key(key)
                    .child(self.icon("skip-forward", 1.5, self.c.fg))
                    .child(self.label(label, 1., 500.))
                    .on_press(move |s: &mut State| {
                        if let Some(p) = &mut s.playing {
                            if !intro {
                                p.next_cancelled = true;
                            }
                            p.seek(end as f64 / 1000.);
                        }
                    }),
            )
    }

    fn next_prompt(&self, p: &Playing, title: &str, program: Option<String>) -> El {
        let u = self.u;
        let player = &self.m.player;
        let live = program.is_some();
        let upcoming = if live {
            player.live.as_ref().and_then(|l| l.next_program.as_ref())
        } else {
            player.next_video.as_ref()
        };
        let meta = player
            .meta_item
            .as_ref()
            .and_then(|m| m.content.as_ref()?.ready())
            .map(|m| &m.preview);
        let hidden = self.m.ctx.profile.settings.hide_spoilers
            && upcoming.is_some_and(|v| v.series_info.is_some());
        let name = meta.map(|m| m.name.as_str()).unwrap_or_else(|| {
            if p.queue().is_some() {
                self.tr("Play queue")
            } else {
                &p.title
            }
        });
        let title = if let Some(series) = upcoming.and_then(|v| v.series_info.as_ref()) {
            let text = if hidden { self.tr("Episode") } else { title };
            format!("{text} (S{}E{})", series.season, series.episode)
        } else {
            title.to_owned()
        };
        let thumbnail = upcoming
            .filter(|_| !hidden)
            .and_then(|v| Url::parse(v.thumbnail.as_deref()?).ok());
        let poster = thumbnail.as_ref().or_else(|| meta?.poster.as_ref());
        let mut cover = el().w(11.5 * u).h_full().fill(self.c.surface).center();
        cover = if let Some(url) = poster {
            cover.child(
                self.s
                    .art
                    .picture(Some(url), SurfaceFit::Fill)
                    .w_full()
                    .h_full(),
            )
        } else {
            cover.child(self.icon("movies-outline", 5., self.c.faint))
        };
        let mut buttons = row().w_full().gap(u).px(u);
        let button_for = |label: &str, icon: &'static str| {
            button(self.tr(label))
                .w(0.)
                .grow(1.)
                .h(3.5 * u)
                .gap(0.65 * u)
                .radius(1.75 * u)
                .hover(self.c.hover)
                .child(self.icon(icon, 1.4, self.c.fg))
                .child(self.label(label, 1., 500.).truncate().shrink())
        };
        buttons = buttons.child(
            button_for("Dismiss", "close")
                .key("dismiss-next")
                .fill(self.c.surface)
                .on_press(move |s: &mut State| {
                    if let Some(p) = &mut s.playing {
                        if let Some(id) = program.as_ref() {
                            p.dismissed_program = Some(id.clone());
                        } else {
                            p.next_cancelled = true;
                        }
                    }
                }),
        );
        if !live {
            buttons = buttons.child(
                button_for("Watch now", "play")
                    .key("watch-now")
                    .fill(self.c.accent)
                    .on_press(State::next_video),
            );
        }
        let height = (self.h - 10.5 * u).clamp(9.5 * u, 13. * u);
        let y = (self.h - 9.5 * u - height).max(0.5 * u);
        row()
            .key("next-video")
            .absolute(self.w - 40. * u, y)
            .w(38. * u)
            .h(height)
            .radius(1.25 * u)
            .clip_rounded(1.25 * u)
            .fill(self.c.popup)
            .child(cover)
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .h_full()
                    .py(u)
                    .justify_between()
                    .child(
                        col()
                            .w_full()
                            .px(1.5 * u)
                            .gap(0.5 * u)
                            .child(
                                row()
                                    .gap(0.35 * u)
                                    .w_full()
                                    .child(self.label("Next on", 1., 700.))
                                    .child(
                                        self.txt(name, 1., 700.)
                                            .color(self.c.accent)
                                            .truncate()
                                            .shrink(),
                                    ),
                            )
                            .child(
                                self.txt(title, 1.1, 500.)
                                    .w_full()
                                    .align(Align::Start)
                                    .wrap()
                                    .max_lines(2),
                            ),
                    )
                    .child(buttons),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stremio_core::types::player::IntroData;

    #[test]
    fn intro_dismisses_after_fifteen_seconds_and_credits_respect_autoplay() {
        let markers = IntroOutro {
            intro: Some(IntroData {
                from: 5_000,
                to: 32_000,
                duration: None,
            }),
            outro: Some(90_000),
        };
        let mut settings = Settings {
            binge_watching: true,
            next_video_notification_duration: 2_000,
            ..Default::default()
        };
        let at = |t, next, prefs: &Settings| at_position(t, 100_000, Some(&markers), next, prefs);
        assert_eq!(at(5_000, true, &settings), Some(Prompt::Intro(32_000)));
        assert_eq!(at(20_000, true, &settings), None);
        assert_eq!(at(85_000, true, &settings), None);
        assert_eq!(at(90_000, true, &settings), Some(Prompt::Next));
        assert_eq!(at(90_000, false, &settings), Some(Prompt::Credits));
        settings.next_video_notification_duration = 0;
        assert_eq!(at(99_000, true, &settings), None);
        settings.binge_watching = false;
        assert_eq!(at(99_000, true, &settings), Some(Prompt::Credits));
        assert_eq!(at(100_000, true, &settings), None);
    }
}

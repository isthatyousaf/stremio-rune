use std::{
    fs::File,
    io::Read,
    sync::Arc,
    time::{Duration, Instant},
};

use rune_playback::TrackKind;
use stremio_core::{
    models::common::Loadable,
    runtime::msg::{ActionPlayer, SupporterSubtitlesAutoSyncArgs},
    types::resource::Subtitles,
};
use tokio::sync::oneshot;

use super::{Line, Playing, Source, lang_matches, lines};
use crate::{
    State,
    engine::{Desktop, Engine, IO},
};

#[derive(Default)]
pub(super) struct Synchronization {
    pub(super) requested: Option<Instant>,
    pub(super) offset: i64,
    parsing: Option<oneshot::Receiver<Vec<Line>>>,
    transcript: Option<Arc<[Line]>>,
    matches: std::cell::RefCell<(String, Arc<[usize]>)>,
}

impl Synchronization {
    pub(super) fn clear_transcript(&mut self) {
        self.parsing = None;
        self.transcript = None;
        self.matches.take();
    }
}

fn best_subtitle<'a>(
    tracks: impl Iterator<Item = &'a Subtitles>,
    lang: &str,
    current: Option<&Subtitles>,
) -> Option<Subtitles> {
    tracks
        .filter(|s| lang_matches(lang, &s.lang))
        .filter(|s| s.sub_group == Some(0) || s.sub_group_offset.is_some())
        .min_by_key(|s| {
            (
                s.sub_group != Some(0),
                current.is_none_or(|old| s.url != old.url),
            )
        })
        .cloned()
}

impl State {
    pub(crate) fn start_auto_sync(&mut self) {
        let Some(p) = self.playing.as_mut() else {
            return;
        };
        let args = {
            let m = self.core.read();
            if !m.ctx.profile.has_premium::<Desktop>()
                || p.syncing()
                || !m.player.auto_sync_ready(&m.ctx.profile)
            {
                return;
            }
            let selected = p.state.selected_track(TrackKind::Subtitle);
            let sub = p.subtitle_source().and_then(Source::addon);
            let base = sub.and_then(|s| {
                m.player
                    .subtitles
                    .iter()
                    .find(|page| {
                        page.content
                            .as_ref()
                            .and_then(Loadable::ready)
                            .is_some_and(|subs| subs.iter().any(|entry| entry.url == s.url))
                    })
                    .map(|page| page.request.base.clone())
            });
            SupporterSubtitlesAutoSyncArgs {
                subtitles_language: sub
                    .map(|s| s.lang.clone())
                    .or_else(|| selected.and_then(|track| track.language.clone()))
                    .or_else(|| m.ctx.profile.settings.subtitles_language.clone()),
                subtitles_disabled: selected.is_none(),
                addon_transport_url: base,
                subtitle_id: sub.map(|s| s.id.clone()),
                subtitle_url: sub.map(|s| s.url.clone()),
                ..Default::default()
            }
        };
        p.captions.sync.requested = Some(Instant::now());
        self.core
            .player(ActionPlayer::SupporterSubtitlesAutoSync(Some(args)));
    }

    pub(crate) fn open_transcript(&mut self) {
        if !self.core.read().ctx.profile.has_premium::<Desktop>() {
            return;
        }
        let Some(p) = &mut self.playing else {
            return;
        };
        let Some(source) = p.subtitle_source() else {
            return;
        };
        let path = source.path().to_owned();
        if p.captions.sync.transcript.is_none() {
            let wake = self.wake.clone();
            let (send, receive) = oneshot::channel();
            p.captions.sync.parsing = Some(receive);
            IO.spawn_blocking(move || {
                let mut data = Vec::new();
                let lines = match File::open(path)
                    .and_then(|f| f.take(8 * 1024 * 1024).read_to_end(&mut data))
                {
                    Ok(_) => lines::parse(&data),
                    Err(_) => Vec::new(),
                };
                if send.send(lines).is_ok() {
                    wake();
                }
            });
        }
        self.input.clear();
        self.popup("live-sync");
    }
}

impl Playing {
    fn subtitle_source(&self) -> Option<&Source> {
        let selected = self.state.selected_track(TrackKind::Subtitle)?;
        self.captions.loaded.get(&selected.id)
    }

    pub fn can_show_transcript(&self) -> bool {
        self.subtitle_source().is_some()
    }
    pub fn transcript(&self) -> Option<&Arc<[Line]>> {
        self.captions.sync.transcript.as_ref()
    }
    pub fn matching_lines(&self, query: &str) -> Option<Arc<[usize]>> {
        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        let mut matches = self.captions.sync.matches.borrow_mut();
        if matches.0 != query {
            let lower = query.to_lowercase();
            let lines = self
                .transcript()?
                .iter()
                .enumerate()
                .filter_map(|(index, line)| {
                    line.text.to_lowercase().contains(&lower).then_some(index)
                })
                .collect::<Vec<_>>();
            *matches = (query.to_owned(), lines.into());
        }
        Some(matches.1.clone())
    }

    pub fn syncing(&self) -> bool {
        self.captions.sync.requested.is_some()
    }

    pub(super) fn apply_offset(&mut self, ms: i64) {
        let offset = ms.clamp(-3_600_000, 3_600_000);
        self.captions.sync.offset = offset;
        let manual = self.stream_state.subtitle_delay.unwrap_or_default();
        let _ = self
            .player
            .set_subtitle_delay(manual.saturating_add(offset) as f64 / 1000.);
    }

    pub(in crate::playback) fn poll_subtitle_sync(
        &mut self,
        core: &Engine,
        wake: &rune::Waker,
        tx: &mut rune::Tx,
    ) -> Result<bool, &'static str> {
        let mut changed = false;
        if let Some(rx) = &mut self.captions.sync.parsing {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => {}
                result => {
                    self.captions.sync.parsing = None;
                    self.captions.sync.transcript = Some(Arc::from(result.unwrap_or_default()));
                    changed = true;
                }
            }
        }
        let Some(start) = self.captions.sync.requested else {
            return Ok(changed);
        };
        let m = core.read();
        let status = m.player.supporter_subtitles.auto_sync.as_ref();
        if status.is_none_or(|v| v.result.is_loading()) && start.elapsed() < Duration::from_secs(45)
        {
            tx.wake_after(Duration::from_secs(45).saturating_sub(start.elapsed()));
            return Ok(changed);
        }
        self.captions.sync.requested = None;
        let Some(sync) = status else {
            return Err("Auto Sync is unavailable right now.");
        };
        let Some(summary) = sync.result.ready() else {
            return Err("Auto Sync could not analyze these subtitles.");
        };
        let current = self.subtitle_source().and_then(Source::addon);
        let Some(lang) = sync.context.subtitles_language.as_deref().or(m
            .ctx
            .profile
            .settings
            .subtitles_language
            .as_deref())
        else {
            return Err("Choose a subtitle language first.");
        };
        let best = best_subtitle(
            m.player
                .subtitles
                .iter()
                .filter_map(|page| page.content.as_ref()?.ready())
                .flatten(),
            lang,
            current,
        );
        let offset = summary.matched_offset_ms;
        drop(m);
        if let Some(best) = best {
            self.fetch_subtitle(best, core, wake.clone());
        } else if let Some(delay) = offset {
            self.apply_offset(delay);
        } else {
            return Err("No usable Auto Sync variants were found for this video.");
        };
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefer_matching_language_then_group_zero_then_current_variant() {
        let sub = |id: &str, language: &str, group, delay| Subtitles {
            id: id.to_owned(),
            url: format!("https://example.invalid/{id}").parse().unwrap(),
            lang: language.into(),
            label: None,
            sub_group: group,
            sub_group_offset: delay,
            fonts: vec![],
        };
        let all = [
            sub("one", "fra", Some(0), None),
            sub("two", "eng", Some(4), Some(-1850)),
            sub("three", "eng", Some(0), None),
            sub("four", "en", Some(0), None),
            sub("five", "es", None, None),
        ];
        assert!(best_subtitle(all.iter(), "es", None).is_none());
        assert_eq!(
            best_subtitle(all[..2].iter(), "en", None)
                .unwrap()
                .sub_group_offset,
            Some(-1850)
        );
        assert_eq!(
            best_subtitle(all.iter(), "eng", Some(&all[1])).unwrap().id,
            "three"
        );
        assert_eq!(
            best_subtitle(all.iter(), "eng", Some(&all[3])).unwrap().id,
            "four"
        );
    }
}

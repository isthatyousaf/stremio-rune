//! libmpv sends a media file's headers to all of its HTTP requests. Fetch
//! add-on subtitles separately and hand mpv a temporary file instead.
mod lines;
mod sync;
pub(crate) use lines::Line;

use super::{Playing, TrackSetup, web};
use crate::engine::{Engine, GET, IO, Models, bounded};
use rune_playback::{ErrorKind, TrackKind};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use stremio_core::{
    models::common::Loadable,
    types::{profile::Settings, resource::Subtitles, streams::SubtitleTrack},
};
use tempfile::NamedTempFile;
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct Captions {
    automatic: bool,
    previous: Option<i64>,
    fetching: Option<oneshot::Receiver<Option<(NamedTempFile, Subtitles)>>>,
    loading: Option<Loading>,
    loaded: std::collections::BTreeMap<i64, Source>,
    sync: sync::Synchronization,
}

struct Loading {
    source: Source,
    known: Vec<i64>,
    started: Instant,
}

enum Source {
    Local(PathBuf),
    Addon(NamedTempFile, Box<Subtitles>),
}

impl Source {
    fn path(&self) -> &Path {
        match self {
            Self::Local(path) => path,
            Self::Addon(file, _) => file.path(),
        }
    }

    fn addon(&self) -> Option<&Subtitles> {
        match self {
            Self::Local(_) => None,
            Self::Addon(_, sub) => Some(sub),
        }
    }
}

fn saved(sub: &Subtitles) -> SubtitleTrack {
    SubtitleTrack {
        id: sub.id.clone(),
        embedded: false,
        language: Some(sub.lang.clone()),
    }
}

pub(crate) fn language_code(code: &str) -> String {
    fn norm(s: &str) -> &str {
        let lang = s.split(['-', '_']).next().unwrap_or(s);
        if lang.len() == 2
            && let Some(code) = isolang::Language::from_639_1(lang)
        {
            return code.to_639_3();
        }
        match lang {
            "alb" => "sqi",
            "arm" => "hye",
            "baq" => "eus",
            "bur" => "mya",
            "chi" => "zho",
            "cze" => "ces",
            "dut" => "nld",
            "fre" => "fra",
            "geo" => "kat",
            "ger" => "deu",
            "gre" => "ell",
            "ice" => "isl",
            "mac" => "mkd",
            "mao" => "mri",
            "may" => "msa",
            "per" => "fas",
            "rum" => "ron",
            "slo" => "slk",
            "tib" => "bod",
            "wel" => "cym",
            _ => lang,
        }
    }
    norm(&code.to_ascii_lowercase()).to_owned()
}

pub(crate) fn lang_matches(a: &str, b: &str) -> bool {
    !a.is_empty() && language_code(a) == language_code(b)
}

async fn download(sub: Subtitles) -> Option<(NamedTempFile, Subtitles)> {
    if !web(&sub.url) {
        return None;
    }
    let response = GET
        .get(sub.url.clone())
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let data = bounded(response, 8 * 1024 * 1024).await.ok()?;
    if data.is_empty() {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        let mut file = NamedTempFile::new().ok()?;
        file.write_all(&data).ok()?;
        Some((file, sub))
    })
    .await
    .ok()?
}

impl Playing {
    pub(super) fn init_tracks(&mut self, settings: &Settings) {
        let preferred = |kind, primary: &Option<String>, secondary: &Option<String>| {
            [primary, secondary].into_iter().flatten().find_map(|lang| {
                self.state
                    .tracks_of(kind)
                    .find(|t| t.language.as_ref().is_some_and(|v| lang_matches(v, lang)))
                    .map(|t| t.id)
            })
        };
        let audio = self
            .stream_state
            .audio_track
            .as_ref()
            .and_then(|t| t.id.parse().ok())
            .filter(|id| self.state.tracks_of(TrackKind::Audio).any(|t| t.id == *id))
            .or_else(|| {
                preferred(
                    TrackKind::Audio,
                    &settings.audio_language,
                    &settings.secondary_audio_language,
                )
            });
        if let Some(id) = audio {
            let _ = self.player.select_audio_track(Some(id));
        }
        if let Some(delay) = self.stream_state.audio_delay {
            let _ = self.player.set_audio_delay(delay as f64 / 1000.);
        }
        let saved = self.stream_state.subtitle_track.as_ref();
        let selected = saved
            .filter(|t| t.embedded)
            .and_then(|t| t.id.parse().ok())
            .filter(|id| {
                self.state
                    .tracks_of(TrackKind::Subtitle)
                    .any(|t| t.id == *id)
            });
        let subtitle = selected.or_else(|| {
            preferred(
                TrackKind::Subtitle,
                &settings.subtitles_language,
                &settings.secondary_subtitles_language,
            )
        });
        let enabled = self
            .stream_state
            .subtitles_enabled
            .unwrap_or(settings.subtitles_auto_select);
        self.captions.automatic =
            enabled && (subtitle.is_none() || saved.is_some_and(|t| !t.embedded));
        let _ = self
            .player
            .select_subtitle_track(if enabled { subtitle } else { None });
    }

    pub(super) fn restore_tracks(
        &mut self,
        audio: Option<i64>,
        selected: Option<i64>,
    ) -> Result<(), &'static str> {
        let _ = self.player.select_audio_track(audio);
        // mpv assigns fresh IDs to external tracks on each load. Keep the
        // selected file alive, including an add-on's temporary download.
        let pending = self.captions.loading.take().map(|load| load.source);
        let mut old = std::mem::take(&mut self.captions.loaded);
        self.captions.previous = None;
        if self.captions.fetching.is_none() {
            if let Some(source) = pending.or_else(|| selected.and_then(|id| old.remove(&id))) {
                self.load_source(source)?;
            } else {
                let _ = self.player.select_subtitle_track(selected);
            }
        }
        Ok(())
    }

    pub fn loading_subtitle(&self) -> bool {
        self.captions.fetching.is_some() || self.captions.loading.is_some()
    }

    pub fn cancel_subtitles(&mut self) {
        self.captions.automatic = false;
        self.captions.sync.requested = None;
        self.captions.fetching = None;
        self.captions.loading = None;
    }

    pub fn move_subtitles(&mut self, delta: f64, core: &Engine) -> f64 {
        let delay = (self.state.subtitle_delay + delta).clamp(-3600., 3600.);
        let _ = self.player.set_subtitle_delay(delay);
        self.stream_state.subtitle_delay =
            Some((delay * 1000.).round() as i64 - self.captions.sync.offset);
        self.save(core);
        delay
    }

    pub fn size_subtitles(&mut self, delta: f32, core: &Engine) -> f32 {
        let current = self
            .stream_state
            .subtitle_size
            .unwrap_or_else(|| core.read().ctx.profile.settings.subtitles_size as f32);
        let size = (current + delta).clamp(20., 300.);
        let _ = self.player.set_subtitle_scale(size as f64 / 100.);
        self.stream_state.subtitle_size = Some(size);
        self.save(core);
        size
    }

    pub fn position_subtitles(&mut self, delta: f32, core: &Engine) {
        let current = self
            .stream_state
            .subtitle_offset
            .unwrap_or_else(|| core.read().ctx.profile.settings.subtitles_offset as f32);
        let position = (current + delta).clamp(0., 100.);
        let _ = self.player.set_subtitle_position(100. - position as f64);
        self.stream_state.subtitle_offset = Some(position);
        self.save(core);
    }

    pub fn toggle_subtitles(&mut self, core: &Engine, wake: rune::Waker) -> bool {
        if self.state.selected_track(TrackKind::Subtitle).is_some() || self.loading_subtitle() {
            self.subtitle_choice(None, core);
        } else if let Some(id) = self.captions.previous.filter(|id| {
            self.state
                .tracks_of(TrackKind::Subtitle)
                .any(|t| t.id == *id)
        }) {
            self.subtitle_choice(Some(id), core);
        } else {
            let preferred = self.automatic_subtitle(&core.read());
            let id = self
                .state
                .tracks_of(TrackKind::Subtitle)
                .next()
                .map(|t| t.id);
            if let Some(sub) = preferred {
                self.fetch_subtitle(sub, core, wake);
            } else if let Some(id) = id {
                self.subtitle_choice(Some(id), core);
            } else {
                return false;
            }
        }
        true
    }

    pub fn subtitle_choice(&mut self, id: Option<i64>, core: &Engine) {
        if id.is_none() {
            self.captions.previous = self.state.selected_track(TrackKind::Subtitle).map(|t| t.id);
        }
        self.cancel_subtitles();
        let _ = self.player.select_subtitle_track(id);
        self.captions.sync.clear_transcript();
        let offset = id
            .and_then(|id| self.captions.loaded.get(&id)?.addon()?.sub_group_offset)
            .unwrap_or_default();
        self.apply_offset(offset);
        self.stream_state.subtitles_enabled = Some(id.is_some());
        self.stream_state.subtitle_track = id.and_then(|id| {
            if let Some(sub) = self.captions.loaded.get(&id).and_then(Source::addon) {
                return Some(saved(sub));
            }
            let track = self
                .state
                .tracks_of(TrackKind::Subtitle)
                .find(|t| t.id == id && !t.external)?;
            Some(SubtitleTrack {
                id: id.to_string(),
                language: track.language.clone(),
                embedded: true,
            })
        });
        self.save(core);
    }

    pub fn addon_track(&self, sub: &Subtitles) -> Option<i64> {
        self.captions
            .loaded
            .iter()
            .find_map(|(&id, source)| (source.addon()?.url == sub.url).then_some(id))
    }

    pub fn loaded_subtitle(&self, id: i64) -> bool {
        self.captions
            .loaded
            .get(&id)
            .and_then(Source::addon)
            .is_some()
    }

    pub fn local_subtitle(&mut self, path: &Path) -> Result<(), &'static str> {
        self.cancel_subtitles();
        self.load_source(Source::Local(path.to_path_buf()))
    }

    fn load_source(&mut self, source: Source) -> Result<(), &'static str> {
        let known = self
            .state
            .tracks_of(TrackKind::Subtitle)
            .map(|t| t.id)
            .collect();
        let path = source.path().to_str().ok_or("Invalid subtitle path.")?;
        let label = source
            .addon()
            .and_then(|s| s.label.as_deref())
            .or_else(|| source.path().file_name()?.to_str());
        self.player
            .add_subtitle(path, label, source.addon().map(|s| s.lang.as_str()), false)
            .map_err(|_| "Could not open subtitles.")?;
        self.captions.loading = Some(Loading {
            source,
            known,
            started: Instant::now(),
        });
        Ok(())
    }

    pub fn fetch_subtitle(&mut self, sub: Subtitles, core: &Engine, wake: rune::Waker) {
        self.cancel_subtitles();
        if let Some(id) = self.addon_track(&sub) {
            if let Some(Source::Addon(_, stored)) = self.captions.loaded.get_mut(&id) {
                **stored = sub;
            }
            self.subtitle_choice(Some(id), core);
            return;
        }
        let (send, receive) = oneshot::channel();
        self.captions.fetching = Some(receive);
        IO.spawn(async move {
            if send.send(download(sub).await).is_ok() {
                wake();
            }
        });
    }

    fn automatic_subtitle(&self, m: &Models) -> Option<Subtitles> {
        let settings = &m.ctx.profile.settings;
        let items = self
            .selection
            .stream
            .subtitles
            .iter()
            .chain(
                m.player
                    .subtitles
                    .iter()
                    .filter_map(|page| page.content.as_ref().and_then(Loadable::ready))
                    .flatten(),
            )
            .filter(|s| web(&s.url));
        let remembered = self
            .stream_state
            .subtitle_track
            .as_ref()
            .filter(|t| !t.embedded);
        if let Some(remembered) = remembered {
            if let Some(item) = items.clone().find(|s| s.id == remembered.id) {
                return Some(item.clone());
            }
            if m.player
                .subtitles
                .iter()
                .any(|page| matches!(page.content, None | Some(Loadable::Loading)))
            {
                return None;
            }
        }
        let languages = [
            remembered.and_then(|t| t.language.as_deref()),
            settings.subtitles_language.as_deref(),
            settings.secondary_subtitles_language.as_deref(),
        ];
        items
            .filter_map(|sub| {
                let order = languages
                    .iter()
                    .position(|lang| lang.is_some_and(|v| lang_matches(v, &sub.lang)))?;
                Some((order, sub))
            })
            .min_by_key(|(order, _)| *order)
            .map(|(_, sub)| sub.clone())
    }

    pub(super) fn poll_captions(
        &mut self,
        core: &Engine,
        wake: &rune::Waker,
        tx: &mut rune::Tx,
    ) -> Result<bool, &'static str> {
        if !matches!(self.setup, TrackSetup::Ready) {
            return Ok(false);
        }
        if self.captions.automatic {
            let preferred = self.automatic_subtitle(&core.read());
            if let Some(sub) = preferred {
                self.fetch_subtitle(sub, core, wake.clone());
                return Ok(true);
            }
        }
        if let Some(rx) = self.captions.fetching.as_mut() {
            let result = match rx.try_recv() {
                Ok(data) => data,
                Err(oneshot::error::TryRecvError::Empty) => return Ok(false),
                Err(_) => None,
            };
            self.captions.fetching = None;
            let Some((file, subtitle)) = result else {
                return Err("Could not download subtitles.");
            };
            self.load_source(Source::Addon(file, Box::new(subtitle)))?;
            tx.wake_after(Duration::from_secs(5));
            return Ok(true);
        }
        if let Some(loading) = &self.captions.loading {
            let id = self
                .state
                .tracks_of(TrackKind::Subtitle)
                .find(|t| t.external && !loading.known.contains(&t.id))
                .map(|t| t.id);
            if let Some(id) = id {
                let pending = self.captions.loading.take().expect("pending subtitle");
                self.captions.loaded.insert(id, pending.source);
                self.subtitle_choice(Some(id), core);
                return Ok(true);
            }
            tx.wake_after(Duration::from_secs(5).saturating_sub(loading.started.elapsed()));
            if loading.started.elapsed() >= Duration::from_secs(5)
                || self
                    .state
                    .error
                    .as_ref()
                    .is_some_and(|e| e.kind == ErrorKind::Subtitle)
            {
                self.captions.loading = None;
                return Err("Could not decode these subtitles.");
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::lang_matches;
    #[test]
    fn audio_and_subtitles_recognize_iso_codes_and_regional_variants() {
        for (a, b) in [
            ("en-US", "eng"),
            ("Fr", "fre"),
            ("nl", "dut"),
            ("PT_br", "por"),
            ("jpN", "ja"),
            ("uk", "ukr"),
            ("ro", "rum"),
            ("ger", "deu"),
        ] {
            assert!(lang_matches(a, b), "{a} / {b}");
        }
        assert!(!lang_matches("en", "es"));
        assert!(!lang_matches("", ""));
    }
}

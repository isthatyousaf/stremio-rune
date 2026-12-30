//! The player owns the mpv instance, Core playback selection and the last visible frame together.
mod bandwidth;
mod external;
mod identity;
mod output;
mod queue;
use queue::LocalQueue;
mod subtitles;
use std::time::{Duration, Instant};
pub(crate) use subtitles::{Line, language_code};

use data_encoding::{BASE32_NOPAD, HEXLOWER_PERMISSIVE};
use rune::{Key, KeyEvent, LogicalKey, Pixels, Tx, WindowEvent};
use rune_playback::{
    ErrorKind, OpenOptions, PlaybackState, Player, PlayerConfig, Rgba, SubtitleStyle,
};
use stremio_core::{
    models::player::Selected,
    runtime::msg::{Action, ActionPlayer, ActionStreamingServer},
    types::{
        addon::{ResourcePath, ResourceRequest},
        player::{VideoParams, VideoScale},
        profile::Settings,
        resource::{Stream, StreamSource, StreamUrls},
        streaming_server::StatisticsRequest,
        streams::{StreamItemState, StreamsItem},
    },
};
use url::Url;

use crate::casting::{Casting, Control, Panel};
use crate::{
    Page, State,
    engine::{Engine, Field, IO, Models},
    relay::Relay,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transition {
    Fresh,
    Reload(u64),
    Episode,
    Queue,
}

// Between episodes Core may require a provider choice. Keep the receiver
// paused and retain local audio settings only for the selected video.
pub(crate) struct EpisodeChoice {
    volume: f64,
    muted: bool,
    receiver: Option<crate::casting::Remote>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InfoPanel {
    Playback,
    Streaming,
}

#[derive(Clone, Copy)]
enum TrackSetup {
    Initial,
    Reload(Reload),
    Ready,
}

#[derive(Clone, Copy)]
struct Reload {
    target: f64,
    audio: Option<i64>,
    subtitle: Option<i64>,
}

pub(crate) struct Playing {
    pub player: Player,
    pub video_mode: crate::device::VideoMode,
    pub cast: Casting,
    pub state: PlaybackState,
    pub title: String,
    pub pixels: Pixels,
    pub surface: rune::NativeSurface,
    pub info: Option<InfoPanel>,
    pub selection: Selected,
    pub url: Url,
    pub controls: bool,
    pub drawer: bool,
    pub track_id: u64,
    pub seeks: u64,
    hold: Option<SpeedHold>,
    pub scale: VideoScale,
    local: Option<LocalQueue>,
    pub stream_state: StreamItemState,
    pub next_cancelled: bool,
    pub intro_cancelled: bool,
    pub dismissed_program: Option<String>,
    pub seek_preview: Option<f64>,
    pub hover_position: Option<f32>,
    pub clock: Clock,
    pub volume_changed: Option<Instant>,
    pub torrent: Option<StatisticsRequest>,
    stats_due: Instant,
    activity: Instant,
    reported: Option<(u64, bool)>,
    setup: TrackSetup,
    pub slow_seek: bool,
    probe: Option<tokio::sync::oneshot::Receiver<VideoParams>>,
    ended: bool,
    seeking_to: Option<(f64, Instant)>,
    captions: subtitles::Captions,
    relay: Option<Relay>,
    bandwidth: bandwidth::Bandwidth,
    starvation: bandwidth::Starvation,
}

struct SpeedHold {
    start: Instant,
    speed: f64,
    active: bool,
}

pub(crate) fn stream_headers(stream: &Stream) -> Result<http::HeaderMap, &'static str> {
    use http::header::{self, HeaderMap, HeaderName, HeaderValue};
    let mut headers = HeaderMap::new();
    if let Some(hints) = &stream.behavior_hints.proxy_headers {
        for (key, value) in &hints.request {
            let name =
                HeaderName::from_bytes(key.as_bytes()).map_err(|_| "Invalid stream headers.")?;
            if matches!(
                name,
                header::HOST
                    | header::CONNECTION
                    | header::TRANSFER_ENCODING
                    | header::CONTENT_LENGTH
                    | header::RANGE
                    | header::IF_RANGE
                    | header::ACCEPT_ENCODING
            ) {
                continue;
            }
            let mut value = HeaderValue::from_str(value).map_err(|_| "Invalid stream headers.")?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
    }
    Ok(headers)
}

pub(crate) fn web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
}

/// Remote videos play through the relay, which repeats failed requests. Stremio
/// Service answers on this computer. mpv must open a playlist itself.
fn relay(url: &Url, size: Option<u64>, service: &Url) -> Option<Relay> {
    let playlist = url.path().rsplit_once('.').is_some_and(|(_, extension)| {
        ["m3u8", "m3u", "mpd"]
            .iter()
            .any(|name| extension.eq_ignore_ascii_case(name))
    });
    if !web(url) || playlist || url.origin() == service.origin() {
        return None;
    }
    let _runtime = IO.enter();
    Relay::for_player(url.clone(), size).ok()
}

/// Memory for the video after the current position. 1 GiB holds over two
/// minutes of a very large film, so a short server problem stays unnoticed.
fn read_ahead(meminfo: &str) -> Option<u64> {
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?;
    let free = line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024;
    Some((free / 4).min(1 << 30))
}

#[cfg(test)]
#[test]
fn the_buffer_never_takes_more_than_a_quarter_of_the_free_memory() {
    let info = |free: u64| format!("MemTotal: 99 kB\nMemAvailable:   {free} kB\nBuffers: 1 kB\n");
    assert_eq!(read_ahead(&info(256 << 10)), Some(64 << 20));
    assert_eq!(read_ahead(&info(24 << 20)), Some(1 << 30));
    assert_eq!(read_ahead("MemTotal: 99 kB\n"), None);
}

fn magnet(url: &Url) -> Option<StreamSource> {
    let mut hash = None;
    let mut announce = vec![];
    for (key, value) in url.query_pairs() {
        match &*key {
            "xt" => {
                let lower = value.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("urn:btih:") {
                    let bytes = match value.len() {
                        40 => HEXLOWER_PERMISSIVE.decode(value.as_bytes()).ok(),
                        32 => BASE32_NOPAD
                            .decode(value.to_ascii_uppercase().as_bytes())
                            .ok(),
                        _ => None,
                    };
                    if let Some(bytes) = bytes {
                        hash = bytes.try_into().ok();
                    }
                }
            }
            "tr" if !value.is_empty() => announce.push(value.into_owned()),
            _ => {}
        }
    }
    Some(StreamSource::Torrent {
        info_hash: hash?,
        announce,
        file_idx: None,
        file_must_include: vec![],
    })
}

pub(crate) fn media_url(stream: &Stream, server: &Url) -> Option<Url> {
    if let StreamSource::Url { url } = &stream.source {
        if web(url) {
            return Some(url.clone());
        }
        if url.scheme() == "magnet" {
            let torrent = Stream {
                source: magnet(url)?,
                ..stream.clone()
            };
            return media_url(&torrent, server);
        }
    }
    let converted = stream.convert(Some(server)).ok()?;
    StreamUrls::new(converted, Some(server))
        .streaming_url
        .filter(web)
}

pub(crate) fn selection(
    stream: Stream,
    meta_request: Option<ResourceRequest>,
    stream_request: Option<ResourceRequest>,
) -> Selected {
    let subtitles_path = stream_request
        .as_ref()
        .map(|r| ResourcePath::without_extra("subtitles", &r.path.r#type, &r.path.id));
    Selected {
        stream,
        meta_request,
        stream_request,
        subtitles_path,
    }
}

pub(crate) fn saved_selection(item: &StreamsItem) -> Selected {
    let meta = ResourceRequest::new(
        item.meta_transport_url.clone(),
        ResourcePath::without_extra("meta", &item.r#type, &item.meta_id),
    );
    let source = ResourceRequest::new(
        item.stream_transport_url.clone(),
        ResourcePath::without_extra("stream", &item.r#type, &item.video_id),
    );
    selection(item.stream.clone(), Some(meta), Some(source))
}

fn rgba(value: &str) -> Option<Rgba> {
    let color = HEXLOWER_PERMISSIVE
        .decode(value.strip_prefix('#')?.as_bytes())
        .ok()?;
    match &color[..] {
        [r, g, b] => Some(Rgba::new(*r, *g, *b, 255)),
        [r, g, b, a] => Some(Rgba::new(*r, *g, *b, *a)),
        _ => None,
    }
}

fn apply_subtitles(player: &Player, settings: &Settings, state: &StreamItemState) {
    let mut color = rgba(&settings.subtitles_text_color).unwrap_or(Rgba::new(255, 255, 255, 255));
    color.a = (color.a as f64 * settings.subtitles_opacity.min(100) as f64 / 100.) as u8;
    let _ = player.set_subtitle_style(&SubtitleStyle {
        font: Some(settings.subtitles_font.clone()),
        color,
        outline_color: rgba(&settings.subtitles_outline_color).unwrap_or(Rgba::new(0, 0, 0, 255)),
        background: rgba(&settings.subtitles_background_color).filter(|c| c.a != 0),
        bold: settings.subtitles_bold,
        override_ass: !settings.ass_subtitles_styling,
        ..SubtitleStyle::default()
    });
    let _ = player.set_subtitle_scale(
        state
            .subtitle_size
            .unwrap_or(settings.subtitles_size as f32) as f64
            / 100.,
    );
    let _ = player.set_subtitle_position(
        100. - state
            .subtitle_offset
            .unwrap_or(settings.subtitles_offset as f32) as f64,
    );
    if let Some(delay) = state.subtitle_delay {
        let _ = player.set_subtitle_delay(delay as f64 / 1000.);
    }
}

fn ms(seconds: f64) -> u64 {
    (seconds * 1000.).round() as u64
}

pub(crate) fn time(seconds: f64) -> String {
    let t = seconds as u64;
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

#[derive(Clone, Copy)]
pub(crate) enum Clock {
    Duration,
    Remaining,
    EndsAt,
}

impl Clock {
    pub fn cycle(&mut self) {
        *self = match self {
            Self::Duration => Self::Remaining,
            Self::Remaining => Self::EndsAt,
            Self::EndsAt => Self::Duration,
        };
    }

    pub fn label(self, pos: f64, duration: f64, rate: f64, ends_at: &str) -> String {
        if duration <= 0. {
            return "--:--:--".into();
        }
        let left = (duration - pos).max(0.) / rate.max(0.1);
        match self {
            Self::Duration => time(duration),
            Self::Remaining => format!("−{}", time(left)),
            Self::EndsAt => {
                let end =
                    chrono::Local::now() + chrono::Duration::seconds(left.min(31_536_000.) as i64);
                format!("{} {}", ends_at, end.format("%H:%M"))
            }
        }
    }
}

impl Engine {
    fn player(&self, action: ActionPlayer) {
        self.send(Field::Player, Action::Player(action));
    }
}

/// Playback on this computer wants to continue and waits for data. A start or a
/// seek also waits, but that says nothing about the speed of the server.
fn starves(state: &PlaybackState, casting: bool) -> bool {
    state.buffering && !(state.paused || state.loading || state.seeking || state.idle || casting)
}

#[cfg(test)]
#[test]
fn only_playback_that_wants_to_continue_starves() {
    let waiting = PlaybackState {
        idle: false,
        buffering: true,
        ..Default::default()
    };
    assert!(starves(&waiting, false));
    assert!(!starves(&waiting, true));
    let changes: [fn(&mut PlaybackState); 5] = [
        |s| s.buffering = false,
        |s| s.paused = true,
        |s| s.loading = true,
        |s| s.seeking = true,
        |s| s.idle = true,
    ];
    for change in changes {
        let mut state = waiting.clone();
        change(&mut state);
        assert!(!starves(&state, false), "{state:?}");
    }
}

fn reported_time(state: &PlaybackState) -> Option<(u64, u64)> {
    if state.idle || state.loading || state.seeking {
        return None;
    }
    // Core needs elapsed time for the live TV history even without a known end.
    Some((ms(state.position?), ms(state.duration.unwrap_or(0.))))
}

#[cfg(test)]
#[test]
fn durationless_streams_still_report_elapsed_time() {
    let mut state = PlaybackState {
        idle: false,
        position: Some(14.25),
        duration: None,
        ..Default::default()
    };
    assert_eq!(reported_time(&state), Some((14250, 0)));
    state.duration = Some(0.);
    assert_eq!(reported_time(&state), Some((14250, 0)));
    state.seeking = true;
    assert_eq!(reported_time(&state), None);
}

impl Playing {
    pub fn toggle_info(&mut self, panel: InfoPanel) {
        self.info = (self.info != Some(panel)).then_some(panel);
        if panel == InfoPanel::Streaming {
            self.reveal();
        }
    }

    pub fn show_statistics(&self, on_load: impl FnOnce() -> bool) -> bool {
        match self.info {
            Some(InfoPanel::Playback) => false,
            Some(InfoPanel::Streaming) => true,
            None => (self.state.loading || self.state.buffering) && on_load(),
        }
    }

    pub fn reveal(&mut self) {
        self.controls = true;
        self.activity = Instant::now();
    }

    fn report(&mut self, core: &Engine, force: bool) {
        let state = &self.state;
        let Some((time, duration)) = reported_time(state) else {
            return;
        };
        let position = time as f64 / 1000.;
        let seek = self.seeking_to.is_some_and(|(target, sent)| {
            force || (target - position).abs() < 1.5 || sent.elapsed() >= Duration::from_secs(2)
        }) || self.reported.is_some_and(|(last, _)| time + 500 < last);
        if self.seeking_to.is_some() && !seek {
            return;
        }
        let changed = self
            .reported
            .is_none_or(|(_, paused)| paused != state.paused);
        if seek
            || force
            || changed
            || self
                .reported
                .is_some_and(|(last, _)| time.abs_diff(last) >= 1000)
        {
            self.seeking_to = None;
            let device = "Linux".to_owned();
            core.player(if seek {
                ActionPlayer::Seek {
                    time,
                    duration,
                    device,
                }
            } else {
                ActionPlayer::TimeChanged {
                    time,
                    duration,
                    device,
                }
            });
            // Core saves the library on a pause transition. Give it the
            // confirmed position first, including the last fraction of a second.
            if changed {
                core.player(ActionPlayer::PausedChanged {
                    paused: state.paused,
                });
            }
            self.reported = Some((time, state.paused));
        }
    }

    pub(crate) fn save(&self, core: &Engine) {
        core.player(ActionPlayer::StreamStateChanged {
            state: self.stream_state.clone(),
        });
    }

    pub fn toggle(&mut self) {
        self.reveal();
        if self.state.eof {
            self.seek(0.);
            self.ended = false;
        }
        if let Some(remote) = &self.cast.remote {
            remote.send(Control::Play(self.state.paused || self.state.eof));
            return;
        }
        let _ = self
            .player
            .set_paused(!self.state.paused && !self.state.eof);
    }

    pub fn seek(&mut self, seconds: f64) {
        self.reveal();
        self.seek_preview = None;
        self.hover_position = None;
        self.slow_seek = false;
        self.seeks = self.seeks.wrapping_add(1);
        let seconds = seconds.clamp(0., self.state.duration.unwrap_or(f64::MAX).max(0.));
        if self.state.duration.is_some_and(|d| seconds < d) {
            self.ended = false;
        }
        if let Some(remote) = &self.cast.remote {
            remote.send(Control::Seek(seconds));
            self.seeking_to = Some((seconds, Instant::now()));
            return;
        }
        if self.player.seek(seconds).is_ok() {
            self.seeking_to = Some((seconds, Instant::now()));
        }
    }

    fn reload_target(&self) -> Option<Reload> {
        if self.cast.remote.is_some() || self.state.loading {
            return None;
        }
        if let TrackSetup::Reload(pending) = self.setup {
            // A failed request has no duration or track list of its own.
            return Some(pending);
        }
        if self.state.idle || self.state.eof || self.state.duration.unwrap_or_default() <= 0. {
            return None;
        }
        let selected = |kind| self.state.selected_track(kind).map(|t| t.id);
        Some(Reload {
            target: self.position(),
            audio: selected(rune_playback::TrackKind::Audio),
            subtitle: selected(rune_playback::TrackKind::Subtitle),
        })
    }

    /// The episode, or the title of anything else.
    pub fn heading(&self, model: &Models) -> String {
        let episode = || {
            let id = &self.selection.stream_request.as_ref()?.path.id;
            let meta = model.player.meta_item.as_ref()?.content.as_ref()?.ready()?;
            let video = meta.videos.iter().find(|video| &video.id == id)?;
            let series = video.series_info.as_ref()?;
            let number = format!("S{}E{}", series.season, series.episode);
            Some(match video.title.trim() {
                "" => number,
                title => format!("{number} · {title}"),
            })
        };
        episode().unwrap_or_else(|| self.title.clone())
    }

    /// The download speed in bytes per second and whether Real-Debrid sends
    /// the video. The outer None means that it cannot be measured.
    pub fn download(&self) -> Option<(Option<u64>, bool)> {
        let relay = self.relay.as_ref().filter(|r| r.received().is_some())?;
        Some((self.bandwidth.rate(), relay.real_debrid()))
    }

    pub fn load_error(&self) -> Option<String> {
        let error = self
            .state
            .error
            .as_ref()
            .filter(|e| e.kind == ErrorKind::Load)?;
        let Some(failure) = self.relay.as_ref().and_then(Relay::failure) else {
            return Some(error.message.clone());
        };
        let server = if failure.real_debrid {
            "Real-Debrid's server"
        } else {
            "The video server"
        };
        Some(match failure.status {
            Some(status) => format!(
                "{server} returned an error (HTTP {}). Retry or choose another stream.",
                status.as_u16()
            ),
            None => format!("{server} is not responding. Retry or choose another stream."),
        })
    }

    pub fn position(&self) -> f64 {
        self.seeking_to
            .map(|(t, _)| t)
            .or(self.state.position)
            .unwrap_or_default()
    }

    pub fn volume(&mut self, volume: f64) {
        self.reveal();
        if let Some(remote) = &self.cast.remote {
            remote.send(Control::Volume((volume / 100.) as f32));
            if self.state.muted {
                remote.send(Control::Mute(false));
            }
            return;
        }
        let _ = self.player.set_volume(volume.clamp(0., 100.));
        if self.state.muted {
            let _ = self.player.set_muted(false);
        }
    }

    pub fn mute(&mut self) {
        self.reveal();
        if let Some(remote) = &self.cast.remote {
            remote.send(Control::Mute(!self.state.muted));
            return;
        }
        let _ = self.player.set_muted(!self.state.muted);
    }

    pub fn cycle_scale(&mut self, core: &Engine) {
        self.reveal();
        self.scale = match self.scale {
            VideoScale::Contain => VideoScale::Cover,
            VideoScale::Cover => VideoScale::Fill,
            VideoScale::Fill => VideoScale::Contain,
        };
        self.stream_state.video_scale = Some(self.scale);
        self.save(core);
    }

    pub fn speeding(&self) -> bool {
        self.hold.as_ref().is_some_and(|h| h.active)
    }

    fn end_hold(&mut self, tap: bool) {
        if let Some(hold) = self.hold.take() {
            if hold.active {
                let _ = self.player.set_speed(hold.speed);
            } else if tap {
                self.toggle();
            }
        }
    }

    pub fn speed(&mut self, speed: f64, core: &Engine) {
        self.reveal();
        if self.cast.remote.is_none() && self.player.set_speed(speed).is_ok() {
            self.stream_state.playback_speed = Some(speed as f32);
            self.save(core);
        }
    }
}

impl State {
    /// Only for URLs entered by the user or files selected through the desktop.
    pub(crate) fn play_url(&mut self, url: Url) {
        let raw = url
            .path_segments()
            .and_then(|mut it| it.next_back())
            .filter(|s| !s.is_empty())
            .or_else(|| url.host_str())
            .unwrap_or("Video");
        let title = percent_encoding::percent_decode_str(raw)
            .decode_utf8_lossy()
            .into_owned();
        let local = url
            .to_file_path()
            .is_ok()
            .then(|| LocalQueue::one(url.clone(), title.clone()));
        let stream = Stream {
            source: StreamSource::Url { url },
            ..Default::default()
        };
        self.start_player(
            selection(stream, None, None),
            title,
            local,
            Transition::Fresh,
        );
    }

    pub(crate) fn play(&mut self, selected: Selected, title: String) {
        let continuing = self.choosing_stream.is_some()
            && matches!(
                (&self.page, &selected.meta_request, &selected.stream_request),
                (Page::Details { kind, id, video: Some(video) }, Some(meta), Some(stream))
                    if &meta.path.r#type == kind && &meta.path.id == id && &stream.path.id == video
            );
        let transition = if continuing {
            Transition::Episode
        } else {
            Transition::Fresh
        };
        self.start_player(selected, title, None, transition);
    }

    fn start_player(
        &mut self,
        mut selected: Selected,
        title: String,
        local: Option<LocalQueue>,
        transition: Transition,
    ) {
        self.cancel_service_playback();
        if transition != Transition::Episode {
            self.choosing_stream = None;
        }
        let stream = &mut selected.stream;
        if let StreamSource::Url { url } = &stream.source
            && url.scheme() == "magnet"
        {
            let Some(source) = magnet(url) else {
                self.tell("Invalid magnet link");
                return;
            };
            stream.source = source;
        }
        if matches!(
            crate::links::service_stream(stream).source,
            StreamSource::Torrent { .. }
                | StreamSource::Rar { .. }
                | StreamSource::Zip { .. }
                | StreamSource::Zip7 { .. }
                | StreamSource::Tgz { .. }
                | StreamSource::Tar { .. }
                | StreamSource::Nzb { .. }
                | StreamSource::YouTube { .. }
        ) && self.needs_local_service()
        {
            self.request_service(crate::ui::service::ServiceRequest::Play(
                Box::new(selected),
                title,
                transition,
            ));
            return;
        }
        self.play_serviced(selected, title, local, transition);
    }

    pub(crate) fn play_serviced(
        &mut self,
        selected: Selected,
        title: String,
        local: Option<LocalQueue>,
        transition: Transition,
    ) {
        // Wait for the same service readiness check as an initial play.
        // Navigation can cancel the reload while the service is starting.
        if let Transition::Reload(track) = transition {
            self.reload_entry(track);
            return;
        }
        let settings = self.core.read().ctx.profile.settings.clone();
        let stream = crate::links::service_stream(&selected.stream);
        let mut headers = Vec::new();
        let url = match &stream.source {
            StreamSource::External {
                external_url: Some(url),
                ..
            }
            | StreamSource::PlayerFrame {
                player_frame_url: url,
            } => {
                self.external(url.as_str());
                return;
            }
            StreamSource::YouTube { .. } if !self.core.read().server.settings.is_ready() => {
                if let Some(url) = crate::links::youtube_watch_url(&stream) {
                    self.external(url.as_str());
                } else {
                    self.tell("Invalid YouTube video ID.");
                }
                return;
            }
            StreamSource::Url { url } if local.as_ref().is_some_and(|q| q.matches(url)) => {
                url.clone()
            }
            StreamSource::Url { url } if web(url) => {
                if let Some(proxy) = &stream.behavior_hints.proxy_headers {
                    headers.extend(proxy.request.iter().map(|(k, v)| (k.clone(), v.clone())));
                }
                url.clone()
            }
            _ => {
                let Some(url) = media_url(&stream, &settings.streaming_server_url) else {
                    self.tell("This stream is unavailable on Linux.");
                    return;
                };
                url
            }
        };
        let torrent = match &stream.source {
            StreamSource::Torrent {
                info_hash,
                file_idx,
                ..
            } => Some(StatisticsRequest {
                info_hash: data_encoding::HEXLOWER.encode(info_hash),
                file_idx: *file_idx,
            }),
            _ => None,
        };
        let resume_ms = {
            let model = self.core.read();
            selected
                .meta_request
                .as_ref()
                .and_then(|req| model.ctx.library.items.get(&req.path.id))
                .filter(|i| {
                    !i.is_live()
                        && i.state.time_offset > 0
                        && i.state.video_id.as_ref()
                            == selected.stream_request.as_ref().map(|r| &r.path.id)
                })
                .map(|i| i.state.time_offset)
        };
        let start_position = resume_ms.map(|offset| offset as f64 / 1000.);
        let transferring = transition != Transition::Fresh
            && (self
                .playing
                .as_ref()
                .is_some_and(|p| p.cast.remote.is_some())
                || self
                    .choosing_stream
                    .as_ref()
                    .is_some_and(|p| p.receiver.is_some()));
        if !transferring
            && !local.as_ref().is_some_and(LocalQueue::needs_builtin_player)
            && !crate::engine::server::downloader(&url).unwrap_or(true)
            && let Some(kind) = settings
                .player_type
                .as_deref()
                .filter(|s| matches!(*s, "mpv" | "vlc" | "m3u"))
        {
            if !headers.is_empty() {
                self.tell("This source requires private headers. Using the built-in player.");
            } else if self.use_external_player(kind, &url, start_position) {
                return;
            }
        }
        let surface = rune::NativeSurface::new();
        let player = match Player::with_output(
            PlayerConfig {
                audio_output: (cfg!(test) || rune::is_headless()).then(|| "null".into()),
                max_frame_size: (1920, 1080),
                on_redraw: Some(self.wake.clone()),
            },
            rune_playback::DecoderOptions {
                hardware_decoding: settings.hardware_decoding,
                gpu_video_processing: settings.gpu_video_processing,
                surround_sound: settings.surround_sound,
                audio_passthrough: settings.audio_passthrough,
            },
            &self.device.tuning,
            output::output(self.device.video_mode, &surface, &self.display),
        ) {
            Ok(player) => player,
            Err(_) => {
                self.tell("Could not start the native player.");
                return;
            }
        };
        // libmpv processes requests from the same handle in order. Apply mute
        // and volume before loadfile so the new item has no audible first frame.
        if let Some(previous) = &self.playing {
            let state = previous.player.state();
            let _ = player.set_volume(state.volume);
            let _ = player.set_muted(state.muted);
        } else if let Some(choice) = &self.choosing_stream {
            let _ = player.set_volume(choice.volume);
            let _ = player.set_muted(choice.muted);
        }
        let size = selected.stream.behavior_hints.video_size;
        let relay = relay(&url, size, &settings.streaming_server_url);
        if player
            .open(
                relay.as_ref().map_or(url.as_str(), |r| r.url.as_str()),
                &OpenOptions {
                    headers,
                    start_position,
                    paused: transferring,
                    read_ahead: relay
                        .as_ref()
                        .and_then(|_| read_ahead(&std::fs::read_to_string("/proc/meminfo").ok()?)),
                },
            )
            .is_err()
        {
            self.retire_player(player, Player::shutdown);
            self.tell("The player could not open this stream.");
            return;
        }
        let receiver = self
            .playing
            .as_mut()
            .filter(|_| transferring)
            .and_then(|p| p.cast.remote.take())
            .or_else(|| {
                self.choosing_stream
                    .take()
                    .and_then(|choice| choice.receiver)
            });
        if let Some(previous) = self.detach_player(transition == Transition::Episode) {
            self.retire_player(previous, Player::shutdown);
        }
        self.menu = None;
        self.core
            .load_player(selected.clone(), resume_ms.unwrap_or_default());
        let state = self
            .core
            .read()
            .player
            .stream_state
            .clone()
            .unwrap_or_default();
        if let Some(speed) = state.playback_speed {
            let _ = player.set_speed(speed as f64);
        }
        apply_subtitles(&player, &settings, &state);
        let scale = state.video_scale.unwrap_or(VideoScale::Contain);
        self.playing = Some(Playing {
            video_mode: self.device.video_mode,
            cast: Default::default(),
            state: player.state(),
            player,
            title,
            url,
            selection: selected,
            local,
            pixels: Pixels::new(),
            surface,
            info: None,
            controls: true,
            drawer: false,
            hold: None,
            track_id: crate::media::next_id(),
            seeks: 0,
            scale,
            stream_state: state,
            next_cancelled: false,
            intro_cancelled: false,
            dismissed_program: None,
            activity: Instant::now(),
            seek_preview: None,
            hover_position: None,
            clock: Clock::Duration,
            volume_changed: None,
            torrent,
            stats_due: Instant::now(),
            reported: None,
            setup: TrackSetup::Initial,
            slow_seek: false,
            probe: None,
            ended: false,
            seeking_to: None,
            captions: Default::default(),
            relay,
            bandwidth: Default::default(),
            starvation: Default::default(),
        });
        if let Some(remote) = receiver {
            self.cast_continue(remote, start_position.unwrap_or_default());
        }
    }

    pub(crate) fn retry_media(&mut self) {
        if let Some(p) = &self.playing
            && !p.state.loading
        {
            let transition = if p.reload_target().is_some() {
                Transition::Reload(p.track_id)
            } else {
                Transition::Fresh
            };
            self.start_player(
                p.selection.clone(),
                p.title.clone(),
                p.local.clone(),
                transition,
            );
        }
    }

    fn reload_entry(&mut self, track: u64) {
        let Some(p) = self.playing.as_mut().filter(|p| p.track_id == track) else {
            return;
        };
        let Some(reload) = p.reload_target() else {
            return;
        };
        // Reopening the outer URL can restart a playlist at item one
        // or resume from a stale library time.
        if let Some(relay) = &p.relay {
            relay.forget_failure();
        }
        if p.player.reload_at(reload.target).is_err() {
            self.tell("Could not reload this video.");
            return;
        }
        p.setup = TrackSetup::Reload(reload);
        p.state = p.player.state();
        p.slow_seek = false;
        p.seeking_to = Some((reload.target, Instant::now()));
        p.reveal();
    }

    fn detach_player(&mut self, next: bool) -> Option<Player> {
        let mut p = self.playing.take()?;
        if !p.ended {
            p.report(&self.core, true);
        }
        // NextVideo resets Core's progress offset. No time from the previous
        // episode can be reported between this action and Unload.
        if next {
            self.core.player(ActionPlayer::NextVideo);
        }
        self.core.send(Field::Player, Action::Unload);
        self.menu = None;
        Some(p.player)
    }

    pub(crate) fn close_player(&mut self) {
        self.cancel_service_playback();
        self.choosing_stream = None;
        self.finish_player(false);
    }

    fn finish_player(&mut self, next: bool) {
        if let Some(player) = self.detach_player(next) {
            self.retire_player(player, Player::shutdown_and_trim);
        }
    }

    fn retire_player(&mut self, player: Player, shutdown: fn(Player)) {
        let _ = player.stop();
        self.retiring.retain(|thread| !thread.is_finished());
        self.retiring
            .push(std::thread::spawn(move || shutdown(player)));
    }

    pub(crate) fn next_video(&mut self) {
        let Some(p) = &self.playing else { return };
        if let Some(q) = p.queue() {
            self.queued_video(q.current + 1);
            return;
        }
        let Some(meta) = p.selection.meta_request.clone() else {
            return;
        };
        let (video, stream, request) = {
            let m = self.core.read();
            (
                m.player.next_video.clone(),
                m.player.next_stream.clone(),
                m.player
                    .next_streams
                    .as_ref()
                    .map(|page| page.request.clone()),
            )
        };
        let Some(video) = video else { return };
        if let Some(stream) = stream.or_else(|| video.stream().map(|stream| stream.into_owned())) {
            let req = request.unwrap_or_else(|| {
                ResourceRequest::new(
                    meta.base.clone(),
                    ResourcePath::without_extra("stream", &meta.path.r#type, &video.id),
                )
            });
            self.start_player(
                selection(stream, Some(meta), Some(req)),
                video.title,
                None,
                Transition::Episode,
            );
        } else {
            self.choose_episode_stream(
                Page::details(&meta.path.r#type, &meta.path.id, Some(&video.id)),
                true,
            );
        }
    }

    pub(crate) fn choose_episode_stream(&mut self, page: Page, next: bool) {
        if self.session.locked || self.account.waiting {
            return;
        }
        let choice = self.playing.as_mut().map(|p| {
            let state = p.player.state();
            let receiver = p.cast.remote.take();
            if let Some(remote) = &receiver {
                remote.send(Control::Play(false));
            }
            EpisodeChoice {
                volume: state.volume,
                muted: state.muted,
                receiver,
            }
        });
        self.finish_player(next);
        self.go(page);
        self.choosing_stream = choice;
    }

    pub(crate) fn poll_player(&mut self, tx: &mut Tx) -> bool {
        let automatic = self
            .playing
            .as_ref()
            .filter(|p| p.video_mode == crate::device::VideoMode::Auto)
            .map(|p| &p.player);
        self.display.poll(automatic);
        let Some(p) = &mut self.playing else {
            if self.awake {
                tx.set_keep_awake(false);
                self.awake = false;
            }
            return false;
        };
        let mut state = p.player.state();
        let panel = std::mem::discriminant(&p.cast.panel);
        let notice = p.poll_cast(&mut state, tx);
        let mut changed = p.state != state || panel != std::mem::discriminant(&p.cast.panel);
        if let Some(message) = notice {
            self.toast = Some((message.to_owned(), Instant::now() + Duration::from_secs(5)));
            changed = true;
        }
        // A connection lost during playback leaves no position or tracks.
        // Keep them so that Retry continues from here.
        if state.idle
            && state.error.is_some()
            && matches!(p.setup, TrackSetup::Ready)
            && let Some(reload) = p.reload_target()
        {
            p.setup = TrackSetup::Reload(reload);
        }
        p.state = state;
        if let Some(hold) = &mut p.hold
            && !hold.active
        {
            let remaining = Duration::from_millis(400).saturating_sub(hold.start.elapsed());
            if remaining.is_zero() {
                hold.active = p.player.set_speed(2.).is_ok();
                changed = true;
            } else {
                tx.wake_after(remaining);
            }
        }
        if let Some(frame) = p.player.take_frame() {
            let (w, h) = (frame.width, frame.height);
            let bytes = std::sync::Arc::try_unwrap(frame)
                .map(|f| f.pixels)
                .unwrap_or_else(|f| f.pixels.clone());
            let previous = p.pixels.replace(w, h, bytes);
            p.player.recycle_pixels(previous);
            changed = true;
        }
        if let Some((_, sent)) = p.seeking_to {
            let until = Duration::from_secs(2).saturating_sub(sent.elapsed());
            // Only report() can consume this seek. A slow reload temporarily
            // loses the duration. Counting its next position as playback
            // would add the entire jump to the user's watched time.
            if !until.is_zero() {
                tx.wake_after(until);
            }
        }
        // Give an interrupted network seek time to settle before offering
        // a reload. A slow server alone should never restart a stream.
        let mut slow = false;
        if let Some((_, sent)) = p.seeking_to
            && p.state.seeking
            && !p.state.loading
            && p.state.duration.is_some_and(|d| d > 0.)
            && p.cast.remote.is_none()
            && web(&p.url)
        {
            let wait = Duration::from_secs(4).saturating_sub(sent.elapsed());
            if wait.is_zero() {
                slow = true;
            } else {
                tx.wake_after(wait);
            }
        }
        changed |= p.slow_seek != slow;
        p.slow_seek = slow;
        let active = p.cast.remote.is_none()
            && matches!(p.cast.panel, Panel::Closed)
            && !(p.state.idle || p.state.paused || p.state.eof);
        if self.awake != active {
            self.awake = active;
            tx.set_keep_awake(active);
        }
        if let Some(request) = &p.torrent
            && p.show_statistics(|| {
                self.core
                    .read()
                    .ctx
                    .profile
                    .settings
                    .player_loading_statistics
            })
        {
            let now = Instant::now();
            if p.stats_due <= now {
                p.stats_due = now + Duration::from_secs(1);
                self.core.send(
                    Field::Server,
                    Action::StreamingServer(ActionStreamingServer::GetStatistics(request.clone())),
                );
            }
            tx.wake_after(p.stats_due.saturating_duration_since(now));
        }
        if let Some(relay) = &p.relay {
            let starves = starves(&p.state, p.cast.remote.is_some());
            if let Some(wait) = p.starvation.check(starves, Instant::now()) {
                if wait.is_zero() {
                    relay.switch_server();
                }
                tx.wake_after(wait.max(Duration::from_millis(100)));
            }
        }
        if let Some(received) = p.relay.as_ref().and_then(Relay::received) {
            let next = p.bandwidth.sample(Instant::now(), received);
            if p.info == Some(InfoPanel::Playback) {
                changed |= next == Duration::from_secs(1);
                tx.wake_after(next);
            }
        }
        if let Some(last) = p.volume_changed {
            let delay = Duration::from_millis(900).saturating_sub(last.elapsed());
            if delay.is_zero() {
                p.volume_changed = None;
                changed = true;
            } else {
                tx.wake_after(delay);
            }
        }
        if p.controls
            && (matches!(p.clock, Clock::EndsAt)
                || self.core.read().ctx.profile.settings.show_clock_in_player)
        {
            tx.wake_after(Duration::from_secs(1));
        }
        if p.controls
            && active
            && self.menu.is_none()
            && p.seek_preview.is_none()
            && p.info != Some(InfoPanel::Streaming)
            && !p.drawer
        {
            let delay = Duration::from_secs(3).saturating_sub(p.activity.elapsed());
            if delay.is_zero() {
                p.controls = false;
                p.hover_position = None;
                changed = true;
            } else {
                tx.wake_after(delay);
            }
        } else if !active && !p.controls {
            p.controls = true;
            changed = true;
        }
        if !matches!(p.setup, TrackSetup::Ready)
            && !p.state.idle
            && !p.state.loading
            && !p.state.tracks.is_empty()
        {
            let setup = std::mem::replace(&mut p.setup, TrackSetup::Ready);
            let result = if let TrackSetup::Reload(reload) = setup {
                p.restore_tracks(reload.audio, reload.subtitle)
            } else {
                p.identify(&self.core, self.wake.clone());
                p.init_tracks(&self.core.read().ctx.profile.settings);
                p.local
                    .as_ref()
                    .and_then(|q| q.item().subtitle.clone())
                    .map_or(Ok(()), |file| p.local_subtitle(&file))
            };
            if let Err(message) = result {
                self.tell(message);
                return true;
            }
        }
        changed |= p.poll_identity(&self.core);
        match p.poll_subtitle_sync(&self.core, &self.wake, tx) {
            Ok(update) => changed |= update,
            Err(message) => {
                self.tell(message);
                return true;
            }
        }
        match p.poll_captions(&self.core, &self.wake, tx) {
            Ok(update) => changed |= update,
            Err(message) => {
                self.tell(message);
                return true;
            }
        }
        if !p.ended {
            p.report(&self.core, p.state.eof);
        }
        if p.state.eof && !p.ended {
            p.ended = true;
            self.core.player(ActionPlayer::Ended);
            let autoplay = {
                let m = self.core.read();
                m.ctx.profile.settings.binge_watching
                    && !p.next_cancelled
                    && p.next_title(&m).is_some()
            };
            if autoplay {
                self.next_video();
            }
            return true;
        }
        changed
    }

    pub(crate) fn player_input(&mut self, event: &WindowEvent, tx: &mut Tx) -> bool {
        let Some(p) = self.playing.as_mut() else {
            return false;
        };
        if matches!(
            event,
            WindowEvent::Focused(false) | WindowEvent::Occluded(true)
        ) {
            p.end_hold(false);
            return false;
        }
        let WindowEvent::Key(key) = event else {
            return false;
        };
        let space = matches!(&key.logical_key,LogicalKey::Named(name) if name=="Space")
            || matches!(&key.logical_key,LogicalKey::Character(s) if s==" ");
        if !space {
            return false;
        }
        if !key.pressed && p.hold.is_some() {
            p.end_hold(true);
            return true;
        }
        if !key.pressed
            || !key.mods.is_empty()
            || tx.text_focused()
            || self.menu.is_some()
            || p.drawer
            || !matches!(p.cast.panel, Panel::Closed)
            || p.cast.remote.is_some()
        {
            return false;
        }
        if !key.repeat && p.hold.is_none() {
            p.hold = Some(SpeedHold {
                start: Instant::now(),
                speed: p.state.speed,
                active: false,
            });
            tx.wake_after(Duration::from_millis(400));
        }
        true
    }

    pub(crate) fn toggle_drawer(&mut self) {
        let Some(p) = &mut self.playing else {
            return;
        };
        p.reveal();
        p.drawer = !p.drawer;
        self.input.clear();
        if p.drawer {
            self.season = self
                .core
                .read()
                .player
                .series_info
                .as_ref()
                .map(|info| info.season);
        }
    }

    pub(crate) fn player_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        if self.menu.is_some() {
            return false;
        }
        let Some(p) = &mut self.playing else {
            return false;
        };
        if p.drawer {
            if matches!(e.key, Key::Escape | Key::BrowserBack) {
                self.toggle_drawer();
                return true;
            }
            return false;
        }
        let settings = self.core.read().ctx.profile.settings.clone();
        if !matches!(p.cast.panel, Panel::Closed) {
            if matches!(e.key, Key::Escape | Key::BrowserBack) {
                p.cancel_cast_panel();
                return true;
            }
            return false;
        }
        if p.cast.remote.is_none() && (e.key == Key::Function(5) || e.is_command('r')) {
            self.retry_media();
            return true;
        }
        let step = if e.mods.shift {
            settings.seek_short_time_duration
        } else {
            settings.seek_time_duration
        } as f64
            / 1000.;
        let char = if let Key::Text(s) = &e.key {
            s.to_ascii_lowercase()
        } else {
            String::new()
        };
        if !e.mods.cmd && !e.mods.alt && !e.mods.logo && p.cast.remote.is_none() {
            match char.as_str() {
                "s" | "a" | "r" => {
                    p.reveal();
                    self.popup(match char.as_str() {
                        "s" => "subtitles",
                        "a" => "audio",
                        _ => "speed",
                    });
                    return true;
                }
                "i" if e.mods.shift => {
                    p.toggle_info(InfoPanel::Playback);
                    return true;
                }
                "i" => {
                    self.toggle_drawer();
                    return true;
                }
                "d" if p.torrent.is_some() => {
                    p.toggle_info(InfoPanel::Streaming);
                    return true;
                }
                "v" => {
                    p.cycle_scale(&self.core);
                    return true;
                }
                "n" if e.mods.shift => {
                    self.next_video();
                    return true;
                }
                "p" if e.mods.shift => {
                    self.previous_video();
                    return true;
                }
                "g" | "h" => {
                    let delay = p.move_subtitles(if char == "g" { -0.1 } else { 0.1 }, &self.core);
                    self.tell(format!("Subtitle delay {delay:+.1} s"));
                    return true;
                }
                "-" | "+" | "=" => {
                    let size = p.size_subtitles(if char == "-" { -5. } else { 5. }, &self.core);
                    self.tell(format!("Subtitle size {size:.0}%"));
                    return true;
                }
                "c" => {
                    if !p.toggle_subtitles(&self.core, self.wake.clone()) {
                        p.reveal();
                        self.popup("subtitles");
                    }
                    return true;
                }
                _ => {}
            }
        }
        match &e.key {
            Key::Escape if p.info.is_some() => p.info = None,
            Key::Escape if self.fullscreen.get() && settings.esc_exit_fullscreen => {
                tx.set_full_screen(false)
            }
            Key::Left if !e.mods.alt => p.seek(p.position() - step),
            Key::Right => p.seek(p.position() + step),
            Key::Up | Key::Down => {
                p.volume(p.state.volume + if e.key == Key::Up { 5. } else { -5. });
                p.volume_changed = Some(Instant::now());
            }
            Key::Home => p.seek(0.),
            Key::End => {
                if let Some(t) = p.state.duration {
                    p.seek(t);
                }
            }
            Key::Media(rune::MediaKey::PlayPause) => p.toggle(),
            Key::Media(rune::MediaKey::Play) if p.state.paused => p.toggle(),
            Key::Media(rune::MediaKey::Pause) if !p.state.paused => p.toggle(),
            Key::Media(rune::MediaKey::Next) => self.next_video(),
            Key::Media(rune::MediaKey::Previous) => self.previous_video(),
            Key::Media(rune::MediaKey::Stop) => self.close_player(),
            Key::Media(rune::MediaKey::FastForward) => p.seek(p.position() + step),
            Key::Media(rune::MediaKey::Rewind) => p.seek(p.position() - step),
            _ if e.mods.cmd || e.mods.logo || e.mods.alt => return false,
            _ => match char.as_str() {
                " " | "k" => p.toggle(),
                "f" => tx.toggle_full_screen(),
                "m" => {
                    p.mute();
                    p.volume_changed = Some(Instant::now());
                }
                "j" => p.seek(p.position() - 10.),
                "l" => p.seek(p.position() + 10.),
                "[" => p.speed((p.state.speed - 0.25).max(0.25), &self.core),
                "]" => p.speed((p.state.speed + 0.25).min(4.), &self.core),
                digit if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() => {
                    if let Some(d) = p.state.duration {
                        p.seek(d * (digit.as_bytes()[0] - b'0') as f64 / 10.);
                    }
                }
                _ => return false,
            },
        }
        true
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // libmpv may still own a hardware decoder. Let it release the device before
        // process exit unloads the driver's shared libraries on another thread.
        if let Some(player) = self.detach_player(false) {
            player.shutdown();
        }
        for worker in self.retiring.drain(..) {
            let _ = worker.join();
        }
        self.remember_activity();
    }
}

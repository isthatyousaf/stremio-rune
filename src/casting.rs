//! Transfer playback only after the user chooses a receiver. Keep libmpv
//! paused so switching back to this computer does not reload the stream.
mod relay;

use rune::Tx;
use rune_cast::{
    CastSession, CastStatus, Connection, Device, IdleReason, Media, PlayerState, SubtitleTrack,
};
use rune_playback::PlaybackState;
use std::{net::SocketAddr, time::Duration};
use stremio_core::models::common::Loadable;
use tokio::sync::{mpsc, oneshot};
use url::{Host, Url};

use crate::{
    State,
    engine::IO,
    playback::{Playing, web},
};
use relay::{Relay, Source};

#[derive(Default)]
pub(crate) enum Panel {
    #[default]
    Closed,
    Finding,
    Devices(Vec<Device>),
    Confirm(Device),
    Connecting(String),
    Error(&'static str),
}

#[derive(Default)]
pub(crate) struct Casting {
    pub panel: Panel,
    pub address: rune::TextEdit,
    pub remote: Option<Remote>,
    pending: Option<oneshot::Receiver<Result<Update, &'static str>>>,
    resume_local: bool,
}

enum Update {
    Devices(Vec<Device>),
    Connected(Remote),
}

pub(crate) struct Remote {
    pub name: String,
    pub subtitles: Vec<SubtitleTrack>,
    session: CastSession,
    media_id: i64,
    addr: SocketAddr,
    control: mpsc::UnboundedSender<Control>,
    error: mpsc::Receiver<()>,
    _relay: Option<Relay>,
}

enum Target {
    New(Device),
    Existing(Box<Remote>),
}

impl Target {
    fn name(&self) -> &str {
        match self {
            Self::New(d) => &d.name,
            Self::Existing(r) => &r.name,
        }
    }
}

pub(crate) enum Control {
    Transfer(oneshot::Sender<()>),
    Play(bool),
    Seek(f64),
    Mute(bool),
    Volume(f32),
    Subtitle(Option<usize>),
}

impl Remote {
    pub fn send(&self, request: Control) {
        let _ = self.control.send(request);
    }
    pub fn subtitle(&self) -> Option<usize> {
        self.session
            .current_status()
            .media?
            .active_track_ids
            .first()?
            .checked_sub(1)?
            .try_into()
            .ok()
    }
}

fn owns(status: &CastStatus, id: i64) -> bool {
    status.connection == Connection::Connected
        && status
            .app
            .as_ref()
            .is_some_and(|app| app.is_default_media_receiver())
        && status
            .media
            .as_ref()
            .is_some_and(|media| media.session_id == id)
}

async fn control_receiver(
    session: CastSession,
    id: i64,
    mut commands: mpsc::UnboundedReceiver<Control>,
    errors: mpsc::Sender<()>,
) {
    while let Some(request) = commands.recv().await {
        if !owns(&session.current_status(), id) || commands.is_closed() {
            break;
        }
        let result = match request {
            Control::Transfer(ack) => {
                // A replacement load now owns this connection. Closing the old
                // command channel must not stop the replacement on the TV.
                if ack.send(()).is_ok() {
                    return;
                }
                break;
            }
            Control::Play(true) => session.play().await,
            Control::Play(false) => session.pause().await,
            Control::Seek(t) => session.seek(t).await,
            Control::Mute(muted) => session.set_muted(muted).await,
            Control::Volume(level) => session.set_volume(level).await,
            Control::Subtitle(index) => session.set_subtitle(index).await,
        };
        if result.is_err() {
            let _ = errors.try_send(());
        }
    }
    if owns(&session.current_status(), id) {
        let _ = session.stop().await;
    }
    session.disconnect(false).await;
}

async fn connect(
    target: Target,
    mut media: Media,
    source: Option<Source>,
    cancel: &oneshot::Sender<Result<Update, &'static str>>,
) -> Result<Remote, &'static str> {
    let name = target.name().to_owned();
    let mut previous = None;
    let (session, addr) = match &target {
        Target::Existing(remote) => {
            let (handoff, reply) = oneshot::channel();
            remote.send(Control::Transfer(handoff));
            reply
                .await
                .map_err(|_| "The receiver stopped playing this video.")?;
            previous = Some(remote.media_id);
            (remote.session.clone(), remote.addr)
        }
        Target::New(device) => {
            let mut connection = None;
            for ip in &device.addresses {
                if cancel.is_closed() {
                    return Err("Cancelled");
                }
                let addr = SocketAddr::new(*ip, device.port);
                if let Ok(session) = CastSession::connect_addr(addr).await {
                    connection = Some((session, addr));
                    break;
                }
            }
            connection.ok_or(
                "Cannot connect to this receiver. Check that both devices are on the same network.",
            )?
        }
    };
    let result = load(&session, addr, name, &mut media, source, cancel).await;
    if result.is_err() && previous.is_some() {
        if previous.is_some_and(|id| owns(&session.current_status(), id)) {
            let _ = session.stop().await;
        }
        session.disconnect(false).await;
    }
    result
}

async fn load(
    session: &CastSession,
    addr: SocketAddr,
    name: String,
    media: &mut Media,
    source: Option<Source>,
    cancel: &oneshot::Sender<Result<Update, &'static str>>,
) -> Result<Remote, &'static str> {
    let relay = if let Some(source) = source {
        let server = Relay::start(addr, source)
            .await
            .map_err(|_| "Cannot share this video on the local network.")?;
        media.url = server.url.clone();
        Some(server)
    } else {
        None
    };
    if cancel.is_closed() {
        return Err("Cancelled");
    }
    session
        .load(media)
        .await
        .map_err(|_| "The receiver could not load this video. Check the format and connection.")?;
    let status = session.current_status();
    let id = status
        .media
        .as_ref()
        .ok_or("The receiver did not report playback.")?
        .session_id;
    if !owns(&status, id) {
        return Err("The receiver changed applications.");
    }
    let (control, commands) = mpsc::unbounded_channel();
    let (errors, error) = mpsc::channel(1);
    IO.spawn(control_receiver(session.clone(), id, commands, errors));
    Ok(Remote {
        name,
        addr,
        subtitles: std::mem::take(&mut media.subtitles),
        session: session.clone(),
        media_id: id,
        control,
        error,
        _relay: relay,
    })
}

fn mime(url: &Url) -> &'static str {
    match url
        .path()
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "m3u8" => "application/x-mpegURL",
        "mpd" => "application/dash+xml",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ts" => "video/mp2t",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        _ => "video/mp4",
    }
}

fn local(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(Host::Domain(s)) => s == "localhost" || s.ends_with(".localhost"),
        None => true,
    }
}

impl Playing {
    pub fn relay_required(&self) -> bool {
        local(&self.url)
            || self
                .selection
                .stream
                .behavior_hints
                .proxy_headers
                .as_ref()
                .is_some_and(|proxy| !proxy.request.is_empty())
    }

    fn source(&self) -> Result<Option<Source>, &'static str> {
        if !self.relay_required() {
            return Ok(None);
        }
        if let Some(path) = self.local_path() {
            return Ok(Some(Source::File(path)));
        }
        if !web(&self.url)
            || matches!(
                mime(&self.url),
                "application/x-mpegURL" | "application/dash+xml"
            )
        {
            return Err(
                "This playlist needs direct access from the receiver. Choose another stream.",
            );
        }
        let headers = crate::playback::stream_headers(&self.selection.stream)?;
        Ok(Some(Source::Stream(self.url.clone(), headers)))
    }

    pub fn cancel_cast_panel(&mut self) {
        self.cast.pending = None;
        self.cast.panel = Panel::Closed;
        if std::mem::take(&mut self.cast.resume_local) {
            let _ = self.player.set_paused(false);
        }
    }

    fn return_local(&mut self, resume: bool) {
        if self.cast.remote.take().is_none() {
            return;
        }
        self.seek(self.position());
        let _ = self.player.set_paused(!resume);
    }

    pub fn poll_cast(&mut self, native: &mut PlaybackState, tx: &mut Tx) -> Option<&'static str> {
        if let Some(rx) = &mut self.cast.pending {
            let result = match rx.try_recv() {
                Ok(update) => Some(update),
                Err(oneshot::error::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Casting was interrupted.")),
            };
            if let Some(update) = result {
                self.cast.pending = None;
                match update {
                    Ok(Update::Devices(devices)) => self.cast.panel = Panel::Devices(devices),
                    Ok(Update::Connected(remote)) => {
                        self.cast.panel = Panel::Closed;
                        self.cast.remote = Some(remote);
                        self.cast.resume_local = false;
                        self.reveal();
                    }
                    Err(message) => {
                        self.cancel_cast_panel();
                        self.cast.panel = Panel::Error(message);
                    }
                }
            }
        }
        let remote = self.cast.remote.as_mut()?;
        tx.wake_after(Duration::from_millis(350));
        let status = remote.session.current_status();
        if !owns(&status, remote.media_id) {
            self.return_local(false);
            return Some("Casting ended. Press Play to resume on this computer.");
        }
        let media = status.media.as_ref()?;
        if !apply_status(native, &status, media) {
            self.return_local(false);
            return Some("The receiver stopped playing this video.");
        }
        if remote.error.try_recv().is_ok() {
            return Some("The receiver could not complete that action.");
        }
        None
    }
}

fn apply_status(
    state: &mut PlaybackState,
    status: &CastStatus,
    media: &rune_cast::MediaStatus,
) -> bool {
    let done =
        media.player_state == PlayerState::Idle && media.idle_reason == Some(IdleReason::Finished);
    if media.player_state == PlayerState::Idle && !done {
        return false;
    }
    state.idle = false;
    state.eof = done;
    state.position = Some(media.position());
    state.duration = media.duration.or(state.duration);
    state.paused = done || media.player_state == PlayerState::Paused;
    state.loading = media.player_state == PlayerState::Loading;
    state.buffering = media.player_state == PlayerState::Buffering;
    state.buffering_percent = None;
    state.buffered_until = None;
    state.speed = media.playback_rate;
    state.seeking = false;
    state.volume = f64::from(status.volume.level) * 100.;
    state.muted = status.volume.muted;
    state.error = None;
    true
}

impl State {
    pub fn cast_menu(&mut self) {
        let Some(p) = &mut self.playing else { return };
        p.reveal();
        if p.cast.remote.is_some() {
            p.return_local(!p.state.paused);
            return;
        }
        // Snapshot scripts must not broadcast mDNS queries on the user's network.
        if rune::is_headless() {
            p.cast.panel = Panel::Devices(Vec::new());
            return;
        }
        p.cast.panel = Panel::Finding;
        let (send, receive) = oneshot::channel();
        p.cast.pending = Some(receive);
        let wake = self.wake.clone();
        IO.spawn(async move {
            let result = rune_cast::discover(Duration::from_secs(3))
                .await
                .map(|devices| {
                    Update::Devices(
                        devices
                            .into_iter()
                            .filter(|d| d.supports_video() && !d.is_group())
                            .collect(),
                    )
                })
                .map_err(
                    |_| "Cannot discover Cast devices. Check multicast access on your network.",
                );
            if send.send(result).is_ok() {
                wake();
            }
        });
    }

    pub fn cast_cancel(&mut self) {
        if let Some(p) = &mut self.playing {
            p.cancel_cast_panel();
        }
    }

    pub fn cast_start(&mut self) {
        let Some(p) = &mut self.playing else { return };
        let Panel::Confirm(device) = &p.cast.panel else {
            return;
        };
        let target = Target::New(device.clone());
        let start = p.position();
        self.cast_load(target, start);
    }

    pub(crate) fn cast_continue(&mut self, remote: Remote, start: f64) {
        self.cast_load(Target::Existing(Box::new(remote)), start);
    }

    fn cast_load(&mut self, target: Target, start: f64) {
        let Some(p) = &mut self.playing else {
            return;
        };
        let source = match p.source() {
            Ok(s) => s,
            Err(message) => {
                p.cast.panel = Panel::Error(message);
                return;
            }
        };
        let mut media = Media::new(p.url.to_string(), mime(&p.url));
        media.title = Some(p.title.clone());
        media.start_time = start;
        let m = self.core.read();
        media.live = m
            .player
            .meta_item
            .as_ref()
            .and_then(|m| m.content.as_ref()?.ready())
            .is_some_and(|item| item.is_live());
        for sub in p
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
            .filter(|sub| {
                web(&sub.url)
                    && !local(&sub.url)
                    && sub.url.path().to_ascii_lowercase().ends_with(".vtt")
            })
            .take(32)
        {
            if p.stream_state.subtitles_enabled == Some(true)
                && p.stream_state
                    .subtitle_track
                    .as_ref()
                    .is_some_and(|t| !t.embedded && t.id == sub.id)
            {
                media.active_subtitle = Some(media.subtitles.len());
            }
            media.subtitles.push(SubtitleTrack {
                url: sub.url.to_string(),
                language: Some(sub.lang.clone()),
                name: sub.label.clone(),
            });
        }
        p.cast.panel = Panel::Connecting(target.name().to_owned());
        p.cast.resume_local = matches!(&target, Target::New(_)) && !p.state.paused;
        let _ = p.player.set_paused(true);
        let (send, receive) = oneshot::channel();
        p.cast.pending = Some(receive);
        let wake = self.wake.clone();
        IO.spawn(async move {
            let result = connect(target, media, source, &send)
                .await
                .map(Update::Connected);
            if send.send(result).is_ok() {
                wake();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_targets_need_a_relay_and_hls_gets_a_playlist_type() {
        for address in [
            "file:///movie.mp4",
            "http://127.0.0.1:11470/movie",
            "http://[::1]/movie",
            "http://localhost/a",
        ] {
            assert!(local(&Url::parse(address).unwrap()));
        }
        let url = Url::parse("https://media.example/test.m3u8?quality=best").unwrap();
        assert!(!local(&url));
        assert_eq!(mime(&url), "application/x-mpegURL");
    }
    #[test]
    fn remote_progress_drives_the_player_until_the_receiver_stops() {
        let status = CastStatus::default();
        let mut state = PlaybackState::default();
        let mut media = rune_cast::MediaStatus {
            session_id: 1,
            player_state: PlayerState::Paused,
            idle_reason: None,
            content_id: None,
            title: None,
            duration: Some(300.),
            current_time: 15.,
            playback_rate: 1.,
            active_track_ids: vec![],
            updated_at: tokio::time::Instant::now(),
        };
        assert!(apply_status(&mut state, &status, &media));
        assert_eq!(state.position, Some(15.));
        assert!(state.paused);
        media.player_state = PlayerState::Idle;
        media.idle_reason = Some(IdleReason::Finished);
        assert!(apply_status(&mut state, &status, &media));
        assert!(state.eof);
        media.idle_reason = Some(IdleReason::Interrupted);
        assert!(!apply_status(&mut state, &status, &media));
    }
}

//! Desktop media keys and the Linux media widget use MPRIS on the session bus.
//! Only the playback snapshot and bounded command queue cross the UI boundary.
use rune::{Tx, Waker};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};
use tokio::sync::watch;
use zbus::{
    connection::Builder,
    interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Str},
};

use crate::{State, engine::IO, playback::Playing};

const PATH: &str = "/org/mpris/MediaPlayer2";
const NAME: &str = "org.mpris.MediaPlayer2.stremio_rune";

pub(crate) fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone)]
struct Snapshot {
    id: u64,
    title: String,
    status: &'static str,
    position: i64,
    length: i64,
    volume: f64,
    rate: f64,
    next: bool,
    seeks: u64,
}

impl Snapshot {
    fn new(p: &Playing, next: bool) -> Self {
        let status = if p.state.eof || p.state.idle {
            "Stopped"
        } else if p.state.paused {
            "Paused"
        } else {
            "Playing"
        };
        // Pasted URLs may end in opaque account-specific paths.
        let title = if (p.selection.meta_request.is_some() || p.url.scheme() == "file")
            && !p.title.contains("://")
        {
            p.title
                .chars()
                .filter(|ch| !ch.is_control())
                .take(240)
                .collect()
        } else {
            "Stremio Rune".into()
        };
        Self {
            id: p.track_id,
            title,
            status,
            next,
            seeks: p.seeks,
            length: micros(p.state.duration.unwrap_or_default()),
            position: micros(p.position()),
            volume: if p.state.muted {
                0.
            } else {
                p.state.volume / 100.
            },
            rate: p.state.speed,
        }
    }
    fn path(&self) -> ObjectPath<'static> {
        ObjectPath::try_from(format!("/org/stremio/Rune/track/{}", self.id))
            .expect("valid numeric track id")
    }
}

fn micros(seconds: f64) -> i64 {
    (seconds.max(0.) * 1_000_000.).round() as i64
}

enum Request {
    Raise,
    Quit,
    Toggle,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    Seek(f64),
    Position(f64),
    Volume(f64),
    Rate(f64),
}

#[derive(Clone)]
struct Remote {
    state: watch::Receiver<Snapshot>,
    send: mpsc::SyncSender<(u64, Request)>,
    wake: Waker,
}

impl Remote {
    fn request(&self, action: Request) {
        if self.send.try_send((self.state.borrow().id, action)).is_ok() {
            (self.wake)();
        }
    }
}

struct Root(Remote);

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {
        self.0.request(Request::Raise);
    }
    fn quit(&self) {
        self.0.request(Request::Quit);
    }
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn identity(&self) -> &str {
        "Stremio Rune"
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        "org.stremio.Rune"
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        vec![]
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        vec![]
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Remote {
    fn play_pause(&self) {
        self.request(Request::Toggle);
    }
    fn play(&self) {
        self.request(Request::Play);
    }
    fn pause(&self) {
        self.request(Request::Pause);
    }
    fn stop(&self) {
        self.request(Request::Stop);
    }
    fn next(&self) {
        if self.can_go_next() {
            self.request(Request::Next);
        }
    }
    fn previous(&self) {
        self.request(Request::Previous);
    }
    fn seek(&self, offset: i64) {
        if self.can_seek() {
            self.request(Request::Seek(offset as f64 / 1_000_000.));
        }
    }
    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        let current = self.state.borrow();
        if current.path() == track_id
            && current.length > 0
            && (0..=current.length).contains(&position)
        {
            let id = current.id;
            drop(current);
            if self
                .send
                .try_send((id, Request::Position(position as f64 / 1_000_000.)))
                .is_ok()
            {
                (self.wake)();
            }
        }
    }
    fn open_uri(&self, _uri: &str) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::NotSupported(
            "Use the desktop file or URL handler".into(),
        ))
    }
    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        self.state.borrow().status
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let info = self.state.borrow();
        let mut metadata = HashMap::from([
            ("mpris:trackid".into(), OwnedValue::from(info.path())),
            (
                "xesam:title".into(),
                OwnedValue::from(Str::from(info.title.as_str())),
            ),
        ]);
        if info.length > 0 {
            metadata.insert("mpris:length".into(), info.length.into());
        }
        metadata
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        self.state.borrow().position
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        self.state.borrow().rate
    }
    #[zbus(property)]
    fn set_rate(&mut self, value: f64) {
        if value == 0. {
            self.request(Request::Pause);
        } else if value.is_finite() {
            self.request(Request::Rate(value.clamp(0.1, 4.)));
        }
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        0.1
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        4.
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.state.borrow().volume
    }
    #[zbus(property)]
    fn set_volume(&mut self, value: f64) {
        if value.is_finite() {
            self.request(Request::Volume(100. * value.clamp(0., 1.)));
        }
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.state.borrow().next
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.can_seek()
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.state.borrow().length > 0
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

async fn serve(remote: Remote) -> zbus::Result<()> {
    let mut state = remote.state.clone();
    let connection = Builder::session()?
        .name(NAME)?
        .serve_at(PATH, Root(remote.clone()))?
        .serve_at(PATH, remote)?
        .build()
        .await?;
    let player = connection
        .object_server()
        .interface::<_, Remote>(PATH)
        .await?;
    let emitter = player.signal_emitter();
    let mut prev = state.borrow().clone();
    while state.changed().await.is_ok() {
        let current = state.borrow_and_update().clone();
        let ui = player.get().await;
        if prev.status != current.status {
            ui.playback_status_changed(emitter).await?;
        }
        if prev.id != current.id || prev.length != current.length {
            ui.metadata_changed(emitter).await?;
            ui.can_seek_changed(emitter).await?;
            ui.can_go_previous_changed(emitter).await?;
        }
        if prev.next != current.next {
            ui.can_go_next_changed(emitter).await?;
        }
        if prev.volume != current.volume {
            ui.volume_changed(emitter).await?;
        }
        if prev.rate != current.rate {
            ui.rate_changed(emitter).await?;
        }
        if prev.id == current.id && prev.seeks != current.seeks {
            Remote::seeked(emitter, current.position).await?;
        }
        prev = current;
    }
    Ok(())
}

pub(crate) struct Session {
    requests: mpsc::Receiver<(u64, Request)>,
    state: watch::Sender<Snapshot>,
}

impl Session {
    fn start(initial: Snapshot, wake: Waker) -> Self {
        let (state, rx) = watch::channel(initial);
        let (send, requests) = mpsc::sync_channel(32);
        IO.spawn(async move {
            let _ = serve(Remote {
                state: rx,
                send,
                wake,
            })
            .await;
        });
        Self { requests, state }
    }
}

impl State {
    pub(crate) fn poll_media(&mut self, tx: &mut Tx) -> bool {
        if self.ephemeral {
            return false;
        }
        let Some(p) = &self.playing else {
            self.media = None;
            return false;
        };
        let next = p.next_title(&self.core.read()).is_some();
        let session = self
            .media
            .get_or_insert_with(|| Session::start(Snapshot::new(p, next), self.wake.clone()));
        // MPRIS requires current position on reads, but no position-change broadcast
        // during normal playback. Wake the bus task only for actual property changes.
        session.state.send_if_modified(|old| {
            if old.id != p.track_id {
                *old = Snapshot::new(p, next);
                return true;
            }
            old.position = micros(p.position());
            let mut changed = false;
            macro_rules! update {
                ($field:ident,$new:expr) => {{
                    let value = $new;
                    if old.$field != value {
                        old.$field = value;
                        changed = true;
                    }
                }};
            }
            update!(length, micros(p.state.duration.unwrap_or_default()));
            update!(next, next);
            update!(seeks, p.seeks);
            update!(
                status,
                if p.state.eof || p.state.idle {
                    "Stopped"
                } else if p.state.paused {
                    "Paused"
                } else {
                    "Playing"
                }
            );
            update!(
                volume,
                if p.state.muted {
                    0.
                } else {
                    p.state.volume / 100.
                }
            );
            update!(rate, p.state.speed);
            changed
        });
        let mut changed = false;
        while let Some((id, action)) = self.media.as_ref().and_then(|s| s.requests.try_recv().ok())
        {
            let Some(p) = self.playing.as_mut().filter(|p| p.track_id == id) else {
                continue;
            };
            changed = true;
            match action {
                Request::Raise => tx.focus_window("main"),
                Request::Quit => tx.quit(),
                Request::Toggle => p.toggle(),
                Request::Pause if !p.state.paused => p.toggle(),
                Request::Play if p.state.paused || p.state.eof => p.toggle(),
                Request::Stop => self.close_player(),
                Request::Next => self.next_video(),
                Request::Previous => self.previous_video(),
                Request::Seek(delta) => p.seek(p.position() + delta),
                Request::Position(position) => p.seek(position),
                Request::Volume(value) => p.volume(value),
                Request::Rate(rate) => p.speed(rate, &self.core),
                _ => {}
            }
        }
        changed
    }
}

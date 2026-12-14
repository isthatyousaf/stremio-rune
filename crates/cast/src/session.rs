//! A connection to one Cast device and the Default Media Receiver running on it.

use crate::proto::{
    self, CastMessage, NS_CONNECTION, NS_HEARTBEAT, NS_MEDIA, NS_RECEIVER, RECEIVER, SENDER,
};
use crate::status::{CastStatus, Connection, ReceiverApp};
use crate::{DEFAULT_MEDIA_RECEIVER, Device, Error, Result};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};
use tokio_rustls::rustls::pki_types::ServerName;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Launching an app or loading media can take several seconds on older devices.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const HEARTBEAT: Duration = Duration::from_secs(5);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(15);
/// Bounds writes to a device that stopped reading, which would block the heartbeat.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// What to play. Build with struct update syntax:
/// `Media { title: Some("…".into()), ..Media::new(url, "video/mp4") }`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Media {
    /// HTTP(S) URL reachable by the device.
    pub url: String,
    /// MIME type, e.g. `video/mp4`, `application/x-mpegurl`.
    pub content_type: String,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    /// Artwork URL.
    pub image: Option<String>,
    /// Live streams have no duration and cannot always seek.
    pub live: bool,
    /// Start position in seconds.
    pub start_time: f64,
    /// WebVTT tracks. The serving host must allow CORS for the device.
    pub subtitles: Vec<SubtitleTrack>,
    /// Index into `subtitles` to enable on load.
    pub active_subtitle: Option<usize>,
}

impl Media {
    pub fn new(url: impl Into<String>, content_type: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            content_type: content_type.into(),
            ..Self::default()
        }
    }

    fn to_json(&self) -> Value {
        let mut metadata = json!({"metadataType": 0});
        if let Some(title) = &self.title {
            metadata["title"] = json!(title);
        }
        if let Some(subtitle) = &self.subtitle {
            metadata["subtitle"] = json!(subtitle);
        }
        if let Some(image) = &self.image {
            metadata["images"] = json!([{"url": image}]);
        }
        let tracks: Vec<Value> = (1..)
            .zip(&self.subtitles)
            .map(|(id, t)| {
                let mut track = json!({"trackId": id, "type": "TEXT", "subtype": "SUBTITLES",
                    "trackContentId": t.url, "trackContentType": "text/vtt"});
                if let Some(language) = &t.language {
                    track["language"] = json!(language);
                }
                if let Some(name) = &t.name {
                    track["name"] = json!(name);
                }
                track
            })
            .collect();
        json!({
            "contentId": self.url,
            "contentUrl": self.url,
            "contentType": self.content_type,
            "streamType": if self.live { "LIVE" } else { "BUFFERED" },
            "metadata": metadata,
            "tracks": tracks,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubtitleTrack {
    /// WebVTT URL reachable by the device.
    pub url: String,
    /// BCP 47 language tag, e.g. `en`.
    pub language: Option<String>,
    pub name: Option<String>,
}

/// Track id of `subtitles[index]` in device messages.
fn track_id(index: usize) -> u64 {
    index as u64 + 1
}

/// Handle to a connected device. Clones share one connection, which closes when
/// [`CastSession::disconnect`] is called or the last clone is dropped (leaving any
/// playback running on the device).
#[derive(Clone, Debug)]
pub struct CastSession {
    commands: mpsc::Sender<Command>,
    status: watch::Receiver<CastStatus>,
}

impl CastSession {
    /// Connects to the first reachable address of a discovered device.
    pub async fn connect(device: &Device) -> Result<Self> {
        let mut last = Error::Connect("device has no addresses".into());
        for ip in &device.addresses {
            match Self::connect_addr(SocketAddr::new(*ip, device.port)).await {
                Ok(session) => return Ok(session),
                Err(err) => last = err,
            }
        }
        Err(last)
    }

    /// Connects to a device by address (Cast devices listen on port 8009).
    pub async fn connect_addr(addr: SocketAddr) -> Result<Self> {
        let err = |e: &dyn std::fmt::Display| Error::Connect(format!("{addr}: {e}"));
        let connector = crate::tls::connector().map_err(|e| err(&e))?;
        let tls = timeout(CONNECT_TIMEOUT, async {
            let tcp = TcpStream::connect(addr).await?;
            tcp.set_nodelay(true)?;
            connector
                .connect(ServerName::IpAddress(addr.ip().into()), tcp)
                .await
        })
        .await
        .map_err(|_| err(&"timed out"))?
        .map_err(|e| err(&e))?;
        Self::start(tls).await
    }

    /// Runs the protocol over an established stream and fetches the receiver status.
    pub(crate) async fn start<S>(stream: S) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (status_tx, status) = watch::channel(CastStatus::default());
        let (commands, command_rx) = mpsc::channel(16);
        tokio::spawn(run(stream, command_rx, status_tx));
        let session = Self { commands, status };
        session
            .request(NS_RECEIVER, RECEIVER, json!({"type": "GET_STATUS"}))
            .await?;
        Ok(session)
    }

    /// Subscribes to status changes.
    pub fn status(&self) -> watch::Receiver<CastStatus> {
        self.status.clone()
    }

    pub fn current_status(&self) -> CastStatus {
        self.status.borrow().clone()
    }

    /// Launches the Default Media Receiver if needed and loads `media`, replacing
    /// whatever it plays. Returns once the device accepted the media.
    pub async fn load(&self, media: &Media) -> Result<()> {
        let app = self.ensure_media_receiver().await?;
        let mut payload = json!({
            "type": "LOAD",
            "sessionId": app.session_id,
            "media": media.to_json(),
            "autoplay": true,
            "currentTime": media.start_time,
        });
        if let Some(index) = media.active_subtitle.filter(|i| *i < media.subtitles.len()) {
            payload["activeTrackIds"] = json!([track_id(index)]);
        }
        let reply = self.request(NS_MEDIA, &app.transport_id, payload).await?;
        expect(&reply, "LOAD", "MEDIA_STATUS")
    }

    pub async fn play(&self) -> Result<()> {
        self.media_command("PLAY", json!({})).await
    }

    pub async fn pause(&self) -> Result<()> {
        self.media_command("PAUSE", json!({})).await
    }

    /// Seeks to `seconds` from the start.
    pub async fn seek(&self, seconds: f64) -> Result<()> {
        self.media_command("SEEK", json!({"currentTime": seconds.max(0.0)}))
            .await
    }

    /// Stops playback; the receiver app stays open.
    pub async fn stop(&self) -> Result<()> {
        self.media_command("STOP", json!({})).await
    }

    /// Enables `subtitles[index]` of the loaded [`Media`], or none.
    pub async fn set_subtitle(&self, index: Option<usize>) -> Result<()> {
        let ids: Vec<u64> = index.map(track_id).into_iter().collect();
        self.media_command("EDIT_TRACKS_INFO", json!({"activeTrackIds": ids}))
            .await
    }

    /// Sets the device volume, clamped to 0.0..=1.0.
    pub async fn set_volume(&self, level: f32) -> Result<()> {
        self.set_volume_json(json!({"level": level.clamp(0.0, 1.0)}))
            .await
    }

    pub async fn set_muted(&self, muted: bool) -> Result<()> {
        self.set_volume_json(json!({"muted": muted})).await
    }

    /// Closes the connection. With `stop_app`, first quits the Default Media
    /// Receiver (ending playback); other apps are never stopped. Never fails:
    /// on return the status is `Disconnected`.
    pub async fn disconnect(&self, stop_app: bool) {
        let app = self.status.borrow().app.clone();
        if let Some(app) = app.filter(|a| stop_app && a.is_default_media_receiver()) {
            let _ = self
                .request(
                    NS_RECEIVER,
                    RECEIVER,
                    json!({"type": "STOP", "sessionId": app.session_id}),
                )
                .await;
        }
        let _ = self.commands.send(Command::Close).await;
        let mut status = self.status.clone();
        let _ = timeout(
            CONNECT_TIMEOUT,
            status.wait_for(|s| s.connection != Connection::Connected),
        )
        .await;
    }

    async fn ensure_media_receiver(&self) -> Result<ReceiverApp> {
        if let Some(app) = self
            .status
            .borrow()
            .app
            .clone()
            .filter(ReceiverApp::is_default_media_receiver)
        {
            return Ok(app);
        }
        let reply = self
            .request(
                NS_RECEIVER,
                RECEIVER,
                json!({"type": "LAUNCH", "appId": DEFAULT_MEDIA_RECEIVER}),
            )
            .await?;
        expect(&reply, "LAUNCH", "RECEIVER_STATUS")?;
        // The reply may predate the app being ready; its transport arrives in a later status.
        let mut status = self.status.clone();
        let ready = |s: &CastStatus| {
            s.app
                .as_ref()
                .is_some_and(ReceiverApp::is_default_media_receiver)
        };
        let wait = timeout(REQUEST_TIMEOUT, status.wait_for(ready))
            .await
            .map_err(|_| Error::Timeout)?;
        let app = wait.map_err(|_| Error::Disconnected)?.app.clone();
        app.ok_or(Error::Disconnected)
    }

    async fn media_command(&self, kind: &str, mut payload: Value) -> Result<()> {
        let target = {
            let status = self.status.borrow();
            if status.connection != Connection::Connected {
                return Err(Error::Disconnected);
            }
            status
                .app
                .as_ref()
                .map(|a| a.transport_id.clone())
                .zip(status.media.as_ref().map(|m| m.session_id))
        };
        let (transport, media_session) = target.ok_or(Error::NoMedia)?;
        payload["type"] = json!(kind);
        payload["mediaSessionId"] = json!(media_session);
        let reply = self.request(NS_MEDIA, &transport, payload).await?;
        expect(&reply, kind, "MEDIA_STATUS")
    }

    async fn set_volume_json(&self, volume: Value) -> Result<()> {
        let reply = self
            .request(
                NS_RECEIVER,
                RECEIVER,
                json!({"type": "SET_VOLUME", "volume": volume}),
            )
            .await?;
        expect(&reply, "SET_VOLUME", "RECEIVER_STATUS")
    }

    async fn request(
        &self,
        namespace: &'static str,
        destination: &str,
        payload: Value,
    ) -> Result<Value> {
        let (reply, response) = oneshot::channel();
        let command = Command::Send {
            namespace,
            destination: destination.into(),
            payload,
            reply: Some(reply),
        };
        self.commands
            .send(command)
            .await
            .map_err(|_| Error::Disconnected)?;
        match timeout(REQUEST_TIMEOUT, response).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err(Error::Disconnected),
            Err(_) => Err(Error::Timeout),
        }
    }
}

/// Maps a device reply to success when its type is `ok`.
fn expect(reply: &Value, request: &str, ok: &str) -> Result<()> {
    let kind = reply["type"].as_str().unwrap_or_default();
    if kind == ok {
        return Ok(());
    }
    let reason = describe_error(reply);
    Err(match kind {
        "LOAD_FAILED" => Error::LoadFailed(reason),
        _ => Error::Rejected {
            request: request.into(),
            reason,
        },
    })
}

fn describe_error(reply: &Value) -> String {
    let kind = reply["type"].as_str().unwrap_or("unknown reply");
    let detail = ["reason", "detailedErrorCode"]
        .iter()
        .find_map(|k| match &reply[k] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        });
    detail.map_or_else(|| kind.to_string(), |d| format!("{kind} ({d})"))
}

#[derive(Debug)]
enum Command {
    Send {
        namespace: &'static str,
        destination: String,
        payload: Value,
        /// Gets the device reply carrying the generated `requestId`.
        reply: Option<oneshot::Sender<Value>>,
    },
    Close,
}

/// Owns the stream: writes commands, dispatches replies, answers and sends heartbeats.
struct Actor<W> {
    writer: W,
    status: watch::Sender<CastStatus>,
    pending: HashMap<u64, oneshot::Sender<Value>>,
    next_request_id: u64,
    /// Destinations with an open virtual connection, besides `receiver-0`.
    connected: HashSet<String>,
}

async fn run<S>(stream: S, commands: mpsc::Receiver<Command>, status: watch::Sender<CastStatus>)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut reader, writer) = tokio::io::split(stream);
    // Reading runs in its own task because a partial frame read is not cancel-safe.
    let (frame_tx, frames) = mpsc::channel(16);
    let reader_task = tokio::spawn(async move {
        loop {
            let frame = proto::read_frame(&mut reader).await;
            let failed = frame.is_err();
            if frame_tx.send(frame).await.is_err() || failed {
                break;
            }
        }
    });
    let mut actor = Actor {
        writer,
        status,
        pending: HashMap::new(),
        next_request_id: 1,
        connected: HashSet::new(),
    };
    let error = actor.serve(frames, commands).await.err();
    reader_task.abort();
    let _ = timeout(WRITE_TIMEOUT, actor.writer.shutdown()).await;
    actor.pending.clear();
    actor
        .status
        .send_modify(|s| s.connection = Connection::Disconnected { error });
}

type Frame = std::io::Result<CastMessage>;

impl<W: AsyncWrite + Unpin> Actor<W> {
    /// Returns `Ok` when closed by the sender, otherwise the reason the connection ended.
    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Frame>,
        mut commands: mpsc::Receiver<Command>,
    ) -> Result<(), String> {
        self.write(NS_CONNECTION, RECEIVER, json!({"type": "CONNECT"}))
            .await?;
        let mut heartbeat = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut last_seen = Instant::now();
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(Ok(msg)) => {
                        last_seen = Instant::now();
                        self.handle(msg).await?;
                    }
                    Some(Err(e)) if e.kind() != std::io::ErrorKind::UnexpectedEof => {
                        return Err(format!("connection lost: {e}"));
                    }
                    _ => return Err("the device closed the connection".into()),
                },
                command = commands.recv() => match command {
                    Some(Command::Send { namespace, destination, payload, reply }) => {
                        self.send(namespace, destination, payload, reply).await?;
                    }
                    Some(Command::Close) | None => {
                        for destination in std::mem::take(&mut self.connected).into_iter().chain([RECEIVER.into()]) {
                            self.write(NS_CONNECTION, &destination, json!({"type": "CLOSE"})).await?;
                        }
                        return Ok(());
                    }
                },
                _ = heartbeat.tick() => {
                    if last_seen.elapsed() >= HEARTBEAT_TIMEOUT {
                        return Err("the device stopped responding".into());
                    }
                    self.pending.retain(|_, reply| !reply.is_closed());
                    self.write(NS_HEARTBEAT, RECEIVER, json!({"type": "PING"})).await?;
                }
            }
        }
    }

    async fn send(
        &mut self,
        namespace: &str,
        destination: String,
        mut payload: Value,
        reply: Option<oneshot::Sender<Value>>,
    ) -> Result<(), String> {
        if destination != RECEIVER && !self.connected.contains(&destination) {
            self.write(NS_CONNECTION, &destination, json!({"type": "CONNECT"}))
                .await?;
            self.connected.insert(destination.clone());
        }
        if let Some(reply) = reply {
            let id = self.next_request_id;
            self.next_request_id += 1;
            payload["requestId"] = json!(id);
            self.pending.insert(id, reply);
        }
        self.write(namespace, &destination, payload).await
    }

    async fn handle(&mut self, msg: CastMessage) -> Result<(), String> {
        let payload = msg.payload();
        let kind = payload["type"].as_str().unwrap_or_default();
        match (msg.namespace.as_str(), kind) {
            (NS_HEARTBEAT, "PING") => {
                self.write(NS_HEARTBEAT, &msg.source_id, json!({"type": "PONG"}))
                    .await?
            }
            (NS_CONNECTION, "CLOSE") if msg.source_id == RECEIVER => {
                return Err("the device closed the connection".into());
            }
            (NS_CONNECTION, "CLOSE") => {
                self.connected.remove(&msg.source_id);
                self.status.send_if_modified(|s| {
                    let ours = s
                        .app
                        .as_ref()
                        .is_some_and(|a| a.transport_id == msg.source_id);
                    ours && s.media.take().is_some()
                });
            }
            (NS_RECEIVER, "RECEIVER_STATUS") => self
                .status
                .send_modify(|s| s.apply_receiver(&payload["status"])),
            (NS_MEDIA, "MEDIA_STATUS") => self.status.send_modify(|s| s.apply_media(&payload)),
            _ => {}
        }
        let id = payload["requestId"].as_u64().unwrap_or_default();
        match self.pending.remove(&id) {
            Some(reply) => _ = reply.send(payload),
            None if is_error(kind) => self
                .status
                .send_modify(|s| s.error = Some(describe_error(&payload))),
            None => {}
        }
        Ok(())
    }

    async fn write(
        &mut self,
        namespace: &str,
        destination: &str,
        payload: Value,
    ) -> Result<(), String> {
        let msg = CastMessage::json(SENDER, destination, namespace, &payload);
        match timeout(WRITE_TIMEOUT, proto::write_frame(&mut self.writer, &msg)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(format!("connection lost: {e}")),
            Err(_) => Err("the device stopped reading".into()),
        }
    }
}

#[cfg(test)]
mod tests;

fn is_error(kind: &str) -> bool {
    matches!(
        kind,
        "LOAD_FAILED"
            | "LOAD_CANCELLED"
            | "INVALID_REQUEST"
            | "INVALID_PLAYER_STATE"
            | "LAUNCH_ERROR"
            | "ERROR"
    )
}

//! Optional Linux Discord Rich Presence. Connect only during opted-in catalog
//! playback. The IPC payload never needs account credentials or a media URL.
use crate::{engine::IO, playback::Playing};
use serde_json::{Value, json};
use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::watch,
    time::timeout,
};

const TIMEOUT: Duration = Duration::from_secs(3);
const RECONNECT: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq, Eq, Clone)]
struct Activity {
    title: String,
    paused: bool,
    start: Option<i64>,
    end: Option<i64>,
}

fn title(name: &str, catalog: bool) -> Option<String> {
    let name = name.trim();
    if !catalog || name.is_empty() || name.contains(['/', '\\', '?']) || name.starts_with("magnet:")
    {
        return None;
    }
    let mut title: String = name.chars().filter(|c| !c.is_control()).take(128).collect();
    if title.len() > 128 {
        title.truncate(title.floor_char_boundary(128));
    }
    if title.chars().count() == 1 {
        title.push_str(" · Stremio");
    }
    (!title.is_empty()).then_some(title)
}

impl Activity {
    fn new(
        title: String,
        paused: bool,
        time: f64,
        duration: Option<f64>,
        speed: f64,
        now: i64,
    ) -> Self {
        let rate = speed.clamp(0.1, 4.);
        let start = (!paused).then(|| now.saturating_sub((time / rate) as i64));
        let end = duration
            .filter(|&d| !paused && d > time)
            .map(|d| now.saturating_add(((d - time) / rate) as i64));
        Self {
            title,
            paused,
            start,
            end,
        }
    }

    fn differs(&self, next: &Self) -> bool {
        fn drift(old: Option<i64>, new: Option<i64>) -> bool {
            match (old, new) {
                (Some(a), Some(b)) => a.abs_diff(b) > 5,
                _ => old != new,
            }
        }
        self.title != next.title
            || self.paused != next.paused
            || drift(self.start, next.start)
            || drift(self.end, next.end)
    }

    fn payload(&self) -> Value {
        let mut data = json!({
            "type": 3,
            "state": if self.paused { "Paused" } else { "Watching" },
            "details": self.title
        });
        if let Some(start) = self.start {
            data["timestamps"] = json!({"start":start});
            if let Some(end) = self.end {
                data["timestamps"]["end"] = end.into();
            }
        }
        data
    }
}

pub(crate) struct Session {
    activity: watch::Sender<Activity>,
    last: Instant,
    track: u64,
}

pub(crate) fn update(
    active: &mut Option<Session>,
    client_id: Option<u64>,
    playback: Option<&Playing>,
) {
    let Some((id, p)) = client_id.zip(playback).filter(|(_, p)| {
        !(p.state.idle || p.state.loading || p.state.eof || p.state.error.is_some())
    }) else {
        *active = None;
        return;
    };
    if let Some(session) = active.as_ref()
        && p.track_id == session.track
        && p.state.paused == session.activity.borrow().paused
        && session.last.elapsed() < Duration::from_secs(1)
    {
        return;
    }
    let Some(name) = title(&p.title, p.selection.meta_request.is_some()) else {
        *active = None;
        return;
    };
    let activity = Activity::new(
        name,
        p.state.paused,
        p.position(),
        p.state.duration,
        p.state.speed,
        chrono::Utc::now().timestamp(),
    );
    if let Some(session) = active {
        session.last = Instant::now();
        session.track = p.track_id;
        session.activity.send_if_modified(|old| {
            if !old.differs(&activity) {
                return false;
            }
            *old = activity;
            true
        });
    } else {
        let (send, receive) = watch::channel(activity);
        IO.spawn(run(id, receive));
        *active = Some(Session {
            activity: send,
            last: Instant::now(),
            track: p.track_id,
        });
    }
}

async fn run(id: u64, mut events: watch::Receiver<Activity>) {
    while events.has_changed().is_ok() {
        if let Ok(Ok(mut stream)) = timeout(TIMEOUT, connect()).await {
            let _ = serve(&mut stream, id, &mut events).await;
        }
        // While Discord is closed there is no reason to keep waking the UI.
        let retry = tokio::time::sleep(RECONNECT);
        tokio::pin!(retry);
        loop {
            tokio::select! {
                _ = &mut retry => break,
                changed = events.changed() => if changed.is_err() { return; },
            }
        }
    }
}

async fn connect() -> io::Result<UnixStream> {
    let mut roots = Vec::new();
    if let Some(runtime) = dirs::runtime_dir() {
        roots.push(runtime.clone());
        roots.push(runtime.join("app/com.discordapp.Discord"));
    }
    for variable in ["TMPDIR", "TMP", "TEMP"] {
        if let Some(folder) = std::env::var_os(variable)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            roots.push(folder);
        }
    }
    roots.push(PathBuf::from("/tmp"));
    for root in roots {
        for i in 0..10 {
            if let Ok(ipc) = UnixStream::connect(root.join(format!("discord-ipc-{i}"))).await
                && ipc
                    .peer_cred()
                    .is_ok_and(|cred| cred.uid() == rustix::process::geteuid().as_raw())
            {
                return Ok(ipc);
            }
        }
    }
    Err(io::ErrorKind::NotConnected.into())
}

async fn send(stream: &mut UnixStream, op: u32, payload: &[u8]) -> io::Result<()> {
    timeout(TIMEOUT, async {
        stream.write_u32_le(op).await?;
        stream.write_u32_le(payload.len() as u32).await?;
        stream.write_all(payload).await
    })
    .await?
}

async fn receive(stream: &mut UnixStream) -> io::Result<(u32, Vec<u8>)> {
    let first = timeout(TIMEOUT, stream.read_u8()).await??;
    read_frame(stream, first).await
}

async fn read_frame(stream: &mut UnixStream, first: u8) -> io::Result<(u32, Vec<u8>)> {
    timeout(TIMEOUT, async {
        let mut header = [first, 0, 0, 0];
        stream.read_exact(&mut header[1..]).await?;
        let opcode = u32::from_le_bytes(header);
        let len = stream.read_u32_le().await?;
        if len > 64 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![0; len as usize];
        stream.read_exact(&mut bytes).await?;
        Ok((opcode, bytes))
    })
    .await?
}

async fn serve(
    stream: &mut UnixStream,
    id: u64,
    events: &mut watch::Receiver<Activity>,
) -> io::Result<()> {
    let hello = json!({"v":1,"client_id":id.to_string()});
    send(stream, 0, hello.to_string().as_bytes()).await?;
    let (op, bytes) = receive(stream).await?;
    if op != 1 || serde_json::from_slice::<Value>(&bytes)?["evt"] != "READY" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut nonce = 0_u64;
    if events.has_changed().is_err() {
        return Ok(());
    }
    loop {
        let closing = events.has_changed().is_err();
        nonce += 1;
        let data = json!({
            "cmd":"SET_ACTIVITY", "nonce":nonce.to_string(),
            "args":{"pid":std::process::id(), "activity": if closing { Value::Null } else { events.borrow_and_update().payload() }}
        });
        send(stream, 1, data.to_string().as_bytes()).await?;
        if closing {
            return Ok(());
        }
        loop {
            // Only time out a partial frame. A healthy peer may be silent for hours.
            let mut prefix = [0u8];
            tokio::select! {
                _ = events.changed() => break,
                read = stream.read(&mut prefix) => {
                    if read? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
                    let (op, bytes) = read_frame(stream, prefix[0]).await?;
                    match op {
                        3 => send(stream, 4, &bytes).await?,
                        1 if serde_json::from_slice::<Value>(&bytes)?["evt"] != "ERROR" => {},
                        4 => {},
                        _ => return Err(io::ErrorKind::ConnectionAborted.into()),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_links_and_files_and_only_refreshes_significant_changes() {
        assert!(title("home video.mp4", false).is_none());
        assert!(title("https://example.test/private", true).is_none());
        assert!(title("magnet:?xt=urn:example", true).is_none());
        assert!(title("media?token=private", true).is_none());
        assert!(title(&"电影".repeat(60), true).unwrap().len() <= 128);
        let at = |elapsed| Activity::new("Episode".into(), false, elapsed, Some(100.), 1., 2000);
        assert!(!at(0.).differs(&at(2.)));
        assert!(at(0.).differs(&at(44.)));
    }

    #[tokio::test]
    async fn sends_watching_and_paused_then_clears_when_the_session_ends() {
        let (mut ipc, mut peer) = UnixStream::pair().unwrap();
        let (publish, mut activity) = watch::channel(Activity::new(
            "Season 1".into(),
            false,
            12.,
            Some(192.),
            2.,
            2000,
        ));
        let worker = tokio::spawn(async move { serve(&mut ipc, 123, &mut activity).await });
        let (op, bytes) = receive(&mut peer).await.unwrap();
        assert_eq!(op, 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"v":1,"client_id":"123"})
        );
        send(&mut peer, 1, br#"{"evt":"READY"}"#).await.unwrap();
        let (op, bytes) = receive(&mut peer).await.unwrap();
        assert_eq!(op, 1);
        let command: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(command["cmd"], "SET_ACTIVITY");
        assert_eq!(command["args"]["pid"], std::process::id());
        assert_eq!(
            command["args"]["activity"],
            json!({
                "type":3, "details":"Season 1", "state":"Watching",
                "timestamps":{"start":1994, "end":2090}
            })
        );
        send(&mut peer, 1, br#"{"cmd":"SET_ACTIVITY","nonce":"1"}"#)
            .await
            .unwrap();
        send(&mut peer, 3, b"test").await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap(), (4, b"test".to_vec()));
        publish.send_replace(Activity::new(
            "Season 1".into(),
            true,
            34.,
            Some(192.),
            1.,
            2000,
        ));
        let (_, bytes) = receive(&mut peer).await.unwrap();
        let paused: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            paused["args"]["activity"],
            json!({"type":3,"state":"Paused","details":"Season 1"})
        );
        drop(publish);
        let (_, bytes) = receive(&mut peer).await.unwrap();
        let clear: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            clear["args"],
            json!({"pid": std::process::id(),"activity":null})
        );
        worker.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn never_publishes_a_title_without_a_ready_response() {
        let (mut ipc, mut peer) = UnixStream::pair().unwrap();
        let (_publish, mut activity) =
            watch::channel(Activity::new("Private".into(), true, 0., None, 1., 2000));
        let worker = tokio::spawn(async move { serve(&mut ipc, 123, &mut activity).await });
        let (op, bytes) = receive(&mut peer).await.unwrap();
        assert_eq!(op, 0);
        assert!(!String::from_utf8_lossy(&bytes).contains("Private"));
        send(&mut peer, 1, br#"{"evt":"ERROR"}"#).await.unwrap();
        assert!(worker.await.unwrap().is_err());
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
    }
}

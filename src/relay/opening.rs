//! mpv opens a large film with several requests in a row: the start, the index
//! at the end, the start again and then the position to play. Each one waits
//! for a new connection. Fetch the end together with the start, and keep the
//! first download for the moment that mpv comes back to it.
use std::{
    collections::VecDeque,
    sync::{Arc, Weak, atomic::Ordering::Relaxed},
    time::Duration,
};

use futures::{
    FutureExt,
    future::{BoxFuture, Shared, join_all},
};
use http::{
    Method,
    header::{self, HeaderMap, HeaderValue},
};
use hyper::body::Bytes;
use tokio::{sync::oneshot, task::JoinSet, time::timeout};
use url::Url;

use super::{Extent, Session, debrid::Ask, debrid::Debrid, lock};

/// The index of a film of up to about four hours fits in the last pieces. Small
/// pieces side by side arrive sooner than one large part.
const PIECE: u64 = if cfg!(test) { 16 << 10 } else { 1 << 20 };
const PIECES: u64 = 4;
/// Smaller files open quickly without this.
const LARGE: u64 = if cfg!(test) { 256 << 10 } else { 64 << 20 };
/// mpv reads less than this before it leaves the start.
const KEEP: usize = if cfg!(test) { 128 << 10 } else { 16 << 20 };
/// A server closes a connection that nobody reads.
const PARKED: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(10)
};
/// Ask the server again if a piece takes longer.
const WAIT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_millis(2500)
};

/// A piece that takes this long is of no use any more.
const LIFETIME: Duration = Duration::from_secs(8);

type Piece = Shared<BoxFuture<'static, Option<Bytes>>>;

/// The end of the file, on its way or in memory. The requests stop with it.
pub(super) struct Tail {
    start: u64,
    size: u64,
    pieces: Vec<Piece>,
    /// Only here to end with the rest.
    _tasks: JoinSet<()>,
}

/// One piece, or None if the reply is anything else.
async fn piece(debrid: &Debrid, server: &Url, ask: &Ask, session: &Weak<Session>) -> Option<Bytes> {
    let (mut reply, mut next) = debrid.ask(server, ask).await.ok()?;
    let extent = Extent::of(&reply)?;
    let exact = Some(extent.start) == ask.start()
        && extent.length == Some(PIECE)
        && extent.size == *lock(&ask.size);
    if !exact {
        return None;
    }
    let mut data = Vec::with_capacity(PIECE as usize);
    while let Some(chunk) = next {
        if chunk.len() > data.capacity() - data.len() {
            return None;
        }
        data.extend_from_slice(&chunk);
        let session = session.upgrade()?;
        session.received.fetch_add(chunk.len() as u64, Relaxed);
        drop(session);
        next = reply.chunk().await.ok()?;
    }
    (data.len() as u64 == PIECE).then(|| data.into())
}

impl Tail {
    /// `size` comes from the add-on. If it is wrong, the servers refuse.
    pub fn fetch(
        debrid: &Arc<Debrid>,
        link: &Url,
        headers: &HeaderMap,
        size: u64,
        session: &Arc<Session>,
    ) -> Option<Self> {
        if size < LARGE {
            return None;
        }
        let start = size - PIECE * PIECES;
        let server = debrid.best(link);
        let mut tasks = JoinSet::new();
        let pieces = (0..PIECES).map(|index| {
            let from = start + PIECE * index;
            let mut headers = headers.clone();
            let range = format!("bytes={from}-{}", from + PIECE - 1);
            headers.insert(header::RANGE, HeaderValue::from_str(&range).ok()?);
            let ask = Ask {
                link: link.clone(),
                method: Method::GET,
                headers,
                size: Arc::new(Some(size).into()),
            };
            let (debrid, server) = (debrid.clone(), server.clone());
            let session = Arc::downgrade(session);
            let (send, data) = oneshot::channel();
            tasks.spawn(async move {
                let piece = timeout(LIFETIME, piece(&debrid, &server, &ask, &session));
                let _ = send.send(piece.await.ok().flatten());
            });
            Some(data.map(|data| data.ok().flatten()).boxed().shared())
        });
        Some(Self {
            start,
            size,
            pieces: pieces.collect::<Option<_>>()?,
            _tasks: tasks,
        })
    }

    /// The rest of a file with this size. None if the caller must ask a server:
    /// a reply that breaks off would send mpv back here again and again.
    pub fn read(
        &self,
        from: u64,
        size: u64,
    ) -> Option<impl Future<Output = Option<Vec<Bytes>>> + use<>> {
        if size != self.size || from < self.start {
            return None;
        }
        let offset = from - self.start;
        let index = usize::try_from(offset / PIECE).ok()?;
        let skip = usize::try_from(offset % PIECE).ok()?;
        let pieces = join_all(self.pieces.get(index..)?.to_vec());
        Some(async move {
            let pieces = timeout(WAIT, pieces).await.ok()?;
            let mut pieces = pieces.into_iter().collect::<Option<Vec<_>>>()?;
            let first = pieces.first_mut()?;
            *first = first.slice(skip..);
            Some(pieces)
        })
    }
}

/// The start of a download. It stays usable while it is short.
#[derive(Default)]
pub(super) struct Kept {
    data: Vec<Bytes>,
    length: usize,
}

impl Kept {
    /// Whether there is room for more.
    pub fn push(&mut self, data: &Bytes) -> bool {
        self.length += data.len();
        self.data.push(data.clone());
        self.length <= KEEP
    }

    /// Everything from this position on.
    fn from(&self, start: u64) -> VecDeque<Bytes> {
        let mut skip = start as usize;
        let mut rest = VecDeque::new();
        for data in &self.data {
            if skip < data.len() {
                rest.push_back(data.slice(skip..));
            }
            skip = skip.saturating_sub(data.len());
        }
        rest
    }
}

/// A download from the start of the file that mpv left.
pub(super) struct Parked {
    pub kept: Kept,
    pub reply: reqwest::Response,
    pub server: Url,
    pub missing: Option<u64>,
}

impl Parked {
    /// Keeps it for a moment.
    pub fn store(self, session: &Arc<Session>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let number = {
            let mut place = lock(&session.parked);
            let number = place.0 + 1;
            *place = (number, Some(self));
            number
        };
        let session: Weak<Session> = Arc::downgrade(session);
        runtime.spawn(async move {
            tokio::time::sleep(PARKED).await;
            if let Some(session) = session.upgrade() {
                let mut place = lock(&session.parked);
                if place.0 == number {
                    place.1 = None;
                }
            }
        });
    }

    /// The kept data from this position on, if mpv comes back to it. A server
    /// that failed meanwhile must not get another chance.
    pub fn take(session: &Session, best: &Url, from: u64) -> Option<(Self, VecDeque<Bytes>)> {
        let parked = lock(&session.parked)
            .1
            .take_if(|parked| from < parked.kept.length as u64)
            .filter(|parked| parked.server == *best)?;
        let data = parked.kept.from(from);
        Some((parked, data))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Relay,
        fake::{Act, Fake, LATER, addon, debrid, get},
    };
    use super::*;

    const SIZE: usize = 300 << 10;

    /// Every position has its own data.
    fn film() -> Arc<Vec<u8>> {
        let words = (0..SIZE as u32 / 4).flat_map(u32::to_le_bytes);
        Arc::new(words.collect())
    }

    async fn plays(relay: &Relay, from: usize) {
        let reply = get(relay, from).await;
        assert_eq!(reply.status(), 206);
        let range = format!("bytes {from}-{}/{SIZE}", SIZE - 1);
        assert_eq!(reply.headers()["Content-Range"], range.as_str());
        assert!(reply.bytes().await.unwrap() == film()[from..], "wrong data");
    }

    /// Reads a little from the start and leaves, as mpv does.
    async fn glance(relay: &Relay) {
        let mut reply = get(relay, 0).await;
        let mut seen = 0;
        while seen < 40_000 {
            seen += reply.chunk().await.unwrap().unwrap().len();
        }
        drop(reply);
        // Let the relay notice.
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    const PAUSE: Act = Act::PauseAt(50_000, Duration::from_millis(250));

    #[tokio::test]
    async fn a_film_opens_with_the_first_requests() {
        let server = Fake::new(PAUSE, film()).await;
        let (url, asked) = addon(&server.url).await;
        let relay = Relay::with_servers(url, Some(SIZE as u64), debrid(&[])).unwrap();
        glance(&relay).await;
        // The start and the pieces of the end.
        assert_eq!(server.requests(), 1 + PIECES as usize);
        for from in [SIZE - 40_000, SIZE - 1, SIZE - (PIECE * PIECES) as usize] {
            plays(&relay, from).await;
        }
        // Back to the start. The first download goes on to the end.
        plays(&relay, 11_066).await;
        assert_eq!(server.requests(), 0, "asked again");
        assert_eq!(lock(&asked).len(), 1);
        let all = SIZE as u64 + PIECE * PIECES;
        assert_eq!(relay.received(), Some(all), "counted data twice");
        // The film itself still comes from a server.
        plays(&relay, 100_000).await;
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn a_wrong_size_from_the_add_on_does_no_harm() {
        for size in [SIZE as u64 - 7, SIZE as u64 + 900_000, 5] {
            let server = Fake::new(Act::Send, film()).await;
            let (url, _) = addon(&server.url).await;
            let servers = debrid(&[]);
            let relay = Relay::with_servers(url, Some(size), servers.clone()).unwrap();
            plays(&relay, 0).await;
            server.requests();
            plays(&relay, SIZE - 20_000).await;
            assert_eq!(server.requests(), 1);
            assert!(!servers.blames(&server.url), "blamed for a wrong size");
        }
    }

    #[tokio::test]
    async fn an_end_that_does_not_arrive_comes_from_another_server() {
        for problem in [
            Act::Refuse(503),
            Act::Silence,
            Act::CloseAfter(9_000),
            Act::EndAfter(9_000),
            Act::Repeat,
            Act::HideSize,
        ] {
            // The unknown server gets the requests for the end.
            let (bad, good) = (
                Fake::new(problem, film()).await,
                Fake::new(Act::Send, film()).await,
            );
            let (url, _) = addon(&good.url).await;
            let relay = Relay::with_servers(url, Some(SIZE as u64), debrid(&[&bad])).unwrap();
            plays(&relay, 0).await;
            good.requests();
            let started = std::time::Instant::now();
            plays(&relay, SIZE - 20_000).await;
            assert!(started.elapsed() < WAIT * 4);
            assert_eq!(good.requests(), 1);
            let most = (2 * SIZE - (SIZE - 20_000)) as u64 + PIECE * PIECES;
            assert!(relay.received().unwrap() <= most, "read too much");
        }
    }

    #[tokio::test]
    async fn one_missing_piece_sends_mpv_to_a_server() {
        let server = Fake::new(Act::RefuseEnd, film()).await;
        let (url, _) = addon(&server.url).await;
        let relay = Relay::with_servers(url, Some(SIZE as u64), debrid(&[])).unwrap();
        plays(&relay, 0).await;
        assert_eq!(server.requests(), 1 + PIECES as usize);
        // The first piece that this needs is here. The last one is not.
        plays(&relay, SIZE - 40_000).await;
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn requests_for_the_end_stop_with_the_video() {
        let (silent, good) = (
            Fake::new(Act::Silence, film()).await,
            Fake::new(Act::Send, film()).await,
        );
        let (url, _) = addon(&good.url).await;
        let relay = Relay::with_servers(url, Some(SIZE as u64), debrid(&[&silent])).unwrap();
        plays(&relay, 0).await;
        let session = Arc::downgrade(&relay.session);
        assert!(session.upgrade().is_some());
        // The comparison of the servers also waits for this one, but not long.
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(silent.open.load(Relaxed), PIECES as usize);
        drop(relay);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(session.upgrade().is_none());
        assert_eq!(silent.open.load(Relaxed), 0);
    }

    #[tokio::test]
    async fn a_new_link_starts_without_the_old_parts() {
        let server = Fake::new(PAUSE, film()).await;
        let (url, asked) = addon(&server.url).await;
        let relay = Relay::with_servers(url, Some(SIZE as u64), debrid(&[])).unwrap();
        glance(&relay).await;
        server.set(Act::RefuseOnce(404));
        plays(&relay, 150_000).await;
        assert_eq!(lock(&asked).len(), 2);
        server.requests();
        plays(&relay, SIZE - 20_000).await;
        plays(&relay, 11_066).await;
        assert_eq!(server.requests(), 2);
    }

    #[tokio::test]
    async fn a_server_that_failed_does_not_continue_the_start() {
        let (first, second) = (
            Fake::new(PAUSE, film()).await,
            Fake::new(LATER, film()).await,
        );
        let (url, _) = addon(&first.url).await;
        let servers = debrid(&[&first, &second]);
        let relay = Relay::with_servers(url, None, servers.clone()).unwrap();
        glance(&relay).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        servers.demote(&first.url);
        assert_eq!([&first, &second].map(Fake::requests), [1, 1]);
        plays(&relay, 11_066).await;
        assert_eq!([&first, &second].map(Fake::requests), [0, 1]);
    }

    #[tokio::test]
    async fn a_part_of_the_file_is_not_its_start() {
        let server = Fake::new(PAUSE, film()).await;
        let (url, _) = addon(&server.url).await;
        let relay = Relay::with_servers(url, None, debrid(&[])).unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let part = client.get(&relay.url).header("Range", "bytes=0-99999");
        let mut reply = part.send().await.unwrap();
        reply.chunk().await.unwrap().unwrap();
        drop(reply);
        tokio::time::sleep(Duration::from_millis(30)).await;
        server.requests();
        plays(&relay, 5_000).await;
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn a_start_that_mpv_left_is_dropped_after_a_moment() {
        let server = Fake::new(PAUSE, film()).await;
        let (url, _) = addon(&server.url).await;
        let relay = Relay::with_servers(url, None, debrid(&[])).unwrap();
        glance(&relay).await;
        tokio::time::sleep(PARKED).await;
        server.requests();
        plays(&relay, 11_066).await;
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn a_long_start_is_not_kept() {
        let pause = Act::PauseAt(KEEP + 50_000, Duration::from_millis(250));
        let server = Fake::new(pause, film()).await;
        let (url, _) = addon(&server.url).await;
        let relay = Relay::with_servers(url, None, debrid(&[])).unwrap();
        glance(&relay).await;
        server.requests();
        plays(&relay, 11_066).await;
        assert_eq!(server.requests(), 1);
    }

    #[tokio::test]
    async fn only_a_position_that_is_here_continues_the_first_download() {
        let server = Fake::new(PAUSE, film()).await;
        let (url, _) = addon(&server.url).await;
        let relay = Relay::with_servers(url, None, debrid(&[])).unwrap();
        glance(&relay).await;
        server.requests();
        server.set(LATER);
        plays(&relay, 200_000).await;
        assert_eq!(server.requests(), 1);
        plays(&relay, 0).await;
        assert_eq!(server.requests(), 0, "lost the start");
    }

    /// The start and the position to play. The index comes from memory.
    #[test]
    fn mpv_opens_a_film_in_the_middle_with_one_more_request() {
        let raw = ["rawvideo", "-pix_fmt", "yuv420p"];
        opens(
            ".mkv",
            &raw,
            Act::PauseAt(60_000, Duration::from_millis(200)),
            2,
        );
        // A part of the index is missing. Everything else still helps.
        opens(".mkv", &raw, Act::RefuseEnd, 3);
        // The index of this one covers several pieces.
        let coded = ["mpeg4", "-g", "1", "-r", "120"];
        opens(".mp4", &coded, Act::Send, 3);
        opens(".mp4", &coded, Act::RefuseEnd, 4);
    }

    fn opens(kind: &str, codec: &[&str], act: Act, requests: usize) {
        use rune_playback::{OpenOptions, Player, PlayerConfig};
        let film = tempfile::Builder::new().suffix(kind).tempfile().unwrap();
        let status = std::process::Command::new("ffmpeg")
            .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=320x240:rate=10:duration=60")
            .arg("-c:v")
            .args(codec)
            .arg(film.path())
            .status()
            .unwrap();
        assert!(status.success());
        let film = Arc::new(std::fs::read(film.path()).unwrap());
        let size = film.len() as u64;
        let (relay, server) = crate::engine::IO.block_on(async {
            let server = Fake::new(act, film).await;
            let (url, _) = addon(&server.url).await;
            let relay = Relay::with_servers(url, Some(size), debrid(&[])).unwrap();
            (relay, server)
        });
        let player = Player::new(PlayerConfig {
            audio_output: Some("null".into()),
            ..Default::default()
        })
        .unwrap();
        let options = OpenOptions {
            start_position: Some(40.),
            paused: true,
            ..Default::default()
        };
        player.open(&relay.url, &options).unwrap();
        let limit = std::time::Instant::now() + Duration::from_secs(10);
        while player.latest_frame().is_none() {
            assert_eq!(player.state().error, None);
            assert!(std::time::Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            player
                .state()
                .position
                .is_some_and(|p| (p - 40.).abs() < 0.2)
        );
        let ranges: Vec<_> = lock(&server.seen)
            .iter()
            .map(|head| head.split_once("range: bytes=").unwrap().1)
            .map(|range| range.lines().next().unwrap().to_owned())
            .filter(|range| range.ends_with('-'))
            .collect();
        assert!(ranges.len() <= requests, "{ranges:?}");
        assert_eq!(ranges[0], "0-");
        player.shutdown();
    }
}

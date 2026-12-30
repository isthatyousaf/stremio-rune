//! Real-Debrid's download servers. An add-on's link leads to one of them, but
//! the same path works on the others. That is an observation and not a
//! documented feature, so the server from the link always gets its chance.
//!
//! All servers get the first request. The fastest one serves the video, and
//! the others are ranked for the moment that it fails.
use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::Duration,
};

use futures::{StreamExt, stream::FuturesUnordered};
use http::{
    Method,
    header::{self, HeaderMap},
};
use reqwest::redirect::Policy;
use tokio::{sync::mpsc, time::Instant};
use url::Url;

use super::{Extent, Failure, PLAYER, Reply, attempt, client, lock, playlist};

const DOMAIN: &str = ".download.real-debrid.com";
/// Servers in Europe, Asia, America and Africa.
const SERVERS: [&str; 10] = [
    "45", "86", "20", "sgp1-4", "kul1-4", "mum1-4", "hkg1-4", "lax1-4", "mia1-4", "jnb1-4",
];
/// Compare the servers again after this time.
const RECHECK: Duration = Duration::from_secs(30 * 60);
/// A good reply starts within about two seconds, even from another continent.
const SILENCE: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_millis(2500)
};
/// The limit for one server in a comparison.
const CHECK_LIMIT: Duration = if cfg!(test) {
    Duration::from_millis(600)
} else {
    Duration::from_secs(8)
};
/// The wait before asking a server again.
const PAUSE: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_millis(700)
};
/// More attempts for the server from the link after all servers failed twice.
const LAST_ATTEMPTS: usize = 3;

pub(super) static SHARED: LazyLock<Arc<Debrid>> = LazyLock::new(|| {
    let servers = SERVERS.map(|name| {
        let url = format!("https://{name}{DOMAIN}/");
        Url::parse(&url).expect("valid server name")
    });
    Arc::new(Debrid::new(servers.into(), |url| {
        url.host_str().is_some_and(|host| host.ends_with(DOMAIN))
    }))
});

pub(super) struct Debrid {
    /// Follows an add-on's redirects, but stops before a download server.
    pub resolver: reqwest::Client,
    pub owns: fn(&Url) -> bool,
    servers: Vec<Url>,
    ranking: Mutex<Ranking>,
}

/// One request of the player, for any of the servers.
#[derive(Clone)]
pub(super) struct Ask {
    pub link: Url,
    pub method: Method,
    pub headers: HeaderMap,
    /// The size of the file, once a reply has told it. All requests for one
    /// video share it.
    pub size: Arc<Mutex<Option<u64>>>,
}

impl Ask {
    /// The first byte that the player wants.
    fn start(&self) -> Option<u64> {
        let Some(range) = self.headers.get(header::RANGE) else {
            return Some(0);
        };
        let range = range.to_str().ok()?.strip_prefix("bytes=")?;
        range.split_once('-')?.0.parse().ok()
    }

    /// The size of the file, if known, for a reply that starts or continues the
    /// video. An error page is no video.
    fn fits(&self, (reply, first): &Reply) -> Option<Option<u64>> {
        let extent = Extent::of(reply).filter(|extent| extent.consistent)?;
        let first = first.as_deref()?;
        (self.start() == Some(extent.start) && !(extent.start == 0 && playlist(first)))
            .then_some(extent.size)
    }

    /// Never continue a video with data from another place or another file. Two
    /// first replies can arrive together, and only one decides on the size.
    pub fn accept(&self, reply: &Reply) -> Result<(), Failure> {
        if self.method != Method::GET {
            return Ok(());
        }
        let size = self.fits(reply).ok_or(Failure::NO_REPLY)?;
        match size {
            Some(size) if *lock(&self.size).get_or_insert(size) != size => Err(Failure::NO_REPLY),
            _ => Ok(()),
        }
    }

    /// As `accept`, for a reply that may stay unused.
    fn could_accept(&self, reply: &Reply) -> bool {
        let known = *lock(&self.size);
        self.method != Method::GET
            || self
                .fits(reply)
                .is_some_and(|size| size.zip(known).is_none_or(|(size, known)| size == known))
    }
}

/// A reply and the server that was asked. A redirect can change the address.
type Found = (Reply, Url);

#[derive(Default)]
struct Ranking {
    checked: Option<Instant>,
    servers: Vec<Ranked>,
}

struct Ranked {
    server: Url,
    delay: Duration,
    failures: u32,
}

fn origin(url: &Url) -> Url {
    let mut origin = url.clone();
    origin.set_path("/");
    origin.set_query(None);
    origin.set_fragment(None);
    // Only http(s) addresses get here, and they accept both changes.
    let _ = origin.set_username("");
    let _ = origin.set_password(None);
    origin
}

impl Ranking {
    /// Whether the caller must compare the servers now.
    fn start_check(&mut self, now: Instant) -> bool {
        if self.checked.is_some_and(|at| now - at < RECHECK) {
            return false;
        }
        self.checked = Some(now);
        self.servers.clear();
        true
    }

    fn entry(&mut self, server: &Url) -> &mut Ranked {
        let index = self
            .servers
            .iter()
            .position(|known| &known.server == server)
            .unwrap_or_else(|| {
                self.servers.push(Ranked {
                    server: server.clone(),
                    delay: Duration::MAX,
                    failures: 0,
                });
                self.servers.len() - 1
            });
        &mut self.servers[index]
    }

    /// Servers without a failure come first, and faster ones before others. A
    /// failure is worse than an unknown speed. Another video can have used
    /// servers that are no candidates for this one.
    fn order(&self, mut candidates: Vec<Url>) -> Vec<Url> {
        candidates.sort_by_key(|server| {
            self.servers
                .iter()
                .find(|known| known.server == *server)
                .map_or((0, Duration::MAX), |known| (known.failures, known.delay))
        });
        candidates
    }
}

impl Debrid {
    pub fn new(servers: Vec<Url>, owns: fn(&Url) -> bool) -> Self {
        let policy = Policy::custom(move |redirect| {
            if owns(redirect.url()) {
                redirect.stop()
            } else {
                Policy::limited(16).redirect(redirect)
            }
        });
        Self {
            resolver: client(policy),
            owns,
            servers,
            ranking: Mutex::default(),
        }
    }

    fn ranking(&self) -> MutexGuard<'_, Ranking> {
        lock(&self.ranking)
    }

    /// Prefer another server from now on.
    pub fn demote(&self, server: &Url) {
        self.ranking().entry(server).failures += 1;
    }

    /// The server from the link and all others, each of them once.
    fn candidates(&self, assigned: &Url) -> Vec<Url> {
        let others = self.servers.iter().filter(|server| *server != assigned);
        std::iter::once(assigned).chain(others).cloned().collect()
    }

    async fn ask(&self, server: &Url, ask: &Ask) -> Result<Reply, Failure> {
        let mut url = server.clone();
        url.set_path(ask.link.path());
        url.set_query(ask.link.query());
        let request = PLAYER
            .request(ask.method.clone(), url.clone())
            .headers(ask.headers.clone());
        let reply = attempt(request, &url, |_| false).await;
        let reply = reply.map_err(|failure| Failure {
            real_debrid: true,
            ..failure
        })?;
        if ask.could_accept(&reply) {
            Ok(reply)
        } else {
            Err(Failure::NO_REPLY)
        }
    }

    /// Sends the request to every server and ranks them. The comparison runs
    /// to its end by itself: the player can close or seek at any time, and the
    /// ranking also serves the next requests.
    fn race(self: &Arc<Self>, ask: &Ask) -> mpsc::Receiver<(Url, Result<Reply, Failure>)> {
        let servers = self.candidates(&origin(&ask.link));
        let (send, replies) = mpsc::channel(servers.len());
        let (debrid, ask) = (self.clone(), ask.clone());
        tokio::spawn(async move {
            let started = Instant::now();
            let mut asked: FuturesUnordered<_> = servers
                .into_iter()
                .map(|server| async {
                    let reply = tokio::time::timeout(CHECK_LIMIT, debrid.ask(&server, &ask));
                    let reply = reply.await.unwrap_or(Err(Failure::NO_REPLY));
                    (server, reply)
                })
                .collect();
            let mut useful = false;
            while let Some((server, reply)) = asked.next().await {
                {
                    let mut ranking = debrid.ranking();
                    let entry = ranking.entry(&server);
                    if reply.is_ok() {
                        entry.delay = started.elapsed();
                        useful = true;
                    } else {
                        entry.failures += 1;
                    }
                }
                let _ = send.send((server, reply)).await;
            }
            if !useful {
                // This says nothing about the servers. Compare them again.
                debrid.ranking().checked = None;
            }
        });
        replies
    }

    /// Asks the best server, and the next one if it fails or stays silent.
    pub async fn fetch(self: &Arc<Self>, ask: &Ask, deadline: Instant) -> Result<Found, Failure> {
        let assigned = origin(&ask.link);
        // Real-Debrid can end the exchange of servers, and one server can miss
        // a file. It is gone if the server from the link and another one agree.
        let mut verdict = None;
        let mut refused = Vec::new();
        let check = self.ranking().start_check(Instant::now());
        if check {
            let mut replies = self.race(ask);
            while let Ok(Some((server, reply))) =
                tokio::time::timeout_at(deadline, replies.recv()).await
            {
                match reply.and_then(|reply| ask.accept(&reply).map(|()| reply)) {
                    Ok(reply) => return Ok((reply, server)),
                    Err(failure) if !failure.temporary() => {
                        if server == assigned {
                            verdict = Some(failure);
                        }
                        refused.push(server);
                    }
                    Err(_) => {}
                }
            }
            if refused.len() > 1
                && let Some(failure) = verdict
            {
                return Err(failure);
            }
        }
        let servers = self.ranking().order(self.candidates(&assigned));
        let mut queue = VecDeque::new();
        for round in u32::from(check)..2 {
            for (index, server) in servers.iter().enumerate() {
                let again = index == 0 && round > 0;
                queue.push_back((server.clone(), if again { PAUSE } else { Duration::ZERO }));
            }
        }
        queue.extend(std::iter::repeat_n(
            (assigned.clone(), PAUSE),
            LAST_ATTEMPTS,
        ));
        queue.retain(|(server, _)| !refused.contains(server));
        let start = |(server, delay): (Url, Duration)| async move {
            tokio::time::sleep(delay).await;
            let reply = self.ask(&server, ask).await;
            (server, reply)
        };
        let mut attempts = FuturesUnordered::new();
        let mut latest = None;
        let mut last = Failure::NO_REPLY;
        loop {
            if attempts.is_empty() {
                let Some(next) = queue.pop_front() else {
                    return Err(verdict.unwrap_or(last));
                };
                latest = Some(next.0.clone());
                attempts.push(start(next));
            }
            tokio::select! {
                Some((server, reply)) = attempts.next() => {
                    match reply.and_then(|reply| ask.accept(&reply).map(|()| reply)) {
                        Ok(reply) => {
                            // These servers miss a file that another one has.
                            refused.iter().for_each(|server| self.demote(server));
                            return Ok((reply, server));
                        }
                        Err(failure) if failure.temporary() => {
                            self.demote(&server);
                            last = failure;
                        }
                        Err(failure) => {
                            last = failure;
                            if server == assigned {
                                verdict = Some(failure);
                            }
                            if !refused.contains(&server) {
                                refused.push(server.clone());
                            }
                            if refused.len() > 1
                                && let Some(failure) = verdict
                            {
                                return Err(failure);
                            }
                            queue.retain(|(next, _)| *next != server);
                            // Let the server from the link decide next.
                            if let Some(index) = queue.iter().position(|next| next.0 == assigned)
                                && let Some(next) = queue.remove(index)
                            {
                                queue.push_front(next);
                            }
                        }
                    }
                }
                () = tokio::time::sleep(SILENCE), if !queue.is_empty() => {
                    if let Some(server) = latest.take() {
                        self.demote(&server);
                    }
                    if let Some(next) = queue.pop_front() {
                        latest = Some(next.0.clone());
                        attempts.push(start(next));
                    }
                }
                () = tokio::time::sleep_until(deadline) => return Err(verdict.unwrap_or(last)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::Relay;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    fn server(name: &str) -> Url {
        format!("https://{name}{DOMAIN}/").parse().unwrap()
    }

    #[test]
    fn reliable_servers_come_first_and_the_faster_ones_lead() {
        let mut ranking = Ranking::default();
        let now = Instant::now();
        assert!(ranking.start_check(now));
        for (name, delay) in [("a", 900), ("b", 300), ("c", 600)] {
            ranking.entry(&server(name)).delay = Duration::from_millis(delay);
        }
        ranking.entry(&server("dead")).failures = 1;
        let names = |ranking: &Ranking| -> Vec<String> {
            let known = ["a", "b", "c", "dead", "new"].map(server);
            let order = ranking.order(known.into());
            let name = |url: &Url| {
                url.host_str()
                    .unwrap()
                    .split('.')
                    .next()
                    .unwrap()
                    .to_owned()
            };
            order.iter().map(name).collect()
        };
        assert_eq!(names(&ranking), ["b", "c", "a", "new", "dead"]);
        ranking.entry(&server("b")).failures += 1;
        assert_eq!(names(&ranking), ["c", "a", "new", "b", "dead"]);
        // Only candidates for this video count.
        assert_eq!(ranking.order(vec![server("a")]), [server("a")]);
        assert!(!ranking.start_check(now + RECHECK / 2));
        assert!(ranking.start_check(now + RECHECK));
        assert!(ranking.servers.is_empty());
    }

    #[test]
    fn only_download_servers_are_exchanged() {
        let owns = |url: &str| (SHARED.owns)(&url.parse().unwrap());
        assert!(owns("https://sgpo1-4.download.real-debrid.com/d/X/a.mkv"));
        for other in [
            "https://real-debrid.com/d/X",
            "https://download.real-debrid.com.example/d/X",
            "https://addon.example/sgpo1-4.download.real-debrid.com/a.mkv",
        ] {
            assert!(!owns(other), "{other}");
        }
    }

    /// What a fake server does with a request.
    #[derive(Clone, Copy, PartialEq)]
    enum Act {
        Send,
        SendAfter(Duration),
        Refuse(u16),
        Silence,
        /// Falls silent after this many bytes.
        StopAt(usize),
        /// Closes the connection after this many bytes.
        CloseAfter(usize),
        /// The same without a length in the reply.
        EndAfter(usize),
        /// The length in the reply contradicts the range.
        Shorten(usize),
        /// Refuses one request and sends the next ones.
        RefuseOnce(u16),
        /// Any other reply.
        Raw(&'static str),
    }

    struct Fake {
        url: Url,
        act: Arc<Mutex<Act>>,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        async fn new(act: Act, file: Arc<Vec<u8>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let fake = Self {
                url: format!("http://{}/", listener.local_addr().unwrap())
                    .parse()
                    .unwrap(),
                act: Arc::new(Mutex::new(act)),
                seen: Arc::default(),
            };
            let (act, seen) = (fake.act.clone(), fake.seen.clone());
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    let (act, seen, file) = (act.clone(), seen.clone(), file.clone());
                    tokio::spawn(async move {
                        let act = {
                            let mut next = lock(&act);
                            let act = *next;
                            if let Act::RefuseOnce(_) = act {
                                *next = Act::Send;
                            }
                            act
                        };
                        let _ = Self::answer(socket, act, &seen, &file).await;
                    });
                }
            });
            fake
        }

        async fn answer(
            mut socket: TcpStream,
            act: Act,
            seen: &Mutex<Vec<String>>,
            file: &[u8],
        ) -> std::io::Result<()> {
            let mut head = vec![0; 4096];
            let n = socket.read(&mut head).await?;
            let head = String::from_utf8_lossy(&head[..n]).to_lowercase();
            let from = head
                .split_once("range: bytes=")
                .and_then(|(_, range)| range.split('-').next()?.parse().ok())
                .unwrap_or(0);
            lock(seen).push(head);
            let mut end = file.len();
            match act {
                Act::Send => {}
                Act::SendAfter(delay) => tokio::time::sleep(delay).await,
                Act::StopAt(at) => end = at.max(from),
                Act::CloseAfter(count) | Act::EndAfter(count) | Act::Shorten(count) => {
                    end = (from + count).min(file.len());
                }
                Act::Raw(reply) => return socket.write_all(reply.as_bytes()).await,
                Act::Silence => return std::future::pending().await,
                Act::Refuse(status) | Act::RefuseOnce(status) => {
                    let reply = format!(
                        "HTTP/1.1 {status} No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return socket.write_all(reply.as_bytes()).await;
                }
            }
            let (last, size) = (file.len() - 1, file.len());
            let length = match act {
                Act::EndAfter(_) => String::new(),
                Act::Shorten(_) => format!("Content-Length: {}\r\n", end - from),
                _ => format!("Content-Length: {}\r\n", size - from),
            };
            let reply = format!(
                "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {from}-{last}/{size}\r\n{length}Connection: close\r\n\r\n",
            );
            socket.write_all(reply.as_bytes()).await?;
            socket.write_all(&file[from..end]).await?;
            if end < size && matches!(act, Act::StopAt(_)) {
                std::future::pending::<()>().await;
            }
            Ok(())
        }

        fn set(&self, act: Act) {
            *lock(&self.act) = act;
        }

        /// The number of requests since the last call.
        fn requests(&self) -> usize {
            std::mem::take(&mut *lock(&self.seen)).len()
        }
    }

    /// An add-on that redirects to a file on one of the servers.
    async fn addon(server: &Url) -> (Url, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/play?key=secret", listener.local_addr().unwrap());
        let seen = Arc::<Mutex<Vec<String>>>::default();
        let (log, server) = (seen.clone(), server.clone());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut head = vec![0; 4096];
                let n = socket.read(&mut head).await.unwrap();
                let count = {
                    let mut log = lock(&log);
                    log.push(String::from_utf8_lossy(&head[..n]).to_lowercase());
                    log.len()
                };
                let reply = format!(
                    "HTTP/1.1 307 Moved\r\nLocation: {server}d/link{count}/film.mkv\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        (url.parse().unwrap(), seen)
    }

    fn file() -> Arc<Vec<u8>> {
        Arc::new((0..200).collect())
    }

    fn debrid(servers: &[&Fake]) -> Arc<Debrid> {
        let servers = servers.iter().map(|fake| fake.url.clone()).collect();
        Arc::new(Debrid::new(servers, |url| url.path().starts_with("/d/")))
    }

    async fn get(relay: &Relay, from: usize) -> reqwest::Response {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        client
            .get(&relay.url)
            .header("Range", format!("bytes={from}-"))
            .header("User-Agent", "player")
            .header("Cookie", "session=1")
            .header("X-Private", "token")
            .send()
            .await
            .unwrap()
    }

    async fn plays(relay: &Relay, from: usize) {
        let reply = get(relay, from).await;
        assert_eq!(reply.status(), 206);
        assert_eq!(reply.bytes().await.unwrap(), file()[from..]);
    }

    const LATER: Act = Act::SendAfter(Duration::from_millis(80));

    #[tokio::test]
    async fn the_fastest_server_plays_without_asking_the_add_on_again() {
        let (slow, fast) = (
            Fake::new(LATER, file()).await,
            Fake::new(Act::Send, file()).await,
        );
        let broken = Fake::new(Act::Refuse(503), file()).await;
        // The add-on chooses the broken server.
        let (url, asked) = addon(&broken.url).await;
        let relay = Relay::with_servers(url, debrid(&[&slow, &fast])).unwrap();
        plays(&relay, 0).await;
        // The comparison also asks the server from the link.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!([&slow, &fast, &broken].map(Fake::requests), [1, 1, 1]);
        for from in [50, 120] {
            plays(&relay, from).await;
        }
        assert_eq!([&slow, &fast, &broken].map(Fake::requests), [0, 2, 0]);
        assert_eq!(lock(&asked).len(), 1);
        assert_eq!(relay.failure(), None);
    }

    #[tokio::test]
    async fn a_server_that_fails_or_hangs_is_replaced_and_avoided() {
        for problem in [Act::Refuse(503), Act::Refuse(400), Act::Silence] {
            let (first, second) = (
                Fake::new(Act::Send, file()).await,
                Fake::new(LATER, file()).await,
            );
            let (url, _) = addon(&first.url).await;
            let relay = Relay::with_servers(url, debrid(&[&first, &second])).unwrap();
            plays(&relay, 0).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!([&first, &second].map(Fake::requests), [1, 1]);
            first.set(problem);
            let started = Instant::now();
            plays(&relay, 10).await;
            assert!(started.elapsed() < SILENCE * 3);
            assert_eq!([&first, &second].map(Fake::requests), [1, 1]);
            plays(&relay, 20).await;
            assert_eq!(
                [&first, &second].map(Fake::requests),
                [0, 1],
                "asked it again"
            );
        }
    }

    #[tokio::test]
    async fn servers_never_see_private_headers() {
        let server = Fake::new(Act::Send, file()).await;
        let (url, asked) = addon(&server.url).await;
        let relay = Relay::with_servers(url, debrid(&[])).unwrap();
        plays(&relay, 30).await;
        let asked = lock(&asked).join("");
        assert!(asked.contains("cookie: session=1") && asked.contains("x-private: token"));
        let seen = lock(&server.seen).join("");
        assert!(seen.contains("range: bytes=30-") && seen.contains("user-agent: player"));
        for private in ["session", "token", "secret", "referer"] {
            assert!(!seen.contains(private), "{private} in {seen}");
        }
    }

    #[tokio::test]
    async fn an_expired_link_is_replaced_once() {
        let (first, second) = (
            Fake::new(Act::Send, file()).await,
            Fake::new(LATER, file()).await,
        );
        let (url, asked) = addon(&first.url).await;
        let relay = Relay::with_servers(url, debrid(&[&first, &second])).unwrap();
        plays(&relay, 0).await;
        first.set(Act::Refuse(404));
        second.set(Act::Refuse(404));
        assert_eq!(get(&relay, 10).await.status(), 404);
        assert_eq!(lock(&asked).len(), 2, "did not ask for a new link once");
        let failure = relay.failure().unwrap();
        assert!(failure.real_debrid && failure.status.unwrap() == 404);
        first.set(Act::Send);
        plays(&relay, 10).await;
        assert!(
            lock(&first.seen)
                .last()
                .unwrap()
                .starts_with("get /d/link2/")
        );
    }

    #[tokio::test]
    async fn another_file_never_continues_the_video() {
        let right = Fake::new(Act::Send, file()).await;
        let wrong = Fake::new(LATER, Arc::new(vec![7; 150])).await;
        let (url, _) = addon(&right.url).await;
        let relay = Relay::with_servers(url, debrid(&[&right, &wrong])).unwrap();
        plays(&relay, 0).await;
        right.set(Act::Refuse(503));
        assert_eq!(get(&relay, 10).await.status(), 503);
        assert!(wrong.requests() > 1);
    }

    #[tokio::test]
    async fn a_download_that_stops_breaks_off_and_continues_elsewhere() {
        for ask_for_it in [false, true] {
            let first = Fake::new(Act::StopAt(60), file()).await;
            let second = Fake::new(LATER, file()).await;
            let (url, _) = addon(&first.url).await;
            let relay = Relay::with_servers(url, debrid(&[&first, &second])).unwrap();
            let mut reply = get(&relay, 0).await;
            let mut data = Vec::new();
            let started = Instant::now();
            let mut asked = false;
            while let Ok(Some(chunk)) = reply.chunk().await {
                data.extend_from_slice(&chunk);
                if ask_for_it && !asked && data.len() == 60 {
                    // The player waits for data. Do not wait for the timeout.
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    relay.switch_server();
                    asked = true;
                }
            }
            assert_eq!(data, file()[..60]);
            assert_eq!(started.elapsed() < super::super::STALL, ask_for_it);
            first.requests();
            plays(&relay, 60).await;
            assert_eq!(first.requests(), 0);
        }
    }

    #[tokio::test]
    async fn a_server_that_breaks_off_is_not_asked_for_the_rest() {
        let first = Fake::new(Act::CloseAfter(40), file()).await;
        let second = Fake::new(LATER, file()).await;
        let (url, _) = addon(&first.url).await;
        let relay = Relay::with_servers(url, debrid(&[&first, &second])).unwrap();
        assert!(get(&relay, 0).await.bytes().await.is_err());
        first.requests();
        plays(&relay, 40).await;
        assert_eq!(first.requests(), 0);
    }

    #[tokio::test]
    async fn the_server_in_the_link_plays_when_the_others_refuse() {
        // The others are known and lead the ranking.
        let (a, b) = (
            Fake::new(Act::Send, file()).await,
            Fake::new(Act::Send, file()).await,
        );
        let servers = debrid(&[&a, &b]);
        let (url, _) = addon(&a.url).await;
        plays(&Relay::with_servers(url, servers.clone()).unwrap(), 0).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        a.set(Act::Refuse(403));
        b.set(Act::Refuse(403));
        let own = Fake::new(Act::RefuseOnce(503), file()).await;
        let (url, asked) = addon(&own.url).await;
        plays(&Relay::with_servers(url, servers).unwrap(), 0).await;
        assert_eq!(lock(&asked).len(), 1);
        // The same without a ranking.
        own.set(Act::RefuseOnce(503));
        let (url, asked) = addon(&own.url).await;
        plays(&Relay::with_servers(url, debrid(&[&a, &b])).unwrap(), 0).await;
        assert_eq!(lock(&asked).len(), 1);
    }

    #[tokio::test]
    async fn silent_servers_do_not_block_a_healthy_one() {
        let mut fakes = Vec::new();
        for _ in 0..5 {
            fakes.push(Fake::new(Act::Send, file()).await);
        }
        let (url, _) = addon(&fakes[0].url).await;
        let relay = Relay::with_servers(url, debrid(&fakes.iter().collect::<Vec<_>>())).unwrap();
        plays(&relay, 0).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let healthy = relay_order(&relay, &fakes);
        for &index in &healthy[..4] {
            fakes[index].set(Act::Silence);
        }
        let started = Instant::now();
        plays(&relay, 10).await;
        assert!(started.elapsed() < SILENCE * 6, "{:?}", started.elapsed());
    }

    /// Positions in `fakes`, the best server first.
    fn relay_order(relay: &Relay, fakes: &[Fake]) -> Vec<usize> {
        let urls: Vec<_> = fakes.iter().map(|fake| fake.url.clone()).collect();
        let order = relay.debrid.ranking().order(urls.clone());
        let index = |url| urls.iter().position(|other| other == url).unwrap();
        order.iter().map(index).collect()
    }

    #[tokio::test]
    async fn a_reply_that_does_not_fit_is_refused() {
        for wrong in [
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nother",
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-5/200\r\nContent-Length: 5\r\nConnection: close\r\n\r\nother",
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 60-199/200\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n",
        ] {
            let (first, second) = (
                Fake::new(Act::Send, file()).await,
                Fake::new(LATER, file()).await,
            );
            let (url, _) = addon(&first.url).await;
            let relay = Relay::with_servers(url, debrid(&[&first, &second])).unwrap();
            plays(&relay, 0).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
            first.set(Act::Raw(wrong));
            first.requests();
            plays(&relay, 60).await;
            assert_eq!(first.requests(), 1, "{wrong}");
        }
    }

    #[tokio::test]
    async fn simultaneous_first_replies_agree_on_the_file() {
        for _ in 0..20 {
            let right = Fake::new(Act::Send, file()).await;
            let wrong = Fake::new(Act::Send, Arc::new(vec![7; 150])).await;
            let (url, _) = addon(&right.url).await;
            let relay = Relay::with_servers(url, debrid(&[&wrong])).unwrap();
            let size = async |from| {
                let reply = get(&relay, from).await;
                let range = reply.headers()["Content-Range"].to_str().unwrap();
                range.split('/').next_back().unwrap().to_owned()
            };
            let (one, two) = tokio::join!(size(0), size(5));
            assert_eq!(one, two);
        }
    }

    #[test]
    fn the_first_reply_decides_on_the_size() {
        let ask = Ask {
            link: server("a"),
            method: Method::GET,
            headers: HeaderMap::new(),
            size: Arc::default(),
        };
        let reply = |size: u64| {
            let reply = http::Response::builder()
                .status(206)
                .header("Content-Range", format!("bytes 0-9/{size}"))
                .body("0123456789")
                .unwrap();
            (reqwest::Response::from(reply), Some("0123456789".into()))
        };
        // Both replies arrived before either size was known.
        assert!(ask.accept(&reply(200)).is_ok());
        assert!(ask.accept(&reply(150)).is_err());
        assert!(ask.accept(&reply(200)).is_ok());
        // A server can also send the whole file without a range.
        let whole = |size: u64| {
            let reply = http::Response::builder()
                .header("Content-Length", size)
                .body("")
                .unwrap();
            (reqwest::Response::from(reply), Some("0123456789".into()))
        };
        assert!(ask.accept(&whole(150)).is_err());
        *lock(&ask.size) = None;
        assert!(ask.accept(&whole(200)).is_ok());
        assert_eq!(*lock(&ask.size), Some(200));
    }

    #[tokio::test]
    async fn an_add_on_that_leaves_real_debrid_must_have_the_same_file() {
        let server = Fake::new(Act::Send, file()).await;
        let addon = Fake::new(Act::Send, file()).await;
        let redirect = format!(
            "HTTP/1.1 307 Moved\r\nLocation: {}d/link/film.mkv\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            server.url
        );
        addon.set(Act::Raw(Box::leak(redirect.into_boxed_str())));
        let relay = Relay::with_servers(addon.url.join("play").unwrap(), debrid(&[])).unwrap();
        plays(&relay, 0).await;
        server.set(Act::Refuse(404));
        addon.set(Act::Raw("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 60-64/65\r\nContent-Length: 5\r\nConnection: close\r\n\r\nother"));
        assert_eq!(get(&relay, 60).await.status(), 502);
        // The same file from another host is fine.
        addon.set(Act::Send);
        plays(&relay, 60).await;
    }

    #[tokio::test]
    async fn an_error_page_is_not_a_playlist() {
        let page = Act::Raw(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 6\r\nConnection: close\r\n\r\n<html>",
        );
        let server = Fake::new(page, file()).await;
        // A playlist would send mpv to this link with its private headers.
        let url = server.url.join("d/link/film.mkv").unwrap();
        let relay = Relay::with_servers(url, debrid(&[])).unwrap();
        assert_eq!(get(&relay, 0).await.status(), 502);
        server.set(Act::Send);
        plays(&relay, 0).await;
    }

    #[tokio::test]
    async fn one_refusal_in_the_comparison_is_not_the_end() {
        let own = Fake::new(Act::Refuse(404), file()).await;
        let other = Fake::new(Act::RefuseOnce(503), file()).await;
        let (url, asked) = addon(&own.url).await;
        plays(&Relay::with_servers(url, debrid(&[&other])).unwrap(), 0).await;
        assert_eq!(lock(&asked).len(), 1);
        assert_eq!([&own, &other].map(Fake::requests), [1, 2]);
    }

    #[tokio::test]
    async fn a_direct_link_never_receives_private_headers() {
        let server = Fake::new(Act::Refuse(404), file()).await;
        let url = server.url.join("d/link/film.mkv").unwrap();
        let relay = Relay::with_servers(url, debrid(&[])).unwrap();
        assert_eq!(get(&relay, 0).await.status(), 404);
        let seen = lock(&server.seen).join("");
        assert!(!seen.is_empty() && !seen.contains("session") && !seen.contains("token"));
        server.set(Act::Send);
        plays(&relay, 0).await;
    }

    #[tokio::test]
    async fn an_abandoned_comparison_without_a_reply_is_repeated() {
        let (first, second) = (
            Fake::new(Act::Silence, file()).await,
            Fake::new(Act::Silence, file()).await,
        );
        let servers = debrid(&[&first, &second]);
        let (url, _) = addon(&first.url).await;
        let relay = Relay::with_servers(url.clone(), servers.clone()).unwrap();
        let abandoned = tokio::time::timeout(CHECK_LIMIT / 3, get(&relay, 0)).await;
        assert!(abandoned.is_err());
        drop(relay);
        tokio::time::sleep(CHECK_LIMIT).await;
        assert_eq!([&first, &second].map(Fake::requests), [1, 1]);
        first.set(LATER);
        second.set(Act::Send);
        plays(&Relay::with_servers(url, servers).unwrap(), 0).await;
        assert_eq!([&first, &second].map(Fake::requests), [1, 1]);
    }

    #[tokio::test]
    async fn a_switch_only_counts_during_a_download() {
        let (first, second) = (
            Fake::new(Act::Send, file()).await,
            Fake::new(LATER, file()).await,
        );
        let (url, _) = addon(&first.url).await;
        let relay = Relay::with_servers(url, debrid(&[&first, &second])).unwrap();
        plays(&relay, 0).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        for _ in 0..5 {
            relay.switch_server();
        }
        first.requests();
        plays(&relay, 10).await;
        assert_eq!(first.requests(), 1, "left a good server");
        first.set(Act::StopAt(60));
        let mut reply = get(&relay, 0).await;
        assert_eq!(reply.chunk().await.unwrap().unwrap().len(), 60);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = Instant::now();
        relay.switch_server();
        assert!(reply.chunk().await.is_err());
        assert!(
            started.elapsed() < super::super::STALL / 2,
            "calls without a download count"
        );
        first.requests();
        plays(&relay, 60).await;
        assert_eq!(first.requests(), 0);
    }

    /// mpv must repeat the request that breaks off, without an error.
    #[test]
    fn a_film_plays_on_when_its_server_stops() {
        for problem in [
            Act::StopAt(8 << 20),
            Act::CloseAfter(1 << 20),
            Act::EndAfter(1 << 20),
            Act::Shorten(1 << 20),
        ] {
            film_with(problem);
        }
    }

    fn film_with(problem: Act) {
        use rune_playback::{OpenOptions, Player, PlayerConfig};
        let film = tempfile::Builder::new().suffix(".mkv").tempfile().unwrap();
        let status = std::process::Command::new("ffmpeg")
            .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=320x240:rate=10:duration=20")
            .args(["-c:v", "rawvideo", "-pix_fmt", "yuv420p"])
            .arg(film.path())
            .status()
            .unwrap();
        assert!(status.success());
        let film = Arc::new(std::fs::read(film.path()).unwrap());
        let (relay, first, second) = crate::engine::IO.block_on(async {
            let first = Fake::new(problem, film.clone()).await;
            let second = Fake::new(LATER, film).await;
            let (url, _) = addon(&first.url).await;
            let relay = Relay::with_servers(url, debrid(&[&first, &second])).unwrap();
            (relay, first, second)
        });
        let player = Player::new(PlayerConfig {
            audio_output: Some("null".into()),
            ..Default::default()
        })
        .unwrap();
        let options = OpenOptions {
            paused: true,
            ..Default::default()
        };
        player.open(&relay.url, &options).unwrap();
        let limit = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let state = player.state();
            assert_eq!(state.error, None);
            if state.buffered_until.is_some_and(|end| end > 19.5) {
                break;
            }
            assert!(std::time::Instant::now() < limit, "{state:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        // It must not get the same request again and again.
        assert!((1..4).contains(&first.requests()));
        assert!(second.requests() > 0);
        player.shutdown();
    }
}

//! A temporary byte-range server for a single file or stream. It serves a Cast
//! receiver on the network or the player in this process. It only accepts that
//! IP. The route never contains a filesystem path or upstream credentials, and
//! input cannot change the source.
//!
//! It repeats a request that failed for a temporary reason. mpv never does:
//! it reports a failed first request as a broken video, and a later one as the
//! end of the file.
use data_encoding::HEXLOWER;
use futures::{StreamExt, TryStreamExt, stream, stream::FuturesUnordered};
use http::{
    Method, Request, Response, StatusCode,
    header::{self, HeaderMap, HeaderValue},
};
use http_body_util::{BodyExt, Empty, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    body::{Bytes, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    convert::Infallible,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    task::{JoinHandle, JoinSet},
    time::Instant,
};
use tower_http::services::ServeFile;
use tower_service::Service;
use url::Url;

type Body = UnsyncBoxBody<Bytes, io::Error>;

/// Waits between the attempts of one request.
const DELAYS: [Duration; 6] = if cfg!(test) {
    [Duration::from_millis(1); 6]
} else {
    [
        Duration::from_millis(200),
        Duration::from_millis(400),
        Duration::from_millis(800),
        Duration::from_millis(1500),
        Duration::from_secs(3),
        Duration::from_secs(5),
    ]
};
/// A server can need long for its first reply. Try again beside a silent
/// request instead of giving it up.
const SILENCE: Duration = if cfg!(test) {
    Duration::from_millis(400)
} else {
    Duration::from_secs(12)
};
/// mpv gives up on a reply after a minute.
const PATIENCE: Duration = if cfg!(test) {
    Duration::from_secs(4)
} else {
    Duration::from_secs(55)
};

pub(crate) enum Source {
    File(PathBuf),
    /// For a receiver: send only these headers and never follow a redirect.
    Stream(Url, HeaderMap),
    /// For mpv: forward its headers and redirects as if it had connected itself.
    Player(Url),
}

/// Why a request of the player failed for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    /// None if there was no reply at all.
    pub status: Option<StatusCode>,
    pub real_debrid: bool,
}

/// What the relay learned about the player's requests.
#[derive(Default)]
struct Session {
    failure: Mutex<Option<Failure>>,
    /// Video data that arrived from the server.
    received: AtomicU64,
    real_debrid: AtomicBool,
    /// mpv loads a playlist and its segments without the relay.
    bypassed: AtomicBool,
}

impl Session {
    fn failure(&self) -> std::sync::MutexGuard<'_, Option<Failure>> {
        self.failure.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct Relay {
    pub url: String,
    session: Arc<Session>,
    task: JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    pub async fn start(receiver: SocketAddr, source: Source) -> io::Result<Self> {
        let socket = UdpSocket::bind(if receiver.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })
        .await?;
        socket.connect(receiver).await?;
        Self::listen(socket.local_addr()?.ip(), receiver.ip(), source)
    }

    /// Serves mpv in this process. Call it inside the runtime.
    pub fn for_player(url: Url) -> io::Result<Self> {
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
        Self::listen(loopback, loopback, Source::Player(url))
    }

    /// mpv can still read other parts of the file after the failure that ended
    /// playback, so a later success does not clear it.
    pub fn failure(&self) -> Option<Failure> {
        *self.session.failure()
    }

    pub fn forget_failure(&self) {
        *self.session.failure() = None;
    }

    /// Bytes received so far. None if the video does not pass through here.
    pub fn received(&self) -> Option<u64> {
        (!self.session.bypassed.load(Relaxed)).then(|| self.session.received.load(Relaxed))
    }

    pub fn real_debrid(&self) -> bool {
        self.session.real_debrid.load(Relaxed)
    }

    fn listen(address: IpAddr, client: IpAddr, source: Source) -> io::Result<Self> {
        let listener = std::net::TcpListener::bind(SocketAddr::new(address, 0))?;
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        let mut token = [0; 24];
        getrandom::fill(&mut token).map_err(|_| io::Error::other("session unavailable"))?;
        let path = format!("/{}", HEXLOWER.encode(&token));
        let url = format!("http://{}{path}", listener.local_addr()?);
        let session = Arc::<Session>::default();
        let service = Arc::new(ServiceState {
            path,
            source,
            session: session.clone(),
        });
        let task = tokio::spawn(serve(listener, client, service));
        Ok(Self { url, session, task })
    }
}

fn client(redirects: reqwest::redirect::Policy) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(PATIENCE)
        .redirect(redirects)
        // An add-on's link can contain credentials.
        .referer(false)
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .build()
        .expect("create media relay client")
}

static RECEIVER: LazyLock<reqwest::Client> =
    LazyLock::new(|| client(reqwest::redirect::Policy::none()));
static PLAYER: LazyLock<reqwest::Client> =
    LazyLock::new(|| client(reqwest::redirect::Policy::limited(16)));

struct ServiceState {
    path: String,
    source: Source,
    session: Arc<Session>,
}

async fn serve(listener: TcpListener, receiver: IpAddr, service: Arc<ServiceState>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            Some(_)=connections.join_next(),if !connections.is_empty()=>{},
            accepted=listener.accept()=>{
                let Ok((socket,addr))=accepted else{break};
                if addr.ip()!=receiver || connections.len()>=12 {continue;}
                let service=service.clone();
                connections.spawn(async move{
                    let handler=service_fn(move |req|serve_request(service.clone(),req));
                    let _=http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(8))
                        .serve_connection(TokioIo::new(socket),handler).await;
                });
            }
        }
    }
}

fn empty(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Empty::new().map_err(|never| match never {}).boxed_unsync());
    *response.status_mut() = status;
    response
}

async fn serve_request(
    service: Arc<ServiceState>,
    req: Request<Incoming>,
) -> Result<Response<Body>, Infallible> {
    if req.uri().path() != service.path {
        return Ok(empty(StatusCode::NOT_FOUND));
    }
    let mut response = match *req.method() {
        Method::OPTIONS => empty(StatusCode::NO_CONTENT),
        Method::GET | Method::HEAD => match &service.source {
            Source::File(path) => {
                let Ok(response) = ServeFile::new(path).call(req).await;
                response.map(BodyExt::boxed_unsync)
            }
            Source::Stream(url, headers) => {
                let mut headers = headers.clone();
                if let Some(range) = req.headers().get(header::RANGE) {
                    headers.insert(header::RANGE, range.clone());
                }
                match fetch(&RECEIVER, req.method(), url, &headers).await {
                    Ok(reply) => forward(reply, None, &service.session),
                    Err(failure) => failure.response(),
                }
            }
            Source::Player(url) => {
                let mut headers = req.headers().clone();
                for name in [header::HOST, header::CONNECTION, header::ACCEPT_ENCODING] {
                    headers.remove(name);
                }
                let reply = fetch(&PLAYER, req.method(), url, &headers).await;
                match reply {
                    Ok(reply) => forward(reply, Some(url), &service.session),
                    Err(failure) => {
                        *service.session.failure() = Some(failure);
                        failure.response()
                    }
                }
            }
        },
        _ => empty(StatusCode::METHOD_NOT_ALLOWED),
    };
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, HEAD, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Range, Content-Type"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

impl Failure {
    fn response(self) -> Response<Body> {
        empty(self.status.unwrap_or(StatusCode::BAD_GATEWAY))
    }

    /// Real-Debrid's download servers answer valid requests with 400 or 503
    /// now and then. The same request usually works a moment later. Other
    /// servers use 400 for a request that will never work.
    fn temporary(self) -> bool {
        match self.status {
            None => true,
            Some(StatusCode::BAD_REQUEST) => self.real_debrid,
            Some(status) => {
                status.is_server_error()
                    || matches!(
                        status,
                        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                    )
            }
        }
    }
}

fn real_debrid(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| host == "real-debrid.com" || host.ends_with(".real-debrid.com"))
}

/// A successful reply and the start of its body.
type Reply = (reqwest::Response, Option<Bytes>);

async fn attempt(
    request: reqwest::RequestBuilder,
    url: &Url,
    delay: Duration,
) -> Result<Reply, Failure> {
    tokio::time::sleep(delay).await;
    let no_reply = |error: reqwest::Error| Failure {
        status: None,
        real_debrid: real_debrid(error.url().unwrap_or(url)),
    };
    let mut reply = request.send().await.map_err(no_reply)?;
    if !reply.status().is_success() {
        return Err(Failure {
            status: Some(reply.status()),
            real_debrid: real_debrid(reply.url()),
        });
    }
    // A server can also fall silent after the headers.
    let first = reply.chunk().await.map_err(no_reply)?;
    Ok((reply, first))
}

/// Every attempt starts at the add-on's link, which can choose another server.
async fn fetch(
    client: &reqwest::Client,
    method: &Method,
    url: &Url,
    headers: &HeaderMap,
) -> Result<Reply, Failure> {
    let start = |delay| {
        let request = client
            .request(method.clone(), url.clone())
            .headers(headers.clone());
        attempt(request, url, delay)
    };
    let deadline = Instant::now() + PATIENCE;
    let mut last = Failure {
        status: None,
        real_debrid: real_debrid(url),
    };
    let mut delays = DELAYS.into_iter();
    let mut attempts = FuturesUnordered::from_iter([start(Duration::ZERO)]);
    loop {
        tokio::select! {
            Some(result) = attempts.next() => match result {
                Ok(reply) => return Ok(reply),
                Err(failure) => {
                    if last.temporary() {
                        last = failure;
                    }
                    // A slow earlier request can still succeed after a
                    // permanent failure, but another one will not.
                    if last.temporary() && let Some(delay) = delays.next() {
                        attempts.push(start(delay));
                    } else if attempts.is_empty() {
                        return Err(last);
                    }
                }
            },
            () = tokio::time::sleep(SILENCE), if last.temporary() && attempts.len() < 3 => {
                if delays.next().is_some() {
                    attempts.push(start(Duration::ZERO));
                }
            }
            () = tokio::time::sleep_until(deadline) => return Err(last),
        }
    }
}

/// A playlist is text. mpv resolves its entries against the address it came
/// from and must load it from the original server.
fn playlist(start: &[u8]) -> bool {
    let text = start.strip_prefix(b"\xef\xbb\xbf").unwrap_or(start);
    matches!(text.trim_ascii_start().first(), Some(b'#' | b'<' | b'['))
}

/// Sends mpv to the original address through a playlist with one entry. The
/// player applies its headers and position to each entry. After a redirect to
/// another host mpv would leave out cookies and credentials.
fn direct(original: &Url) -> Response<Body> {
    let list = format!("#EXTM3U\n#EXTINF:-1,Video\n{original}\n");
    let mut response = Response::new(
        Full::from(list)
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("audio/x-mpegurl"),
    );
    response
}

fn forward(
    (reply, first): Reply,
    original: Option<&Url>,
    session: &Arc<Session>,
) -> Response<Body> {
    let mut response = Response::builder().status(reply.status());
    for (name, value) in reply.headers() {
        if [
            header::ACCEPT_RANGES,
            header::CONTENT_RANGE,
            header::CONTENT_LENGTH,
            header::CONTENT_TYPE,
        ]
        .contains(name)
            || name.as_str().starts_with("icy-")
        {
            response = response.header(name, value);
        }
    }
    let from_start = reply
        .headers()
        .get(header::CONTENT_RANGE)
        .is_none_or(|range| range.as_bytes().starts_with(b"bytes 0-"));
    if let Some(original) = original
        && from_start
        && first.as_deref().is_some_and(playlist)
    {
        session.bypassed.store(true, Relaxed);
        return direct(original);
    }
    session.real_debrid.store(real_debrid(reply.url()), Relaxed);
    let session = session.clone();
    let body = stream::iter(first.map(Ok))
        .chain(reply.bytes_stream())
        .inspect_ok(move |data| {
            session.received.fetch_add(data.len() as u64, Relaxed);
        })
        .map_ok(Frame::data)
        .map_err(|_| io::Error::other("media read failed"));
    response
        .body(BodyExt::boxed_unsync(StreamBody::new(body)))
        .unwrap_or_else(|_| empty(StatusCode::BAD_GATEWAY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn relay_is_scoped_to_one_source_and_stops_with_the_session() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"0123456789").unwrap();
        let receiver = "127.0.0.1:8009".parse().unwrap();
        let relay = Relay::start(receiver, Source::File(file.path().into()))
            .await
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let reply = client
            .get(&relay.url)
            .header("Range", "bytes=2-5")
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 206);
        assert_eq!(reply.bytes().await.unwrap(), b"2345"[..]);
        let wrong = format!("{}/other.mp4", relay.url);
        assert_eq!(client.get(wrong).send().await.unwrap().status(), 404);
        assert_eq!(client.post(&relay.url).send().await.unwrap().status(), 405);
        let remote = Relay::start(
            receiver,
            Source::Stream(relay.url.parse().unwrap(), HeaderMap::new()),
        )
        .await
        .unwrap();
        let reply = client
            .get(&remote.url)
            .header("Range", "bytes=5-")
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 206);
        assert_eq!(reply.headers()["Content-Range"], "bytes 5-9/10");
        assert_eq!(reply.bytes().await.unwrap(), b"56789"[..]);
        let url = remote.url.clone();
        drop(remote);
        tokio::task::yield_now().await;
        assert!(client.get(url).send().await.is_err());
    }

    /// Replies to each connection in turn. Records the request heads.
    async fn upstream(replies: Vec<&'static str>) -> (Url, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/video?key=1", listener.local_addr().unwrap());
        let seen = Arc::<Mutex<Vec<String>>>::default();
        let log = seen.clone();
        tokio::spawn(async move {
            for reply in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut head = vec![0; 4096];
                let n = socket.read(&mut head).await.unwrap();
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&head[..n]).to_lowercase());
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (url.parse().unwrap(), seen)
    }

    const BUSY: &str =
        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nOops";
    const BAD: &str = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const MISSING: &str =
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const VIDEO: &str = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-7/8\r\nAccept-Ranges: bytes\r\nContent-Length: 4\r\nConnection: close\r\n\r\nDATA";

    async fn play(url: &Url) -> (reqwest::Response, Relay) {
        let relay = Relay::for_player(url.clone()).unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let reply = client
            .get(&relay.url)
            .header("Range", "bytes=4-")
            .header("X-Private", "token")
            .send()
            .await
            .unwrap();
        (reply, relay)
    }

    #[tokio::test]
    async fn a_temporary_failure_is_repeated_with_the_same_request() {
        // An empty reply closes the connection without a status.
        let (url, seen) = upstream(vec![BUSY, "", BUSY, VIDEO]).await;
        let (reply, relay) = play(&url).await;
        assert_eq!(reply.status(), 206);
        assert_eq!(reply.headers()["Content-Range"], "bytes 4-7/8");
        assert_eq!(reply.bytes().await.unwrap(), b"DATA"[..]);
        assert_eq!(relay.failure(), None);
        // Only the video counts, not the replies that failed.
        assert_eq!(relay.received(), Some(4));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4);
        for head in seen.iter() {
            assert!(head.starts_with("get /video?key=1 "), "{head}");
            assert!(head.contains("range: bytes=4-"), "{head}");
            assert!(head.contains("x-private: token"), "{head}");
        }
    }

    #[tokio::test]
    async fn a_permanent_failure_is_reported_at_once() {
        for (reply, status) in [(MISSING, 404), (BAD, 400)] {
            let (url, seen) = upstream(vec![reply, VIDEO]).await;
            let (reply, relay) = play(&url).await;
            assert_eq!(reply.status(), status);
            assert_eq!(seen.lock().unwrap().len(), 1);
            let failure = relay.failure().unwrap();
            assert_eq!(failure.status, Some(reply.status()));
            assert!(!failure.real_debrid);
        }
    }

    #[tokio::test]
    async fn a_server_that_keeps_failing_is_given_up() {
        let (url, seen) = upstream(vec![BUSY; DELAYS.len() + 5]).await;
        let (reply, relay) = play(&url).await;
        assert_eq!(reply.status(), 503);
        assert_eq!(seen.lock().unwrap().len(), DELAYS.len() + 1);
        assert_eq!(
            relay.failure().unwrap().status,
            Some(StatusCode::SERVICE_UNAVAILABLE)
        );
    }

    #[test]
    fn only_real_debrid_sends_a_temporary_400() {
        for (url, expected) in [
            ("https://sgpo1-4.download.real-debrid.com/d/X/a.mkv", true),
            ("https://real-debrid.com/d/X", true),
            ("https://real-debrid.com.example/a.mkv", false),
            ("https://notreal-debrid.com/a.mkv", false),
        ] {
            let failure = |status| Failure {
                status: Some(status),
                real_debrid: real_debrid(&url.parse().unwrap()),
            };
            assert_eq!(failure(StatusCode::BAD_REQUEST).temporary(), expected);
            assert!(failure(StatusCode::SERVICE_UNAVAILABLE).temporary());
            assert!(!failure(StatusCode::NOT_FOUND).temporary());
        }
    }

    #[tokio::test]
    async fn a_later_success_keeps_the_reason_for_the_failure() {
        let (url, _) = upstream(vec![MISSING, VIDEO]).await;
        let (_, relay) = play(&url).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(client.get(&relay.url).send().await.unwrap().status(), 206);
        assert_eq!(relay.failure().unwrap().status, Some(StatusCode::NOT_FOUND));
        relay.forget_failure();
        assert_eq!(relay.failure(), None);
    }

    /// Sends `first` and falls silent, but still accepts other requests.
    /// They get `others`. After `delay` the first request gets `late`.
    async fn slow(
        first: &'static str,
        others: &'static str,
        delay: Duration,
        late: &'static str,
    ) -> (Url, Arc<Mutex<usize>>) {
        use tokio::io::AsyncWriteExt;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/video", listener.local_addr().unwrap());
        let seen = Arc::<Mutex<usize>>::default();
        let count = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let number = {
                    let mut count = count.lock().unwrap();
                    *count += 1;
                    *count
                };
                tokio::spawn(async move {
                    let reply = if number == 1 { first } else { others };
                    let _ = socket.write_all(reply.as_bytes()).await;
                    if number == 1 || others.is_empty() {
                        tokio::time::sleep(delay).await;
                        let _ = socket.write_all(late.as_bytes()).await;
                    }
                });
            }
        });
        (url.parse().unwrap(), seen)
    }

    const LONG: Duration = Duration::from_secs(30);

    #[tokio::test]
    async fn a_silent_server_gets_another_request() {
        // Silence can start before the headers or before the video.
        let (headers, _) = VIDEO.split_at(VIDEO.len() - "DATA".len());
        for first in ["", headers] {
            let (url, seen) = slow(first, VIDEO, LONG, "").await;
            let (reply, _relay) = play(&url).await;
            assert_eq!(reply.status(), 206);
            assert_eq!(reply.bytes().await.unwrap(), b"DATA"[..]);
            assert_eq!(*seen.lock().unwrap(), 2);
        }
        // A server that never replies is given up, without a flood of requests.
        let (url, seen) = slow("", "", LONG, "").await;
        let (reply, relay) = play(&url).await;
        assert_eq!(reply.status(), 502);
        assert_eq!(relay.failure().unwrap().status, None);
        assert_eq!(*seen.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn a_slow_request_survives_a_refused_second_one() {
        let (url, seen) = slow("", MISSING, SILENCE * 3, VIDEO).await;
        let (reply, relay) = play(&url).await;
        assert_eq!(reply.status(), 206);
        assert_eq!(relay.failure(), None);
        assert_eq!(*seen.lock().unwrap(), 2, "repeated a permanent failure");
        // Without a video the permanent failure is the one to report.
        let (url, _) = slow("", MISSING, SILENCE * 3, BUSY).await;
        assert_eq!(play(&url).await.0.status(), 404);
    }

    #[tokio::test]
    async fn a_redirect_does_not_reveal_the_add_on_link() {
        let (server, seen) = upstream(vec![VIDEO, VIDEO]).await;
        let redirect: &'static str = Box::leak(
            format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {server}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .into_boxed_str(),
        );
        let (addon, _) = upstream(vec![redirect, redirect]).await;
        let (reply, relay) = play(&addon).await;
        assert_eq!(reply.status(), 206);
        // A stream can require its own Referer. That one must arrive.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = client
            .get(&relay.url)
            .header("Referer", "https://site.example/");
        assert_eq!(request.send().await.unwrap().status(), 206);
        let seen = seen.lock().unwrap();
        assert!(!seen[0].contains("referer"), "{}", seen[0]);
        assert!(seen[1].contains("referer: https://site.example/"));
    }

    /// Plays HLS without an extension from a server that wants a cookie for
    /// the playlist and for each segment.
    #[test]
    fn a_protected_playlist_plays_from_its_own_server() {
        use rune_playback::{OpenOptions, Player, PlayerConfig};
        use std::io::{BufRead, BufReader, Write};
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=320x240:rate=25:duration=3")
            .args(["-c:v", "mpeg2video", "-g", "25", "-f", "hls"])
            .args([
                "-hls_time",
                "1",
                "-hls_list_size",
                "0",
                "-hls_playlist_type",
                "vod",
            ])
            .arg(dir.path().join("list.m3u8"))
            .status()
            .unwrap();
        assert!(status.success());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/show/watch", listener.local_addr().unwrap());
        let root = dir.path().to_owned();
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                let allowed = lines
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .any(|line| line.eq_ignore_ascii_case("cookie: session=1"));
                let name = request.split([' ', '/']).nth(3).unwrap();
                let name = if name == "watch" { "list.m3u8" } else { name };
                let (status, body) = match std::fs::read(root.join(name)) {
                    Ok(body) if allowed => ("200 OK", body),
                    _ => ("403 Forbidden", Vec::new()),
                };
                let length = body.len();
                let kind = if name == "list.m3u8" {
                    "application/vnd.apple.mpegurl"
                } else {
                    "video/mp2t"
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(&body);
            }
        });
        let relay = {
            let _runtime = crate::engine::IO.enter();
            Relay::for_player(url.parse().unwrap()).unwrap()
        };
        let player = Player::new(PlayerConfig {
            audio_output: Some("null".into()),
            ..Default::default()
        })
        .unwrap();
        player
            .open(
                &relay.url,
                &OpenOptions {
                    headers: vec![("Cookie".into(), "session=1".into())],
                    start_position: Some(1.5),
                    paused: true,
                },
            )
            .unwrap();
        let limit = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let state = player.state();
            assert_eq!(state.error, None);
            if player.latest_frame().is_some()
                && state.position.is_some_and(|p| (p - 1.5).abs() < 0.2)
            {
                break;
            }
            assert!(std::time::Instant::now() < limit, "{state:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(relay.received(), None, "the relay cannot see this traffic");
        player.shutdown();
    }
}

//! A temporary byte-range server for a single file or stream. It serves a Cast
//! receiver on the network or the player in this process. It only accepts that
//! IP. The route never contains a filesystem path or upstream credentials, and
//! input cannot change the source.
//!
//! It repeats a request that failed for a temporary reason. mpv never does:
//! it reports a failed first request as a broken video, and a later one as the
//! end of the file.
mod debrid;
#[cfg(test)]
mod fake;
mod opening;

use data_encoding::HEXLOWER;
use futures::{Stream, StreamExt, stream, stream::FuturesUnordered};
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
    collections::VecDeque,
    convert::Infallible,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::Notify,
    task::{JoinHandle, JoinSet},
    time::Instant,
};
use tower_http::services::ServeFile;
use tower_service::Service;
use url::Url;

use debrid::{Ask, Debrid};
use opening::{Kept, Parked, Tail};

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

/// Real-Debrid has other servers with the same file. Leave one that stops
/// sending in the middle.
const STALL: Duration = if cfg!(test) {
    Duration::from_millis(400)
} else {
    Duration::from_secs(6)
};
/// Changing the server does not help on a slow connection.
const MAX_SWITCHES: u32 = 3;

pub(crate) enum Source {
    File(PathBuf),
    /// For a receiver: send only these headers and never follow a redirect.
    Stream(Url, HeaderMap),
    /// For mpv: forward its headers and redirects as if it had connected itself.
    /// The size of the file is a hint.
    Player(Url, Option<u64>),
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
    /// Where an add-on's link leads on Real-Debrid, and the size of the file.
    link: Mutex<Option<Url>>,
    size: Arc<Mutex<Option<u64>>>,
    /// Downloads from Real-Debrid that run now.
    downloads: AtomicU32,
    switch: Notify,
    switches: AtomicU32,
    /// The end of the file, once it is requested.
    tail: Mutex<Option<Tail>>,
    /// A download from the start that mpv left, with a number.
    parked: Mutex<(u64, Option<Parked>)>,
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Relay {
    pub url: String,
    session: Arc<Session>,
    #[cfg(test)]
    debrid: Arc<Debrid>,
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
        let debrid = debrid::SHARED.clone();
        Self::listen(socket.local_addr()?.ip(), receiver.ip(), source, debrid)
    }

    /// Serves mpv in this process. Call it inside the runtime. `size` is what
    /// the add-on says about the file.
    pub fn for_player(url: Url, size: Option<u64>) -> io::Result<Self> {
        Self::with_servers(url, size, debrid::SHARED.clone())
    }

    fn with_servers(url: Url, size: Option<u64>, debrid: Arc<Debrid>) -> io::Result<Self> {
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
        Self::listen(loopback, loopback, Source::Player(url, size), debrid)
    }

    /// The video arrives too slowly. Continue from another Real-Debrid server.
    /// mpv repeats a request that breaks off, from the next missing byte.
    pub fn switch_server(&self) {
        let session = &self.session;
        if session.downloads.load(Relaxed) > 0
            && session.switches.fetch_add(1, Relaxed) < MAX_SWITCHES
        {
            session.switch.notify_waiters();
        }
    }

    /// mpv can still read other parts of the file after the failure that ended
    /// playback, so a later success does not clear it.
    pub fn failure(&self) -> Option<Failure> {
        *lock(&self.session.failure)
    }

    pub fn forget_failure(&self) {
        *lock(&self.session.failure) = None;
    }

    /// Bytes received so far. None if the video does not pass through here.
    pub fn received(&self) -> Option<u64> {
        (!self.session.bypassed.load(Relaxed)).then(|| self.session.received.load(Relaxed))
    }

    pub fn real_debrid(&self) -> bool {
        self.session.real_debrid.load(Relaxed)
    }

    fn listen(
        address: IpAddr,
        client: IpAddr,
        source: Source,
        debrid: Arc<Debrid>,
    ) -> io::Result<Self> {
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
            debrid: debrid.clone(),
        });
        let task = tokio::spawn(serve(listener, client, service));
        Ok(Self {
            url,
            session,
            #[cfg(test)]
            debrid,
            task,
        })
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
    debrid: Arc<Debrid>,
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
                let deadline = Instant::now() + PATIENCE;
                match fetch(&RECEIVER, req.method(), url, &headers, |_| false, deadline).await {
                    Ok(reply) => service.forward(reply, None, None),
                    Err(failure) => failure.response(),
                }
            }
            Source::Player(url, size) => {
                let mut headers = req.headers().clone();
                for name in [header::HOST, header::CONNECTION, header::ACCEPT_ENCODING] {
                    headers.remove(name);
                }
                if let Some(response) = service.from_memory(req.method(), &headers).await {
                    response
                } else {
                    match service.play(url, *size, req.method(), &headers).await {
                        Ok((reply, server)) => service.forward(reply, Some(url), server),
                        Err(failure) => {
                            *lock(&service.session.failure) = Some(failure);
                            failure.response()
                        }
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
    /// A Real-Debrid server without a usable reply.
    const NO_REPLY: Self = Self {
        status: None,
        real_debrid: true,
    };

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

/// The part of the file that a reply promises.
struct Extent {
    start: u64,
    length: Option<u64>,
    /// The size of the whole file.
    size: Option<u64>,
    /// Whether the headers agree on the length.
    consistent: bool,
}

impl Extent {
    /// None if the range is not readable.
    fn of(reply: &reqwest::Response) -> Option<Self> {
        // reqwest's own value shrinks while the body is read.
        let text = |name| reply.headers().get(name)?.to_str().ok();
        let sent = text(header::CONTENT_LENGTH).and_then(|length| length.parse().ok());
        let Some(range) = text(header::CONTENT_RANGE) else {
            return Some(Self {
                start: 0,
                length: sent,
                size: sent,
                consistent: true,
            });
        };
        let (range, size) = range.strip_prefix("bytes ")?.split_once('/')?;
        let (start, end) = range.split_once('-')?;
        let start = start.parse().ok()?;
        let length = (end.parse::<u64>().ok()? + 1).checked_sub(start)?;
        Some(Self {
            start,
            length: Some(length),
            size: size.parse().ok(),
            consistent: sent.is_none_or(|sent| sent == length),
        })
    }
}

/// Where a redirect that the client did not follow leads.
fn location(reply: &reqwest::Response) -> Option<Url> {
    if !reply.status().is_redirection() {
        return None;
    }
    let target = reply.headers().get(header::LOCATION)?.to_str().ok()?;
    reply.url().join(target).ok()
}

/// A redirect to an address that `stop` selects is a successful reply.
async fn attempt(
    request: reqwest::RequestBuilder,
    url: &Url,
    stop: fn(&Url) -> bool,
) -> Result<Reply, Failure> {
    let no_reply = |error: reqwest::Error| Failure {
        status: None,
        real_debrid: real_debrid(error.url().unwrap_or(url)),
    };
    let mut reply = request.send().await.map_err(no_reply)?;
    if location(&reply).is_some_and(|target| stop(&target)) {
        return Ok((reply, None));
    }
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
    stop: fn(&Url) -> bool,
    deadline: Instant,
) -> Result<Reply, Failure> {
    let start = |delay| {
        let request = client
            .request(method.clone(), url.clone())
            .headers(headers.clone());
        async move {
            tokio::time::sleep(delay).await;
            attempt(request, url, stop).await
        }
    };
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

/// The body of a reply on its way to the player.
struct Download {
    reply: Option<reqwest::Response>,
    /// Data that is here already.
    ready: VecDeque<Bytes>,
    service: Arc<ServiceState>,
    /// The Real-Debrid server. Another one can continue this download.
    server: Option<Url>,
    /// What the server still has to send, if it told so.
    missing: Option<u64>,
    /// All data so far, for a download that began at the start of the file.
    kept: Option<Kept>,
}

impl Download {
    fn new((reply, first): Reply, service: Arc<ServiceState>, server: Option<Url>) -> Self {
        let extent = Extent::of(&reply).filter(|_| server.is_some());
        let mut download = Self {
            missing: extent.as_ref().and_then(|extent| extent.length),
            kept: extent
                .filter(|extent| {
                    extent.start == 0 && extent.size.is_some() && extent.length == extent.size
                })
                .map(|_| Kept::default()),
            reply: Some(reply),
            ready: VecDeque::new(),
            service,
            server,
        };
        download.begin();
        if let Some(first) = first {
            download.arrived(&first);
            download.ready.push_back(first);
        }
        download
    }

    /// Continues where mpv left the start of the file.
    fn resume(parked: Parked, ready: VecDeque<Bytes>, service: Arc<ServiceState>) -> Self {
        let download = Self {
            reply: Some(parked.reply),
            ready,
            service,
            server: Some(parked.server),
            missing: parked.missing,
            kept: Some(parked.kept),
        };
        download.begin();
        download
    }

    fn begin(&self) {
        if self.server.is_some() {
            self.service.session.downloads.fetch_add(1, Relaxed);
        }
    }

    fn arrived(&mut self, data: &Bytes) {
        let session = &self.service.session;
        session.received.fetch_add(data.len() as u64, Relaxed);
        if let Some(missing) = &mut self.missing {
            *missing = missing.saturating_sub(data.len() as u64);
        }
        self.kept.take_if(|kept| !kept.push(data));
    }

    async fn next(mut self) -> Option<(io::Result<Frame<Bytes>>, Self)> {
        if let Some(data) = self.ready.pop_front() {
            return Some((Ok(Frame::data(data)), self));
        }
        let replaceable = self.server.is_some();
        let data = tokio::select! {
            data = self.reply.as_mut()?.chunk() => data.map_err(|_| "media read failed"),
            () = tokio::time::sleep(STALL), if replaceable => Err("the server stopped sending"),
            () = self.service.session.switch.notified(), if replaceable => {
                Err("the server is too slow")
            }
        };
        // A body without a length can end early and still look complete.
        let data = match data {
            Ok(None) if self.missing.is_some_and(|bytes| bytes > 0) => {
                Err("the video is incomplete")
            }
            data => data,
        };
        match data {
            Ok(Some(data)) => {
                self.arrived(&data);
                Some((Ok(Frame::data(data)), self))
            }
            Ok(None) => {
                self.kept = None;
                None
            }
            Err(problem) => {
                self.kept = None;
                // mpv asks for the rest. That request must find another server.
                if let Some(server) = &self.server {
                    self.service.debrid.demote(server);
                }
                // hyper drops what it has not written yet when a body fails.
                // Let it send the start of the reply, or mpv gives up on the
                // video.
                tokio::task::yield_now().await;
                Some((Err(io::Error::other(problem)), self))
            }
        }
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        let Some(server) = self.server.take() else {
            return;
        };
        let session = &self.service.session;
        session.downloads.fetch_sub(1, Relaxed);
        if self.missing.is_some_and(|bytes| bytes > 0)
            && let (Some(kept), Some(reply)) = (self.kept.take(), self.reply.take())
        {
            let parked = Parked {
                kept,
                reply,
                server,
                missing: self.missing,
            };
            parked.store(session);
        }
    }
}

fn body(data: impl Stream<Item = io::Result<Frame<Bytes>>> + Send + 'static) -> Body {
    BodyExt::boxed_unsync(StreamBody::new(data))
}

impl ServiceState {
    /// Parts of the file that are here already or on their way.
    async fn from_memory(
        self: &Arc<Self>,
        method: &Method,
        headers: &HeaderMap,
    ) -> Option<Response<Body>> {
        let range = headers.get(header::RANGE)?.to_str().ok()?;
        let from = range.strip_prefix("bytes=")?.strip_suffix('-')?;
        let from: u64 = from.parse().ok()?;
        let size = (*lock(&self.session.size))?;
        if *method != Method::GET || from >= size {
            return None;
        }
        let link = lock(&self.session.link).clone();
        let best = link.map(|link| self.debrid.best(&link));
        let parked = best.and_then(|best| Parked::take(&self.session, &best, from));
        let data = if let Some((parked, ready)) = parked {
            let download = Download::resume(parked, ready, self.clone());
            body(stream::unfold(download, Download::next))
        } else {
            let tail = lock(&self.session.tail).as_ref()?.read(from, size)?;
            body(stream::iter(tail.await?).map(|data| Ok(Frame::data(data))))
        };
        Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_RANGE,
                format!("bytes {from}-{}/{size}", size - 1),
            )
            .header(header::CONTENT_LENGTH, size - from)
            .body(data)
            .ok()
    }

    /// Finds the file on Real-Debrid once. Later requests go to its servers
    /// without asking the add-on again.
    async fn play(
        &self,
        url: &Url,
        size: Option<u64>,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<(Reply, Option<Url>), Failure> {
        let (session, debrid) = (&self.session, &self.debrid);
        let deadline = Instant::now() + PATIENCE;
        // The servers need no cookies or other headers of the add-on.
        let mut plain = HeaderMap::new();
        for name in [header::RANGE, header::USER_AGENT, header::ACCEPT] {
            if let Some(value) = headers.get(&name) {
                plain.insert(name, value.clone());
            }
        }
        let ask = |link| Ask {
            link,
            method: method.clone(),
            headers: plain.clone(),
            size: session.size.clone(),
        };
        let known = lock(&session.link).clone();
        let mut link = known.or_else(|| (debrid.owns)(url).then(|| url.clone()));
        loop {
            let resolved = link.is_none();
            let file = if let Some(link) = link.take() {
                link
            } else {
                let reply = fetch(
                    &debrid.resolver,
                    method,
                    url,
                    headers,
                    debrid.owns,
                    deadline,
                )
                .await?;
                let Some(link) = location(&reply.0) else {
                    // The add-on can change to another host in the middle.
                    let continues = lock(&session.size).is_some();
                    let ask = ask(url.clone());
                    if continues && ask.accept(&reply).is_err() {
                        return Err(Failure {
                            status: None,
                            real_debrid: false,
                        });
                    }
                    return Ok((reply, None));
                };
                *lock(&session.link) = Some(link.clone());
                link
            };
            let ask = ask(file);
            if ask.start() == Some(0) {
                let mut tail = lock(&session.tail);
                if tail.is_none() {
                    *tail = size.and_then(|size| {
                        Tail::fetch(debrid, &ask.link, &ask.headers, size, session)
                    });
                }
            }
            match debrid.fetch(&ask, deadline).await {
                Ok((reply, server)) => return Ok((reply, Some(server))),
                // The link can expire. The add-on knows a new one. A link
                // without an add-on must not get its private headers.
                Err(_) if !resolved && !(debrid.owns)(url) && Instant::now() < deadline => {
                    *lock(&session.link) = None;
                    // It can be another file of the same size.
                    *lock(&session.tail) = None;
                    lock(&session.parked).1 = None;
                }
                Err(failure) => return Err(failure),
            }
        }
    }

    fn forward(
        self: &Arc<Self>,
        (reply, first): Reply,
        original: Option<&Url>,
        server: Option<Url>,
    ) -> Response<Body> {
        let session = &self.session;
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
        let from_start = Extent::of(&reply).is_none_or(|extent| extent.start == 0);
        // Real-Debrid has no playlists, and must not get private headers.
        if let Some(original) = original
            && server.is_none()
            && from_start
            && first.as_deref().is_some_and(playlist)
        {
            session.bypassed.store(true, Relaxed);
            return direct(original);
        }
        session.real_debrid.store(real_debrid(reply.url()), Relaxed);
        let download = Download::new((reply, first), self.clone(), server);
        response
            .body(body(stream::unfold(download, Download::next)))
            .unwrap_or_else(|_| empty(StatusCode::BAD_GATEWAY))
    }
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
        let relay = Relay::for_player(url.clone(), None).unwrap();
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
    async fn a_part_of_unknown_size_is_no_playlist() {
        let part = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-7/*\r\nContent-Length: 4\r\nConnection: close\r\n\r\n#DAT";
        let (url, _) = upstream(vec![part]).await;
        let (reply, _relay) = play(&url).await;
        assert_eq!(reply.status(), 206);
        assert_eq!(reply.bytes().await.unwrap(), b"#DAT"[..]);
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
            Relay::for_player(url.parse().unwrap(), None).unwrap()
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
                    ..Default::default()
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

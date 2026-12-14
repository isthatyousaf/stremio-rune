//! A temporary byte-range server for a single file or a service-backed stream.
//! It only accepts the connected receiver's IP. The route never contains a
//! filesystem path or upstream credentials, and input cannot change the source.
use data_encoding::HEXLOWER;
use futures::TryStreamExt;
use http::{
    Method, Request, Response, StatusCode,
    header::{self, HeaderMap, HeaderValue},
};
use http_body_util::{BodyExt, Empty, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    body::{Bytes, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    convert::Infallible,
    io,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    task::{JoinHandle, JoinSet},
};
use tower_http::services::ServeFile;
use tower_service::Service;
use url::Url;

type Body = UnsyncBoxBody<Bytes, io::Error>;

pub(super) enum Source {
    File(PathBuf),
    Stream(Url, HeaderMap),
}

pub(super) struct Relay {
    pub url: String,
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
        let listener = TcpListener::bind(SocketAddr::new(socket.local_addr()?.ip(), 0)).await?;
        let mut token = [0; 24];
        getrandom::fill(&mut token).map_err(|_| io::Error::other("session unavailable"))?;
        let path = format!("/{}", HEXLOWER.encode(&token));
        let url = format!("http://{}{path}", listener.local_addr()?);
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(40))
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .no_deflate()
            .no_brotli()
            .build()
            .map_err(io::Error::other)?;
        let service = Arc::new(ServiceState {
            client,
            path,
            source,
        });
        let task = tokio::spawn(serve(listener, receiver.ip(), service));
        Ok(Self { url, task })
    }
}

struct ServiceState {
    client: reqwest::Client,
    path: String,
    source: Source,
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
            Source::Stream(url, headers) => proxy(&service.client, req, url, headers)
                .await
                .unwrap_or_else(|| empty(StatusCode::BAD_GATEWAY)),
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

async fn proxy(
    client: &reqwest::Client,
    req: Request<Incoming>,
    url: &Url,
    headers: &HeaderMap,
) -> Option<Response<Body>> {
    let mut upstream = client
        .request(req.method().clone(), url.clone())
        .headers(headers.clone());
    if let Some(range) = req.headers().get(header::RANGE) {
        upstream = upstream.header(header::RANGE, range);
    }
    let reply = upstream.send().await.ok()?;
    if !reply.status().is_success() {
        return Some(empty(reply.status()));
    }
    let mut response = Response::builder().status(reply.status());
    for name in [
        header::ACCEPT_RANGES,
        header::CONTENT_RANGE,
        header::CONTENT_LENGTH,
        header::CONTENT_TYPE,
    ] {
        if let Some(value) = reply.headers().get(&name) {
            response = response.header(name, value);
        }
    }
    let stream = reply
        .bytes_stream()
        .map_ok(Frame::data)
        .map_err(|_| io::Error::other("media read failed"));
    response
        .body(BodyExt::boxed_unsync(StreamBody::new(stream)))
        .ok()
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
}

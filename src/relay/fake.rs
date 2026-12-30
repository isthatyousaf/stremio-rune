//! Local servers for the tests that act like Real-Debrid and an add-on.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use url::Url;

use super::{Relay, debrid::Debrid, lock};

/// What a fake server does with a request.
#[derive(Clone, Copy, PartialEq)]
pub enum Act {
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
    /// Waits after this many bytes and then sends the rest.
    PauseAt(usize, Duration),
    /// Refuses a part that ends with the file.
    RefuseEnd,
    /// Sends a part twice and no length.
    Repeat,
    /// Does not tell the size of the file.
    HideSize,
    /// Any other reply.
    Raw(&'static str),
}

pub struct Fake {
    pub url: Url,
    act: Arc<Mutex<Act>>,
    pub seen: Arc<Mutex<Vec<String>>>,
    /// Connections that are open now.
    pub open: Arc<AtomicUsize>,
}

impl Fake {
    pub async fn new(act: Act, file: Arc<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake = Self {
            url: format!("http://{}/", listener.local_addr().unwrap())
                .parse()
                .unwrap(),
            act: Arc::new(Mutex::new(act)),
            seen: Arc::default(),
            open: Arc::default(),
        };
        let (act, seen) = (fake.act.clone(), fake.seen.clone());
        let open = fake.open.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let (act, seen, file) = (act.clone(), seen.clone(), file.clone());
                let open = open.clone();
                tokio::spawn(async move {
                    let act = {
                        let mut next = lock(&act);
                        let act = *next;
                        if let Act::RefuseOnce(_) = act {
                            *next = Act::Send;
                        }
                        act
                    };
                    open.fetch_add(1, Relaxed);
                    let _ = Self::answer(socket, act, &seen, &file).await;
                    open.fetch_sub(1, Relaxed);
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
        let range = head
            .split_once("range: bytes=")
            .and_then(|(_, range)| range.lines().next()?.split_once('-'));
        let from = range.and_then(|range| range.0.parse().ok()).unwrap_or(0);
        let part: Option<usize> = range.and_then(|range| range.1.parse().ok());
        let last = part.unwrap_or(usize::MAX).min(file.len() - 1);
        lock(seen).push(head);
        if from > last || (act == Act::RefuseEnd && part == Some(file.len() - 1)) {
            let status = if from > last { 416 } else { 503 };
            return Self::refuse(socket, status).await;
        }
        let mut end = last + 1;
        match act {
            Act::Send | Act::PauseAt(..) | Act::RefuseEnd | Act::Repeat | Act::HideSize => {}
            Act::SendAfter(delay) => tokio::time::sleep(delay).await,
            Act::StopAt(at) => end = at.max(from),
            Act::CloseAfter(count) | Act::EndAfter(count) | Act::Shorten(count) => {
                end = (from + count).min(end);
            }
            Act::Raw(reply) => return socket.write_all(reply.as_bytes()).await,
            // Until the relay hangs up.
            Act::Silence => return socket.read(&mut [0; 1]).await.map(drop),
            Act::Refuse(status) | Act::RefuseOnce(status) => {
                return Self::refuse(socket, status).await;
            }
        }
        let size = file.len();
        let total = if act == Act::HideSize {
            "*".to_owned()
        } else {
            size.to_string()
        };
        let length = match act {
            Act::EndAfter(_) | Act::Repeat => String::new(),
            Act::Shorten(_) => format!("Content-Length: {}\r\n", end - from),
            _ => format!("Content-Length: {}\r\n", last + 1 - from),
        };
        let reply = format!(
            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {from}-{last}/{total}\r\n{length}Connection: close\r\n\r\n",
        );
        socket.write_all(reply.as_bytes()).await?;
        let pause = match act {
            Act::PauseAt(at, pause) if (from..end).contains(&at) => Some((at, pause)),
            _ => None,
        };
        if let Some((at, pause)) = pause {
            socket.write_all(&file[from..at]).await?;
            tokio::time::sleep(pause).await;
            socket.write_all(&file[at..end]).await?;
        } else {
            socket.write_all(&file[from..end]).await?;
        }
        if act == Act::Repeat {
            socket.write_all(&file[from..end]).await?;
        }
        if end < size && matches!(act, Act::StopAt(_)) {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn refuse(mut socket: TcpStream, status: u16) -> std::io::Result<()> {
        let reply =
            format!("HTTP/1.1 {status} No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        socket.write_all(reply.as_bytes()).await
    }

    pub fn set(&self, act: Act) {
        *lock(&self.act) = act;
    }

    /// The number of requests since the last call.
    pub fn requests(&self) -> usize {
        std::mem::take(&mut *lock(&self.seen)).len()
    }
}

/// An add-on that redirects to a file on one of the servers.
pub async fn addon(server: &Url) -> (Url, Arc<Mutex<Vec<String>>>) {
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

pub fn file() -> Arc<Vec<u8>> {
    Arc::new((0..200).collect())
}

pub fn debrid(servers: &[&Fake]) -> Arc<Debrid> {
    let servers = servers.iter().map(|fake| fake.url.clone()).collect();
    Arc::new(Debrid::new(servers, |url| url.path().starts_with("/d/")))
}

pub async fn get(relay: &Relay, from: usize) -> reqwest::Response {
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

pub async fn plays(relay: &Relay, from: usize) {
    let reply = get(relay, from).await;
    assert_eq!(reply.status(), 206);
    assert_eq!(reply.bytes().await.unwrap(), file()[from..]);
}

pub const LATER: Act = Act::SendAfter(Duration::from_millis(80));

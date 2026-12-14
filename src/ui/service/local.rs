//! Direct HTTP(S) downloads: the fallback when the streaming server can't download.
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use reqwest::{Client, StatusCode, header};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{io::AsyncWriteExt, sync::Notify, task::JoinHandle};
use url::Url;

use crate::engine::IO;

const RETRIES: u32 = 5;

static CLIENT: LazyLock<Client> = LazyLock::new(|| client(reqwest::redirect::Policy::limited(8)));
static WITH_HEADERS: LazyLock<Client> = LazyLock::new(|| {
    client(reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 8
            || attempt
                .previous()
                .first()
                .is_some_and(|first| first.origin() != attempt.url().origin())
        {
            attempt.stop()
        } else {
            attempt.follow()
        }
    }))
});

fn client(redirect: reqwest::redirect::Policy) -> Client {
    // No total timeout: a large file takes as long as it takes, but a stalled read fails.
    Client::builder()
        .user_agent(concat!(
            "Stremio-Rune/",
            env!("CARGO_PKG_VERSION"),
            " (Linux)"
        ))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .redirect(redirect)
        .build()
        .expect("build the download client")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", content = "message", rename_all = "camelCase")]
pub(crate) enum Status {
    Running,
    Paused,
    Finished,
    Failed(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    pub id: u64,
    pub url: Url,
    #[serde(default)]
    requires_headers: bool,
    #[serde(default)]
    validator: Option<Validator>,
    pub title: String,
    pub part: Option<PathBuf>,
    pub path: Option<PathBuf>,
    pub total: Option<u64>,
    pub downloaded: u64,
    pub status: Status,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    downloads: Vec<Record>,
}

enum Outcome {
    Finished(PathBuf),
    Paused,
    Failed(String),
}

#[derive(Default)]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
    speed: u64,
    part: Option<PathBuf>,
    done: Option<Outcome>,
    validator: Option<Validator>,
}

#[derive(Default)]
struct Control {
    progress: Mutex<Progress>,
    stop: AtomicBool,
    wake: Notify,
}

impl Control {
    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    fn halt(&self) {
        self.stop.store(true, Ordering::Release);
        self.wake.notify_one();
    }
}

pub(crate) struct Download {
    pub record: Record,
    pub speed: u64,
    task: Option<(Arc<Control>, JoinHandle<()>)>,
    restart: bool,
    // The manifest records only whether these must be refreshed on a later launch.
    headers: header::HeaderMap,
}

impl Download {
    pub fn can_resume(&self) -> bool {
        !self.record.requires_headers || !self.headers.is_empty()
    }
}

pub(crate) struct Downloads {
    pub items: Vec<Download>,
    pub dir: PathBuf,
    manifest: Option<PathBuf>,
    next: u64,
    saved: Arc<Mutex<u64>>,
    generation: u64,
}

impl Drop for Downloads {
    fn drop(&mut self) {
        // Do not leave detached jobs transferring files after a profile change.
        for download in &mut self.items {
            if let Some((control, task)) = download.task.take() {
                control.halt();
                task.abort();
            }
        }
        if self.generation > 0
            && let Some(path) = &self.manifest
        {
            let mut saved = self.saved.lock().unwrap_or_else(|e| e.into_inner());
            if *saved < self.generation {
                let records = self.items.iter().map(|d| d.record.clone()).collect();
                if let Ok(data) = serde_json::to_vec(&Manifest {
                    version: 1,
                    downloads: records,
                }) && write_atomic(path, &data).is_ok()
                {
                    *saved = self.generation;
                }
            }
        }
    }
}

impl Downloads {
    /// Opens the download list. Interrupted transfers come back paused.
    pub fn open(dir: PathBuf, manifest: Option<PathBuf>) -> Self {
        let records = manifest
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Manifest>(&b).ok())
            .map(|m| m.downloads)
            .unwrap_or_default();
        let items: Vec<_> = records
            .into_iter()
            .map(|mut record| {
                if record.status == Status::Running {
                    record.status = Status::Paused;
                }
                if record.status == Status::Finished
                    && !record.path.as_ref().is_some_and(|p| p.exists())
                {
                    record.status = Status::Failed("The file was moved or deleted.".into());
                }
                if record.requires_headers && record.status != Status::Finished {
                    record.status =
                        Status::Failed("Choose Download on this stream to renew access.".into());
                }
                Download {
                    headers: Default::default(),
                    record,
                    speed: 0,
                    task: None,
                    restart: false,
                }
            })
            .collect();
        let next = items.iter().map(|d| d.record.id + 1).max().unwrap_or(1);
        Self {
            items,
            dir,
            manifest,
            next,
            saved: Default::default(),
            generation: 0,
        }
    }

    pub fn active(&self) -> bool {
        self.items.iter().any(|d| d.task.is_some())
    }

    #[cfg(test)]
    pub fn add(&mut self, url: Url, title: String) -> Result<u64, &'static str> {
        self.add_with_headers(url, title, Default::default())
    }

    pub fn add_with_headers(
        &mut self,
        url: Url,
        title: String,
        headers: header::HeaderMap,
    ) -> Result<u64, &'static str> {
        if !headers.is_empty()
            && let Some(d) = self.items.iter_mut().find(|d| {
                d.record.url == url
                    && d.record.requires_headers
                    && matches!(d.record.status, Status::Paused | Status::Failed(_))
            })
        {
            let id = d.record.id;
            d.headers = headers;
            self.resume(id);
            return Ok(id);
        }
        if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
            return Err("Only web addresses can be downloaded directly.");
        }
        if is_playlist(url.path()) {
            return Err("This stream is a playlist and can't be saved as a file.");
        }
        if self
            .items
            .iter()
            .any(|d| d.record.url == url && !matches!(d.record.status, Status::Failed(_)))
        {
            return Err("This file is already in Downloads.");
        }
        let id = self.next;
        self.next += 1;
        let title = if title.trim().is_empty() {
            stem(&url, "")
        } else {
            title.trim().to_owned()
        };
        self.items.push(Download {
            record: Record {
                id,
                url,
                requires_headers: !headers.is_empty(),
                validator: None,
                title,
                part: None,
                path: None,
                total: None,
                downloaded: 0,
                status: Status::Running,
            },
            speed: 0,
            task: None,
            headers,
            restart: false,
        });
        self.start(self.items.len() - 1);
        self.save();
        Ok(id)
    }

    fn start(&mut self, index: usize) {
        let d = &mut self.items[index];
        let control = Arc::new(Control::default());
        let job = Job {
            url: d.record.url.clone(),
            headers: d.headers.clone(),
            stem: stem(&d.record.url, &d.record.title),
            dir: self.dir.clone(),
            part: d.record.part.clone(),
            validator: d.record.validator.take(),
            total: d.record.total,
        };
        let c = control.clone();
        let handle = IO.spawn(async move {
            let outcome = match transfer(&job, &c).await {
                Ok(o) => o,
                Err(e) => Outcome::Failed(e),
            };
            c.progress().done = Some(outcome);
        });
        d.record.status = Status::Running;
        d.task = Some((control, handle));
    }

    pub fn pause(&mut self, id: u64) {
        if let Some(d) = self
            .items
            .iter_mut()
            .find(|d| d.record.id == id && d.record.status == Status::Running)
        {
            if let Some((c, _)) = &d.task {
                c.halt();
            }
            d.restart = false;
            d.record.status = Status::Paused;
            d.speed = 0;
            self.save();
        }
    }

    pub fn pause_all(&mut self) {
        let ids: Vec<_> = self
            .items
            .iter()
            .filter(|d| d.task.is_some())
            .map(|d| d.record.id)
            .collect();
        for id in ids {
            self.pause(id);
        }
    }

    pub fn resume(&mut self, id: u64) {
        let Some(i) = self.items.iter().position(|d| d.record.id == id) else {
            return;
        };
        if !self.items[i].can_resume()
            || !matches!(
                self.items[i].record.status,
                Status::Paused | Status::Failed(_)
            )
        {
            return;
        }
        if self.items[i].task.is_some() {
            // The previous transfer is still winding down; continue when it has.
            self.items[i].restart = true;
            self.items[i].record.status = Status::Running;
        } else {
            self.start(i);
        }
        self.save();
    }

    /// Removes a download. Partial data is always deleted; a finished file only on request.
    pub fn remove(&mut self, id: u64, delete_file: bool) {
        let Some(i) = self.items.iter().position(|d| d.record.id == id) else {
            return;
        };
        let d = self.items.remove(i);
        let mut files: Vec<PathBuf> = d.record.part.iter().cloned().collect();
        if delete_file && d.record.status == Status::Finished {
            files.extend(d.record.path.clone());
        }
        IO.spawn(async move {
            if let Some((c, handle)) = d.task {
                c.halt();
                let _ = handle.await;
                let p = c.progress();
                files.extend(p.part.clone());
                if delete_file && let Some(Outcome::Finished(path)) = &p.done {
                    files.push(path.clone());
                }
            }
            files.sort();
            files.dedup();
            for file in files {
                let _ = tokio::fs::remove_file(file).await;
            }
        });
        self.save();
    }

    /// Copies transfer progress into the list. Returns whether anything changed and
    /// notices for transfers that ended.
    pub fn poll(&mut self) -> (bool, Vec<String>) {
        let (mut changed, mut ended, mut notices, mut restart) =
            (false, false, Vec::new(), Vec::new());
        for (i, d) in self.items.iter_mut().enumerate() {
            let Some((c, _)) = &d.task else { continue };
            let mut p = c.progress();
            changed |= d.record.downloaded != p.downloaded
                || d.record.total != p.total
                || d.speed != p.speed;
            d.record.downloaded = p.downloaded;
            d.record.total = p.total;
            d.speed = if d.record.status == Status::Running {
                p.speed
            } else {
                0
            };
            if p.part.is_some() && d.record.part != p.part {
                d.record.part = p.part.clone();
                ended = true;
            }
            let Some(outcome) = p.done.take() else {
                continue;
            };
            // A validator is reusable only after the worker has flushed and stopped.
            d.record.validator = p.validator.take();
            drop(p);
            d.task = None;
            d.speed = 0;
            changed = true;
            ended = true;
            match outcome {
                Outcome::Finished(path) => {
                    notices.push(format!("Downloaded {}", d.record.title));
                    d.record.path = Some(path);
                    d.record.validator = None;
                    d.record.part = None;
                    d.record.status = Status::Finished;
                    d.restart = false;
                }
                Outcome::Paused => {
                    if !d.restart {
                        d.record.status = Status::Paused;
                    }
                }
                Outcome::Failed(message) => {
                    notices.push(format!("{}: {message}", d.record.title));
                    d.record.status = Status::Failed(message);
                    d.restart = false;
                }
            }
            if std::mem::take(&mut d.restart) {
                restart.push(i);
            }
        }
        for i in restart {
            self.start(i);
        }
        if ended {
            self.save();
        }
        (changed, notices)
    }

    fn save(&mut self) {
        let Some(path) = self.manifest.clone() else {
            return;
        };
        let records = self.items.iter().map(|d| d.record.clone()).collect();
        let Ok(data) = serde_json::to_vec(&Manifest {
            version: 1,
            downloads: records,
        }) else {
            return;
        };
        self.generation += 1;
        let (generation, saved) = (self.generation, self.saved.clone());
        IO.spawn_blocking(move || {
            let mut last = saved.lock().unwrap_or_else(|e| e.into_inner());
            if *last < generation && write_atomic(&path, &data).is_ok() {
                *last = generation;
            }
        });
    }

    #[cfg(test)]
    fn wait_saved(&self) {
        for _ in 0..200 {
            if *self.saved.lock().unwrap() >= self.generation {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    io::Write::write_all(&mut temp, data)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

struct Job {
    validator: Option<Validator>,
    total: Option<u64>,
    url: Url,
    headers: header::HeaderMap,
    stem: String,
    dir: PathBuf,
    part: Option<PathBuf>,
}

// ETags apply to a particular resource. Weak tags and timestamps alone
// cannot establish byte-for-byte identity for a resume.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Validator {
    resource: [u8; 32],
    etag: String,
}

impl Validator {
    fn from_response(response: &reqwest::Response) -> Option<Self> {
        let etag = response.headers().get(header::ETAG)?.to_str().ok()?;
        let tag = etag.strip_prefix('"')?.strip_suffix('"')?;
        if tag.bytes().any(|b| b <= b' ' || b == b'"') {
            return None;
        }
        Some(Self {
            resource: Sha256::digest(response.url().as_str()).into(),
            etag: etag.to_owned(),
        })
    }
}

fn io_error(e: io::Error) -> String {
    match e.raw_os_error() {
        Some(28) => "The disk is full.".into(),
        _ if e.kind() == io::ErrorKind::PermissionDenied => {
            "No permission to write to the download folder.".into()
        }
        _ => format!("Cannot save the file ({e})."),
    }
}

fn network_error(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "The connection timed out"
    } else if e.is_connect() {
        "Cannot reach the server"
    } else {
        "The connection was interrupted"
    }
}

/// Waits before the next attempt. `Some` ends the transfer (paused or out of retries).
async fn backoff(failures: &mut u32, c: &Control, reason: &str) -> Option<Outcome> {
    *failures += 1;
    if *failures > RETRIES {
        return Some(Outcome::Failed(format!("{reason}. Resume to try again.")));
    }
    let delay = Duration::from_millis(if cfg!(test) {
        35
    } else {
        500 << (*failures).min(5)
    });
    c.progress().speed = 0;
    tokio::select! {
        _ = tokio::time::sleep(delay) => if c.stopped() { Some(Outcome::Paused) } else { None },
        _ = c.wake.notified() => Some(Outcome::Paused),
    }
}

async fn transfer(job: &Job, c: &Control) -> Result<Outcome, String> {
    tokio::fs::create_dir_all(&job.dir)
        .await
        .map_err(io_error)?;
    let part = match &job.part {
        Some(part) => part.clone(),
        None => reserve(&job.dir, &job.stem).await.map_err(io_error)?,
    };
    c.progress().part = Some(part.clone());
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&part)
        .await
        .map_err(io_error)?;
    let mut have = file.metadata().await.map_err(io_error)?.len();
    let mut validator = job.validator.clone();
    let mut known_total = job.total;
    let mut checkpoint = have;
    {
        let mut progress = c.progress();
        progress.validator.clone_from(&validator);
        progress.total = known_total;
    }
    let mut headers = job.headers.clone();
    for key in [header::RANGE, header::IF_RANGE, header::ACCEPT_ENCODING] {
        headers.remove(key);
    }
    let (mut failures, mut kind) = (0, None::<String>);
    c.progress().downloaded = have;
    'attempt: loop {
        if c.stopped() {
            return Ok(Outcome::Paused);
        }
        let client = if job.headers.is_empty() {
            &CLIENT
        } else {
            &WITH_HEADERS
        };
        let mut request = client
            .get(job.url.clone())
            .headers(headers.clone())
            .header(header::ACCEPT_ENCODING, "identity");
        let resume = have > 0 && validator.is_some();
        if let Some(tag) = validator.as_ref().filter(|_| resume) {
            request = request
                .header(header::RANGE, format!("bytes={have}-"))
                .header(header::IF_RANGE, &tag.etag);
        }
        let response = tokio::select! {
            r = request.send() => r,
            _ = c.wake.notified() => return Ok(Outcome::Paused),
        };
        let response = match response {
            Ok(r) => r,
            Err(e) => match backoff(&mut failures, c, network_error(&e)).await {
                Some(o) => return Ok(o),
                None => continue,
            },
        };
        let status = response.status();
        if status.is_redirection() && !job.headers.is_empty() {
            return Err("Cannot forward private headers to another server.".into());
        }
        if status == StatusCode::RANGE_NOT_SATISFIABLE && resume {
            // A 416 with the expected length can refer to a different entity.
            validator = None;
            c.progress().validator = None;
            if let Some(outcome) = backoff(&mut failures, c, "The file changed").await {
                return Ok(outcome);
            }
            continue;
        }
        if status.is_server_error()
            || matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
            )
        {
            match backoff(
                &mut failures,
                c,
                &format!("The server is unavailable (HTTP {})", status.as_u16()),
            )
            .await
            {
                Some(o) => return Ok(o),
                None => continue,
            }
        }
        if !status.is_success() {
            return Err(format!(
                "The server refused the download (HTTP {}).",
                status.as_u16()
            ));
        }
        let content = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_ascii_lowercase);
        if content.as_deref().is_some_and(not_a_file) {
            return Err(
                "This stream is a web page or playlist and can't be saved as a file.".into(),
            );
        }
        kind = content.or(kind);
        let next = Validator::from_response(&response);
        let (total, expected) = if status == StatusCode::PARTIAL_CONTENT {
            let range = response_range(response.headers()).filter(|(start, end, size)| {
                *start == have
                    && known_total.is_none_or(|prior| prior == *size)
                    && response.content_length().is_none_or(|n| n == end - start)
            });
            let Some((_, end, size)) = range.filter(|_| resume && next == validator) else {
                validator = None;
                c.progress().validator = None;
                if let Some(outcome) = backoff(
                    &mut failures,
                    c,
                    "The server returned a different file or range",
                )
                .await
                {
                    return Ok(outcome);
                }
                continue;
            };
            (Some(size), Some(end))
        } else if status == StatusCode::OK {
            if have > 0 {
                file.set_len(0).await.map_err(io_error)?;
                have = 0;
            }
            validator = next;
            (response.content_length(), response.content_length())
        } else {
            return Err(format!(
                "Unexpected download response (HTTP {}).",
                status.as_u16()
            ));
        };
        known_total = total;
        {
            let mut p = c.progress();
            p.validator.clone_from(&validator);
            p.total = total;
            p.downloaded = have;
        }
        let (mut response, mut tick, mut window) = (response, Instant::now(), 0u64);
        loop {
            let chunk = tokio::select! {
                r = response.chunk() => r,
                _ = c.wake.notified() => { file.flush().await.map_err(io_error)?; return Ok(Outcome::Paused); }
            };
            match chunk {
                Ok(Some(bytes)) => {
                    if expected.is_some_and(|end| bytes.len() as u64 > end.saturating_sub(have)) {
                        c.progress().validator = None;
                        return Err("The server returned more data than expected.".into());
                    }
                    file.write_all(&bytes).await.map_err(io_error)?;
                    have += bytes.len() as u64;
                    // A long, interrupted file earns another retry budget only
                    // after a verified range adds a full MiB of new data.
                    if status == StatusCode::PARTIAL_CONTENT
                        && have.saturating_sub(checkpoint) >= 1024 * 1024
                    {
                        checkpoint = have;
                        failures = 0;
                    }
                    window += bytes.len() as u64;
                    let mut p = c.progress();
                    p.downloaded = have;
                    let elapsed = tick.elapsed();
                    if elapsed >= Duration::from_secs(1) {
                        p.speed = (window as f64 / elapsed.as_secs_f64()) as u64;
                        (tick, window) = (Instant::now(), 0);
                    }
                }
                Ok(None) if total.is_none_or(|t| have == t) => break 'attempt,
                Ok(None) if expected == Some(have) => continue 'attempt,
                Ok(None) => {
                    file.flush().await.map_err(io_error)?;
                    match backoff(&mut failures, c, "The connection closed early").await {
                        Some(o) => return Ok(o),
                        None => continue 'attempt,
                    }
                }
                Err(e) => {
                    file.flush().await.map_err(io_error)?;
                    match backoff(&mut failures, c, network_error(&e)).await {
                        Some(o) => return Ok(o),
                        None => continue 'attempt,
                    }
                }
            }
        }
    }
    file.flush().await.map_err(io_error)?;
    file.sync_all().await.map_err(io_error)?;
    drop(file);
    c.progress().speed = 0;
    if c.stopped() {
        return Ok(Outcome::Paused);
    }
    let ext = extension(&job.url, kind.as_deref());
    publish(&part, &job.dir, &job.stem, ext)
        .await
        .map(Outcome::Finished)
        .map_err(io_error)
}

fn numbered(stem: &str, n: u32, ext: &str) -> String {
    let base = if n == 1 {
        stem.to_owned()
    } else {
        format!("{stem} ({n})")
    };
    if ext.is_empty() {
        base
    } else {
        format!("{base}.{ext}")
    }
}

/// Creates a new partial file without touching existing ones.
async fn reserve(dir: &Path, stem: &str) -> io::Result<PathBuf> {
    for n in 1..10_000 {
        let path = dir.join(numbered(stem, n, "part"));
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Moves the finished partial file to the first free name. Never overwrites a file.
async fn publish(part: &Path, dir: &Path, stem: &str, ext: &str) -> io::Result<PathBuf> {
    for n in 1..10_000 {
        let target = dir.join(numbered(stem, n, ext));
        match tokio::fs::hard_link(part, &target).await {
            Ok(()) => {
                tokio::fs::remove_file(part).await?;
                return Ok(target);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
            // Filesystems without hard links: claim the name, then replace our own empty file.
            Err(_) => match tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .await
            {
                Ok(_) => {
                    if let Err(e) = tokio::fs::rename(part, &target).await {
                        let _ = tokio::fs::remove_file(&target).await;
                        return Err(e);
                    }
                    return Ok(target);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            },
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Parsed as a half-open byte interval and the complete resource length.
fn response_range(headers: &header::HeaderMap) -> Option<(u64, u64, u64)> {
    let value = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    let (span, size) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, last) = span.split_once('-')?;
    let start = start.parse::<u64>().ok()?;
    let end = last.parse::<u64>().ok()?.checked_add(1)?;
    let size = size.parse::<u64>().ok()?;
    (start < end && end <= size).then_some((start, end, size))
}

fn is_playlist(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    [".m3u8", ".m3u", ".mpd"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

fn not_a_file(content_type: &str) -> bool {
    let mime = content_type.split(';').next().unwrap_or_default().trim();
    mime.starts_with("text/html")
        || mime == "application/xhtml+xml"
        || mime == "application/json"
        || mime.ends_with("mpegurl")
        || mime == "application/dash+xml"
}

const MEDIA: &[&str] = &[
    "mp4", "mkv", "webm", "avi", "mov", "m4v", "ts", "mpg", "mpeg", "wmv", "flv", "ogv", "mp3",
    "m4a", "flac", "ogg", "opus", "wav", "aac", "srt", "vtt", "ass",
];

fn extension(url: &Url, content_type: Option<&str>) -> &'static str {
    let name = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if let Some((_, ext)) = name.rsplit_once('.')
        && let Some(known) = MEDIA.iter().find(|m| **m == ext)
    {
        return known;
    }
    match content_type
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
    {
        "video/mp4" => "mp4",
        "video/x-matroska" => "mkv",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "video/x-msvideo" => "avi",
        "video/mp2t" => "ts",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        _ => "",
    }
}

/// A file name stem that is safe on Linux and on removable FAT/NTFS drives.
pub(crate) fn stem(url: &Url, title: &str) -> String {
    let from_url = || {
        let name = url
            .path_segments()
            .and_then(|mut s| s.next_back())
            .unwrap_or_default();
        let name = percent_encoding::percent_decode_str(name)
            .decode_utf8_lossy()
            .into_owned();
        name.rsplit_once('.')
            .map(|(s, _)| s.to_owned())
            .unwrap_or(name)
    };
    let raw = if title.trim().is_empty() {
        from_url()
    } else {
        title.to_owned()
    };
    let mut clean: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    clean = clean
        .trim_matches(|c: char| c == '.' || c == ' ')
        .to_owned();
    // Leave room for a numeric suffix and extension within NAME_MAX.
    clean.truncate(clean.floor_char_boundary(240));
    if let Some((i, _)) = clean.char_indices().nth(120) {
        clean.truncate(i);
        clean = clean.trim_end().to_owned();
    }
    if clean.is_empty() {
        "Download".into()
    } else {
        clean
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::atomic::AtomicUsize,
    };

    /// A loopback HTTP server that supports ranges. `script` decides the response for
    /// each request number: Ok(body slice cap) or Err(status).
    pub(crate) struct Fixture {
        pub url: Url,
        pub hits: Arc<AtomicUsize>,
        pub ranges: Arc<AtomicUsize>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // Wake accept with an empty connection so the worker releases its media.
            let _ = std::net::TcpStream::connect(("127.0.0.1", self.url.port().unwrap()));
        }
    }

    pub(crate) fn serve(
        body: Vec<u8>,
        content_type: &'static str,
        script: impl Fn(usize) -> Result<Option<usize>, u16> + Send + 'static,
    ) -> Fixture {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/media/file.mkv",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let (counter, ranges) = (hits.clone(), Arc::new(AtomicUsize::new(0)));
        let ranged = ranges.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut start = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        start = v.trim().trim_end_matches('-').parse().unwrap_or(0);
                        ranged.fetch_add(1, Ordering::SeqCst);
                    }
                }
                match script(counter.fetch_add(1, Ordering::SeqCst)) {
                    Err(code) => {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        );
                    }
                    Ok(cut) => {
                        let rest = &body[start.min(body.len())..];
                        let head = if start > 0 {
                            format!(
                                "HTTP/1.1 206 Partial\r\ncontent-range: bytes {start}-{}/{}\r\n",
                                body.len() - 1,
                                body.len()
                            )
                        } else {
                            "HTTP/1.1 200 OK\r\n".to_owned()
                        };
                        let _ = write!(
                            stream,
                            "{head}etag: \"fixture\"\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            rest.len()
                        );
                        let send = cut.map_or(rest.len(), |c| c.min(rest.len()));
                        let _ = stream.write_all(&rest[..send]);
                        if cut.is_some() {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });
        Fixture { url, hits, ranges }
    }

    pub(crate) fn wait(list: &mut Downloads, done: impl Fn(&Downloads) -> bool) {
        for _ in 0..1000 {
            list.poll();
            if done(list) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "timed out: {:?}",
            list.items
                .iter()
                .map(|d| &d.record.status)
                .collect::<Vec<_>>()
        );
    }

    fn body() -> Vec<u8> {
        (0..200_000u32).map(|i| (i % 251) as u8).collect()
    }

    fn received(listener: &TcpListener) -> (std::net::TcpStream, String) {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") && reader.read_line(&mut request).unwrap() > 0 {}
        (stream, request.to_lowercase())
    }

    fn private_headers(value: &'static str) -> header::HeaderMap {
        let mut map = header::HeaderMap::new();
        map.insert("x-demo-media", header::HeaderValue::from_static(value));
        map
    }

    #[test]
    fn stream_headers_are_renewed_after_restart_and_kept_out_of_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("state/downloads.json");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/movie.mkv",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let fixture = std::thread::spawn(move || {
            let (mut stream, request) = received(&listener);
            assert!(request.contains("x-demo-media: demo-first"));
            write!(
                stream,
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            for redirect in [true, false] {
                let (mut stream, request) = received(&listener);
                assert!(request.contains("x-demo-media: demo-next"));
                if redirect {
                    write!(stream,"HTTP/1.1 302 Found\r\nLocation: /new.mkv\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: video/x-matroska\r\nContent-Length: 5\r\nConnection: close\r\n\r\nvideo").unwrap();
                }
            }
        });
        let mut list = Downloads::open(dir.path().to_owned(), Some(manifest.clone()));
        let id = list
            .add_with_headers(url.clone(), "Clip".into(), private_headers("demo-first"))
            .unwrap();
        wait(&mut list, |l| {
            matches!(l.items[0].record.status, Status::Failed(_))
        });
        drop(list);
        let text = std::fs::read_to_string(&manifest).unwrap();
        assert!(!text.contains("demo-first") && !text.contains("x-demo-media"));
        let mut list = Downloads::open(dir.path().to_owned(), Some(manifest));
        assert!(!list.items[0].can_resume());
        list.resume(id);
        assert!(!list.active());
        assert_eq!(
            id,
            list.add_with_headers(url, "Clip".into(), private_headers("demo-next"))
                .unwrap()
        );
        wait(&mut list, |l| l.items[0].record.status == Status::Finished);
        fixture.join().unwrap();
        assert_eq!(list.items.len(), 1);
        assert_eq!(
            std::fs::read(list.items[0].record.path.as_ref().unwrap()).unwrap(),
            b"video"
        );
    }

    #[test]
    fn private_downloads_stop_before_cross_origin_redirects() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let other = serve(body(), "video/mp4", |_| Ok(None));
        let url = Url::parse(&format!(
            "http://{}/test.mkv",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let target = other.url.clone();
        let fixture = std::thread::spawn(move || {
            let (mut stream, _) = received(&listener);
            write!(stream,"HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let mut list = Downloads::open(dir.path().to_owned(), None);
        list.add_with_headers(url, "A".into(), private_headers("demo-media"))
            .unwrap();
        wait(&mut list, |l| !l.active());
        fixture.join().unwrap();
        assert!(matches!(list.items[0].record.status, Status::Failed(_)));
        assert_eq!(other.hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn downloads_without_overwriting_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("state/downloads.json");
        std::fs::write(dir.path().join("My Movie.mkv"), b"keep").unwrap();
        let fixture = serve(body(), "video/x-matroska", |_| Ok(None));
        let mut list = Downloads::open(dir.path().to_owned(), Some(manifest.clone()));
        list.add(fixture.url.clone(), "My/Movie?".into()).unwrap();
        assert!(list.add(fixture.url.clone(), "again".into()).is_err());
        wait(&mut list, |l| l.items[0].record.status == Status::Finished);
        let path = list.items[0].record.path.clone().unwrap();
        assert_eq!(path, dir.path().join("My Movie (2).mkv"));
        assert_eq!(std::fs::read(&path).unwrap(), body());
        assert_eq!(
            std::fs::read(dir.path().join("My Movie.mkv")).unwrap(),
            b"keep"
        );
        assert!(!dir.path().join("My Movie.part").exists());
        list.wait_saved();
        let reopened = Downloads::open(dir.path().to_owned(), Some(manifest));
        assert_eq!(reopened.items[0].record.status, Status::Finished);
        assert_eq!(reopened.items[0].record.path.as_ref(), Some(&path));
    }

    #[test]
    fn retries_transient_failures_and_resumes_with_ranges() {
        let dir = tempfile::tempdir().unwrap();
        // 503, then a cut-off body, then the rest via a range request.
        let fixture = serve(body(), "application/octet-stream", |n| match n {
            0 => Err(503),
            1 => Ok(Some(70_000)),
            _ => Ok(None),
        });
        let mut list = Downloads::open(dir.path().to_owned(), None);
        list.add(fixture.url.clone(), "Clip".into()).unwrap();
        wait(&mut list, |l| l.items[0].record.status == Status::Finished);
        assert_eq!(
            std::fs::read(list.items[0].record.path.as_ref().unwrap()).unwrap(),
            body()
        );
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 3);
        assert_eq!(
            fixture.ranges.load(Ordering::SeqCst),
            1,
            "the cut-off transfer resumes with a range"
        );
        assert_eq!(
            list.items[0]
                .record
                .path
                .as_ref()
                .unwrap()
                .file_name()
                .unwrap(),
            "Clip.mkv"
        );
    }

    #[test]
    fn verified_progress_renews_the_retry_budget() {
        let dir = tempfile::tempdir().unwrap();
        let cuts = RETRIES as usize + 2;
        let chunk = 1152 * 1024;
        let data = body()
            .into_iter()
            .cycle()
            .take(cuts * chunk + 8192)
            .collect::<Vec<_>>();
        let fixture = serve(data.clone(), "video/mp4", move |request| {
            Ok((request < cuts).then_some(chunk))
        });
        let mut list = Downloads::open(dir.path().to_owned(), None);
        list.add(fixture.url.clone(), "Long clip".into()).unwrap();
        wait(&mut list, |l| !l.active());
        let record = &list.items[0].record;
        assert_eq!(record.status, Status::Finished);
        assert_eq!(fixture.ranges.load(Ordering::SeqCst), cuts);
        assert!(std::fs::read(record.path.as_ref().unwrap()).unwrap() == data);
    }

    #[test]
    fn pause_resume_and_remove_clean_up() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = serve(body(), "video/mp4", |n| {
            if n == 0 { Ok(Some(50_000)) } else { Ok(None) }
        });
        let mut list = Downloads::open(dir.path().to_owned(), None);
        let id = list.add(fixture.url.clone(), "Paused".into()).unwrap();
        wait(&mut list, |l| l.items[0].record.downloaded >= 50_000);
        list.pause(id);
        wait(&mut list, |l| !l.active());
        assert_eq!(list.items[0].record.status, Status::Paused);
        let part = list.items[0].record.part.clone().unwrap();
        assert_eq!(std::fs::metadata(&part).unwrap().len(), 50_000);
        list.resume(id);
        wait(&mut list, |l| l.items[0].record.status == Status::Finished);
        let path = list.items[0].record.path.clone().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body());
        assert_eq!(fixture.ranges.load(Ordering::SeqCst), 1);
        list.remove(id, false);
        assert!(list.items.is_empty());
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            path.exists(),
            "removing from the list keeps a finished file"
        );
    }

    #[test]
    fn interrupted_download_restarts_if_bytes_can_no_longer_be_verified() {
        for scenario in [
            "changed",
            "shorter",
            "longer",
            "unsatisfiable",
            "weak",
            "missing",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = Url::parse(&format!(
                "http://{}/movie.mkv",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let fixture = std::thread::spawn(move || {
                let (mut stream, _) = received(&listener);
                let tag = match scenario {
                    "missing" => "",
                    "weak" => "ETag: W/\"old\"\r\n",
                    _ => "ETag: \"old\"\r\n",
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\n{tag}Content-Length: 8\r\nConnection: close\r\n\r\nold!"
                )
                .unwrap();
                std::thread::sleep(Duration::from_millis(30));
                drop(stream);
                if matches!(scenario, "changed" | "shorter" | "longer" | "unsatisfiable") {
                    let (mut stream, request) = received(&listener);
                    assert!(
                        request.contains("range: bytes=4-")
                            && request.contains("if-range: \"old\"")
                    );
                    if matches!(scenario, "shorter" | "longer") {
                        let size = if scenario == "shorter" { 6 } else { 10 };
                        write!(stream, "HTTP/1.1 206 Partial\r\nETag: \"old\"\r\nContent-Range: bytes 4-5/{size}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nxx").unwrap();
                    } else if scenario == "changed" {
                        write!(stream, "HTTP/1.1 206 Partial\r\nETag: \"new\"\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata").unwrap();
                    } else {
                        write!(stream, "HTTP/1.1 416 Reset\r\nContent-Range: bytes */4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    }
                }
                let (mut stream, request) = received(&listener);
                assert!(!request.contains("range:"));
                write!(stream, "HTTP/1.1 200 OK\r\nETag: \"new\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnew-data").unwrap();
            });
            let mut list = Downloads::open(dir.path().to_owned(), None);
            list.add(url, "Clip".into()).unwrap();
            wait(&mut list, |l| !l.active());
            let result = &list.items[0].record;
            assert_eq!(result.status, Status::Finished, "{scenario}");
            assert_eq!(
                std::fs::read(result.path.as_ref().unwrap()).unwrap(),
                b"new-data",
                "{scenario}"
            );
            fixture.join().unwrap();
        }
    }

    #[test]
    fn repeated_truncation_with_ignored_ranges_has_a_finite_retry_budget() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/clip.mkv",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let fixture = std::thread::spawn(move || {
            for i in 0..=RETRIES {
                let (mut stream, request) = received(&listener);
                if i > 0 {
                    assert!(request.contains("range: bytes=4-"));
                }
                write!(stream, "HTTP/1.1 200 OK\r\nETag: \"clip\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\npart").unwrap();
                std::thread::sleep(Duration::from_millis(30));
            }
            listener.set_nonblocking(true).unwrap();
            listener
        });
        let mut list = Downloads::open(dir.path().to_owned(), None);
        list.add(url, "Clip".into()).unwrap();
        wait(&mut list, |l| !l.active());
        let listener = fixture.join().unwrap();
        assert!(matches!(list.items[0].record.status, Status::Failed(_)));
        assert!(listener.accept().is_err());
        assert!(list.items[0].record.path.is_none());
    }

    #[test]
    fn cancelling_before_final_poll_removes_unreported_finished_file() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = serve(body(), "video/mp4", |_| Ok(None));
        let mut list = Downloads::open(dir.path().to_owned(), None);
        let id = list
            .add(fixture.url.clone(), "Nearly finished".into())
            .unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        let path = loop {
            let control = &list.items[0].task.as_ref().unwrap().0;
            if let Some(Outcome::Finished(path)) = &control.progress().done {
                break path.clone();
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(path.is_file());
        list.remove(id, true);
        wait(&mut list, |_| !path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn refuses_pages_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let page = serve(b"<html>".to_vec(), "text/html; charset=utf-8", |_| Ok(None));
        let gone = serve(Vec::new(), "video/mp4", |_| Err(404));
        let mut list = Downloads::open(dir.path().to_owned(), None);
        let a = list.add(page.url.clone(), "Page".into()).unwrap();
        list.add(gone.url.clone(), "Gone".into()).unwrap();
        wait(&mut list, |l| !l.active());
        assert!(
            matches!(&list.items[0].record.status, Status::Failed(m) if m.contains("web page"))
        );
        assert!(matches!(&list.items[1].record.status, Status::Failed(m) if m.contains("404")));
        assert_eq!(gone.hits.load(Ordering::SeqCst), 1, "a 404 is not retried");
        list.remove(a, true);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!dir.path().join("Page.part").exists());
        assert!(
            list.add(
                Url::parse("https://example.com/live.m3u8").unwrap(),
                "x".into()
            )
            .is_err()
        );
        assert!(
            list.add(Url::parse("file:///etc/passwd").unwrap(), "x".into())
                .is_err()
        );
    }

    #[test]
    fn reopened_transfers_are_paused_and_missing_files_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("downloads.json");
        let record = |id, status: &str| {
            serde_json::json!({"id": id, "url": "https://example.com/a.mkv", "title": "A",
            "part": null, "path": "/nonexistent/A.mkv", "total": null, "downloaded": 0, "status": {"state": status}})
        };
        std::fs::write(
            &manifest,
            serde_json::to_vec(&serde_json::json!({"version": 1,
            "downloads": [record(4, "running"), record(5, "finished")]}))
            .unwrap(),
        )
        .unwrap();
        let mut list = Downloads::open(dir.path().to_owned(), Some(manifest));
        assert_eq!(list.items[0].record.status, Status::Paused);
        assert!(matches!(list.items[1].record.status, Status::Failed(_)));
        assert!(!list.active());
        assert_eq!(
            list.add(Url::parse("https://example.com/b.mkv").unwrap(), "B".into())
                .unwrap(),
            6
        );
    }

    #[test]
    fn names_are_safe() {
        let url = Url::parse("https://cdn.example/a/Some%20Film.2020.MKV?token=1").unwrap();
        assert_eq!(stem(&url, " ../..\\Evil:Name*\u{7}. "), "Evil Name");
        assert_eq!(stem(&url, ""), "Some Film.2020");
        assert_eq!(stem(&url, "..."), "Download");
        assert_eq!(extension(&url, None), "mkv");
        assert_eq!(
            extension(
                &Url::parse("https://x/y").unwrap(),
                Some("video/webm; codecs=vp9")
            ),
            "webm"
        );
        assert_eq!(extension(&Url::parse("https://x/y.php").unwrap(), None), "");
        assert_eq!(stem(&url, &"é".repeat(300)).chars().count(), 120);
        for title in ["雪".repeat(105), "字幕🎞️".repeat(120)] {
            let filename = numbered(&stem(&url, &title), 9999, "webm");
            assert!(filename.len() <= 255 && !filename.contains('�'));
        }
    }
}

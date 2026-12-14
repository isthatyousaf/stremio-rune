//! Optional Stremio Service companion. The desktop owns exactly the child it
//! starts. Existing independent servers are never stopped or reconfigured.
use super::{GET, IO, bounded, directory};
use data_encoding::HEXLOWER;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use stremio_core::{constants::STREAMING_SERVER_URL, types::profile::Profile};
use url::Url;

const SOURCE: &str = "https://dl.strem.io/server/v4.21.1/desktop/server.js";
const CHECKSUM: &str = "405eb494d6708406a30e716c3cfb5abae7a5e9c7a8b79446d64c3f821385930f";
const NODE_CHECKSUM: &str = "33a44002e9325102d5c6b62ded489d780fa5de598991538bc3c83187718ce48f";
const START_ERROR: &str =
    "The streaming service did not start. Check Node.js, FFmpeg and port 11470.";
const SAVE_ERROR: &str = "Cannot write the local streaming service files.";
const DOWNLOAD_ERROR: &str =
    "Could not download Stremio Service. Check your connection and try again.";
type Result<T> = std::result::Result<T, &'static str>;

pub(crate) fn profile_dir(profile: &Profile) -> PathBuf {
    let scope = profile.uid().map_or_else(
        || "guest".to_string(),
        |id| HEXLOWER.encode(&Sha256::digest(id.0.as_bytes())),
    );
    directory().join("profiles").join(scope)
}

fn package() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?;
    let local = bin.join("stremio-service/server.js");
    if local.is_file() {
        return Some(local);
    }
    if bin.file_name()? != "bin" {
        return None;
    }
    let installed = bin
        .parent()?
        .join("lib/stremio-rune/stremio-service/server.js");
    installed.is_file().then_some(installed)
}

pub(super) fn cache() -> PathBuf {
    directory().join("service/server-4.21.1.js")
}

fn prepare(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|_| SAVE_ERROR)
}

fn verified(bytes: &[u8]) -> bool {
    HEXLOWER.encode(&Sha256::digest(bytes)) == CHECKSUM
}

async fn script(allow_download: bool) -> Result<PathBuf> {
    let path = cache();
    for file in package().into_iter().chain([path.clone()]) {
        if fs::metadata(&file).is_ok_and(|m| m.len() <= 10 * 1024 * 1024)
            && fs::read(&file).is_ok_and(|data| verified(&data))
        {
            return Ok(file);
        }
    }
    if !allow_download {
        return Err("Start the local streaming service manually to download it.");
    }
    let response = GET
        .get(SOURCE)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| DOWNLOAD_ERROR)?;
    let data = bounded(response, 10 * 1024 * 1024)
        .await
        .map_err(|_| DOWNLOAD_ERROR)?;
    if !verified(&data) {
        return Err("Stremio Service failed its integrity check. The file was not run.");
    }
    let parent = path.parent().ok_or(SAVE_ERROR)?;
    prepare(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|_| SAVE_ERROR)?;
    file.write_all(&data).map_err(|_| SAVE_ERROR)?;
    file.persist(&path).map_err(|_| SAVE_ERROR)?;
    Ok(path)
}

struct Process {
    child: Child,
    key: String,
}

impl Drop for Process {
    fn drop(&mut self) {
        use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
        // The server and its FFmpeg workers share our child's dedicated group.
        // Let them flush and close their files before forcing shutdown.
        if let Some(group) = Pid::from_raw(self.child.id() as i32) {
            let _ = kill_process_group(group, Signal::TERM);
            // The launcher also treats EOF as a shutdown request. Release the
            // pipe now so a blocked read cannot outlive the grace period.
            drop(self.child.stdin.take());
            let limit = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < limit {
                if self.child.try_wait().is_ok_and(|status| status.is_some())
                    && test_kill_process_group(group) == Err(rustix::io::Errno::SRCH)
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = kill_process_group(group, Signal::KILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn runtime() -> Result<PathBuf> {
    let Some(node) = package()
        .map(|script| script.with_file_name("node"))
        .filter(|p| p.exists())
    else {
        return Ok("node".into());
    };
    let error = "The bundled Node.js runtime failed its integrity check. Reinstall the package.";
    let mut binary = fs::File::open(&node).map_err(|_| error)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut binary, &mut digest).map_err(|_| error)?;
    if HEXLOWER.encode(&digest.finalize()) != NODE_CHECKSUM {
        return Err(error);
    }
    Ok(node)
}

fn launch(path: &Path, data: &Path) -> Result<Process> {
    if !Path::new("/usr/bin/ffmpeg").is_file() || !Path::new("/usr/bin/ffprobe").is_file() {
        return Err("Stremio Service needs ffmpeg and ffprobe. Install the ffmpeg package.");
    }
    let path_env = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    if !std::env::split_paths(&path_env).any(|dir| dir.join("ps").is_file()) {
        return Err("Stremio Service needs ps. Install procps-ng and check your PATH.");
    }
    prepare(data)?;
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| START_ERROR)?;
    let key = format!("rune-{}", HEXLOWER.encode(&random));
    let child = Command::new(runtime()?)
        .process_group(0)
        .env_clear()
        .env("PATH", path_env)
        .current_dir(data)
        .env("HOME", data)
        .env("APP_PATH", data)
        .env("SETTINGS_PATH", data)
        .env("NO_HTTPS_SERVER", "1")
        .env("NO_NETWORK_INTERFACES", "1")
        .env("CASTING_DISABLED", "1")
        .env("YTDL_NO_UPDATE", "1")
        .env("FFMPEG_BIN", "/usr/bin/ffmpeg")
        .env("FFPROBE_BIN", "/usr/bin/ffprobe")
        .env("SERVER_IPC_KEY", &key)
        .arg("-e")
        .arg(include_str!("server.cjs"))
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Cannot launch Node.js. Check the bundled runtime or install nodejs.")?;
    let mut process = Process { child, key };
    let mut out = process.child.stdout.take().ok_or(START_ERROR)?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut ready = [0; 6];
        if out.read_exact(&mut ready).is_ok() && &ready == b"READY\n" {
            let _ = sender.send(());
        }
    });
    receiver
        .recv_timeout(Duration::from_secs(15))
        .map_err(|_| START_ERROR)?;
    Ok(process)
}

// Core retains its IPC key across streaming server address changes. Confine
// downloader requests to the loopback origin even while a new URL is loading.
pub(crate) fn downloader(url: &Url) -> Result<bool> {
    let path = url.path();
    if !path.starts_with("/rune-") || !path.contains("/downloader/") {
        return Ok(false);
    }
    if path.starts_with("/rune-stopped/")
        || url.origin() != STREAMING_SERVER_URL.origin()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("The local downloader cannot be used with a remote server.");
    }
    Ok(true)
}

pub(crate) struct Companion {
    pub(crate) profile: PathBuf,
    pub(crate) automatic: bool,
    pub(crate) prepared: bool,
    pub(crate) error: Option<&'static str>,
    pending: Option<mpsc::Receiver<Result<Process>>>,
    active: Option<Process>,
}

impl Companion {
    pub(crate) fn new(profile: &Profile) -> Self {
        let profile = profile_dir(profile);
        let automatic = profile.join("start-service").is_file();
        Self {
            profile,
            automatic,
            prepared: package().is_some() || cache().is_file(),
            error: None,
            pending: None,
            active: None,
        }
    }
    pub(crate) fn auto(&mut self, enabled: bool) {
        let path = self.profile.join("start-service");
        let result = if enabled {
            prepare(&self.profile).and_then(|_| fs::write(path, b"1").map_err(|_| SAVE_ERROR))
        } else {
            fs::remove_file(path).map_err(|_| SAVE_ERROR)
        };
        match result {
            Ok(()) => self.automatic = enabled,
            Err(e) => self.error = Some(e),
        }
    }
    pub(crate) fn starting(&self) -> bool {
        self.pending.is_some()
    }
    pub(crate) fn running(&self) -> bool {
        self.active.is_some()
    }
    pub(crate) fn start(&mut self, manual: bool, wake: rune::Waker) {
        if self.starting() || self.running() {
            return;
        }
        self.error = None;
        let dir = self.profile.join("service");
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        IO.spawn(async move {
            let result = match script(manual).await {
                Ok(path) => tokio::task::spawn_blocking(move || launch(&path, &dir))
                    .await
                    .unwrap_or(Err(START_ERROR)),
                Err(e) => Err(e),
            };
            let _ = tx.send(result);
            wake();
        });
    }
    pub(crate) fn stop(&mut self) {
        self.pending = None;
        self.active = None;
    }
    pub(crate) fn poll(&mut self) -> Option<Result<String>> {
        if self
            .active
            .as_mut()
            .is_some_and(|p| !matches!(p.child.try_wait(), Ok(None)))
        {
            self.active = None;
            let message = "Stremio Service stopped unexpectedly. Start it again to reconnect.";
            self.error = Some(message);
            return Some(Err(message));
        }
        let result = match self.pending.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err(START_ERROR),
        };
        self.pending = None;
        Some(match result {
            Ok(process) => {
                let key = process.key.clone();
                self.active = Some(process);
                self.prepared = true;
                Ok(key)
            }
            Err(message) => {
                self.error = Some(message);
                Err(message)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shutdown_reaches_workers_and_allows_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        // Block before the fork so TERM cannot arrive between reporting
        // readiness and entering the worker's signal wait.
        let mut child = Command::new("python3")
            .current_dir(temp.path())
            .process_group(0)
            .args([
                "-c",
                r#"
import os, signal, time
signals = {signal.SIGTERM}
signal.pthread_sigmask(signal.SIG_BLOCK, signals)
worker = os.fork()
if worker:
    signal.sigwait(signals)
    os.waitpid(worker, 0)
else:
    os.write(1, b"ready\n")
    signal.sigwait(signals)
    if not os.read(0, 1):
        time.sleep(0.25)
        open("cleaned", "w").close()
    os._exit(0)
"#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut ready = [0; 6];
        child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
        assert_eq!(ready, *b"ready\n");
        drop(Process {
            child,
            key: String::new(),
        });
        assert!(temp.path().join("cleaned").is_file());
    }

    #[test]
    fn downloader_never_follows_a_profile_to_a_remote_server() {
        for origin in [
            "http://127.0.0.1:11471",
            "https://site.invalid",
            "http://localhost:11470",
        ] {
            let url = Url::parse(&format!("{origin}/rune-id/downloader/getAll")).unwrap();
            assert!(downloader(&url).is_err());
        }
        assert_eq!(
            downloader(
                &STREAMING_SERVER_URL
                    .join("rune-id/downloader/getAll")
                    .unwrap()
            ),
            Ok(true)
        );
        assert_eq!(
            downloader(&Url::parse("https://addon.invalid/manifest.json").unwrap()),
            Ok(false)
        );
        assert!(!verified(b"invalid"));
    }
}

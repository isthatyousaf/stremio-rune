//! Stremio subtitle providers use the file name, length and OpenSubtitles
//! fingerprint. Sample only the two 64 KiB ranges used by OSHash.
use super::{Playing, stream_headers, web};
use crate::engine::{Engine, IO, bounded};
use http::{HeaderMap, StatusCode, header};
use reqwest::{Client, redirect};
use serde::Deserialize;
use std::{sync::LazyLock, time::Duration};
use stremio_core::{
    runtime::msg::ActionPlayer,
    types::{player::VideoParams, streaming_server::StatisticsRequest},
};
use tokio::sync::oneshot;
use url::Url;

const BLOCK: u64 = 64 * 1024;
static CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .redirect(redirect::Policy::none())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .user_agent(concat!(
            "Stremio-Rune/",
            env!("CARGO_PKG_VERSION"),
            " (Linux)"
        ))
        .build()
        .expect("create video range client")
});

fn fingerprint(first: &[u8], last: &[u8], size: u64) -> String {
    let words = first
        .as_chunks::<8>()
        .0
        .iter()
        .chain(last.as_chunks::<8>().0);
    let sum = words.fold(size, |acc, chunk| {
        acc.wrapping_add(u64::from_le_bytes(*chunk))
    });
    format!("{sum:016x}")
}

async fn sample(url: &Url, headers: &HeaderMap, offset: u64) -> Option<(Vec<u8>, u64)> {
    let end = offset.checked_add(BLOCK - 1)?;
    let response = CLIENT
        .get(url.clone())
        .headers(headers.clone())
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::RANGE, format!("bytes={offset}-{end}"))
        .send()
        .await
        .ok()?;
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return None;
    }
    let range = response
        .headers()
        .get(header::CONTENT_RANGE)?
        .to_str()
        .ok()?;
    let (received, total) = range.strip_prefix("bytes ")?.split_once('/')?;
    let size = total.parse::<u64>().ok()?;
    if received != format!("{offset}-{end}") || size < BLOCK * 2 || size <= end {
        return None;
    }
    let bytes = bounded(response, BLOCK as usize).await.ok()?;
    (bytes.len() == BLOCK as usize).then_some((bytes, size))
}

async fn identify(url: &Url, headers: &HeaderMap) -> Option<(String, u64)> {
    let (first, size) = sample(url, headers, 0).await?;
    let (last, total) = sample(url, headers, size - BLOCK).await?;
    (size == total).then(|| (fingerprint(&first, &last, size), size))
}

fn video_filename(url: &Url) -> Option<String> {
    let raw = url.path_segments()?.next_back()?;
    let name = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()?;
    if name.len() > 255
        || name.contains(['/', '\\', '?', '#'])
        || name.chars().any(char::is_control)
    {
        return None;
    }
    let (_, extension) = name.rsplit_once('.')?;
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "mp4"
            | "mkv"
            | "avi"
            | "mov"
            | "webm"
            | "wmv"
            | "flv"
            | "m4v"
            | "mpg"
            | "mpeg"
            | "m2ts"
            | "ogv"
    )
    .then(|| name.into_owned())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stats {
    stream_name: Option<String>,
    guessed_file_idx: Option<usize>,
    #[serde(default)]
    files: Vec<TorrentFile>,
}

#[derive(Deserialize)]
struct TorrentFile {
    name: String,
    length: u64,
}

async fn torrent_name(server: Url, request: Option<StatisticsRequest>) -> Option<String> {
    let request = request?;
    let suffix = request
        .file_idx
        .map_or(String::new(), |idx| format!("{idx}/"));
    let url = server
        .join(&format!("/{}/{suffix}stats.json", request.info_hash))
        .ok()?;
    let response = CLIENT.get(url).send().await.ok()?.error_for_status().ok()?;
    let data = bounded(response, 2 * 1024 * 1024).await.ok()?;
    let stats: Stats = serde_json::from_slice(&data).ok()?;
    let name = stats.stream_name.or_else(|| {
        let file = stats
            .guessed_file_idx
            .and_then(|i| stats.files.get(i))
            .or_else(|| stats.files.iter().max_by_key(|f| f.length))?;
        Some(file.name.clone())
    })?;
    name.rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty() && s.len() <= 255 && !s.chars().any(char::is_control))
        .map(str::to_owned)
}

impl Playing {
    fn video_params(&self) -> VideoParams {
        let hints = &self.selection.stream.behavior_hints;
        VideoParams {
            hash: hints.video_hash.clone(),
            size: hints.video_size.or(self.state.file_size),
            filename: hints.filename.clone().or_else(|| video_filename(&self.url)),
            fps_milli: self
                .state
                .frame_rate
                .map(|rate| (rate * 1000.).round() as u32),
            embedded_subtitle_signature: None,
        }
    }

    pub(super) fn identify(&mut self, core: &Engine, wake: rune::Waker) {
        let mut params = self.video_params();
        let server = {
            let m = core.read();
            let live = m.player.live.is_some()
                || self
                    .selection
                    .meta_request
                    .as_ref()
                    .is_some_and(|r| r.path.r#type == "tv");
            (!live).then(|| m.ctx.profile.settings.streaming_server_url.clone())
        };
        let lookup = self.selection.subtitles_path.is_some()
            && web(&self.url)
            && self.state.duration.is_some_and(|d| d > 0.)
            && !crate::engine::server::downloader(&self.url).unwrap_or(true)
            && !self.url.path().to_ascii_lowercase().ends_with(".m3u8")
            && !self.url.path().to_ascii_lowercase().ends_with(".mpd");
        let want_hash = params.hash.is_none() && params.size.is_none_or(|n| n >= 2 * BLOCK);
        let torrent = params
            .filename
            .is_none()
            .then(|| self.torrent.clone())
            .flatten();
        let Some(server) = server.filter(|_| lookup && (want_hash || torrent.is_some())) else {
            core.player(ActionPlayer::VideoParamsChanged {
                video_params: Some(params),
            });
            return;
        };
        let url = self.url.clone();
        let headers = stream_headers(&self.selection.stream).ok();
        let (mut send, recv) = oneshot::channel();
        self.probe = Some(recv);
        IO.spawn(async move {
            let work = async {
                let hash = async {
                    if !want_hash {
                        return None;
                    }
                    identify(&url, headers.as_ref()?).await
                };
                let timeout = Duration::from_secs(3);
                let (result, name) = tokio::join!(
                    tokio::time::timeout(timeout, hash),
                    tokio::time::timeout(timeout, torrent_name(server, torrent))
                );
                if let Ok(Some((hash, size))) = result
                    && params.size.is_none_or(|n| n == size)
                {
                    params.hash = Some(hash);
                    params.size = Some(size);
                }
                if let Ok(Some(name)) = name {
                    params.filename = Some(name);
                }
                params
            };
            let params = tokio::select! {value=work=>value,_=send.closed()=>return};
            if send.send(params).is_ok() {
                wake();
            }
        });
    }

    pub(super) fn poll_identity(&mut self, core: &Engine) -> bool {
        let Some(rx) = self.probe.as_mut() else {
            return false;
        };
        let params = match rx.try_recv() {
            Ok(value) => value,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(_) => self.video_params(),
        };
        self.probe = None;
        core.player(ActionPlayer::VideoParamsChanged {
            video_params: Some(params),
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filename_excludes_link_parameters_and_non_media_paths() {
        let name = |path: &str| {
            video_filename(&Url::parse(&format!("https://example.org/{path}")).unwrap())
        };
        assert_eq!(
            name("Some%20Movie.mkv?token=test"),
            Some("Some Movie.mkv".into())
        );
        assert_eq!(name("configured/1234?title=movie.mp4"), None);
        assert_eq!(name("foo%2Fb.mp4"), None);
    }
    #[test]
    fn movie_hash_adds_little_endian_words_and_wraps() {
        let mut a = vec![0; BLOCK as usize];
        let mut b = vec![0; BLOCK as usize];
        a[..8].copy_from_slice(&u64::MAX.to_le_bytes());
        b[0] = 2;
        b[1] = 1;
        assert_eq!(fingerprint(&a, &b, 2 * BLOCK), "0000000000020101");
    }
}

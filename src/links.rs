//! The same routes accept Linux desktop links, search input, and metadata links.
//! Local files are accepted only from explicit file-open / drop events.
use crate::{
    Page, State,
    engine::Field,
    playback::{selection, web},
};
use chrono::NaiveDate;
use flate2::read::ZlibDecoder;
use percent_encoding::percent_decode_str;
use rune::{FileDialogOptions, Tx};
use std::{io::Read, path::PathBuf};
use stremio_core::{
    models::{common::Loadable, library_with_filters::LibraryRequest},
    runtime::msg::{Action, ActionStreamingServer, CreateTorrentArgs},
    types::{
        addon::{ExtraValue, ResourcePath, ResourceRequest},
        resource::{Stream, StreamSource},
    },
};
use url::Url;

fn internal(url: &Url) -> Option<Url> {
    if url.scheme() == "stremio" && !url.has_host() {
        return Some(url.clone());
    }
    if web(url) && url.host_str() == Some("web.stremio.com") {
        return Url::parse(&format!(
            "stremio:///{}",
            url.fragment()?.trim_start_matches('/')
        ))
        .ok();
    }
    None
}

fn parts(url: &Url) -> Vec<String> {
    url.path()
        .trim_matches('/')
        .split('/')
        .map(|part| percent_decode_str(part).decode_utf8_lossy().into_owned())
        .collect()
}

// Core encodes a player selection as base64(zlib(JSON)). Bound both layers before
// opening an arbitrary link supplied by a browser, addon or desktop launcher.
fn decode_stream(encoded: &str) -> Option<Stream> {
    const LIMIT: u64 = 256 * 1024;
    if encoded.len() > 32 * 1024 {
        return None;
    }
    let packet = data_encoding::BASE64.decode(encoded.as_bytes()).ok()?;
    let mut data = Vec::new();
    ZlibDecoder::new(packet.as_slice())
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() as u64 > LIMIT {
        return None;
    }
    serde_json::from_slice(&data).ok()
}

fn library_request(kind: Option<&str>, url: &Url) -> LibraryRequest {
    let sort = url
        .query_pairs()
        .find(|(k, _)| k == "sort")
        .and_then(|(_, value)| {
            serde_json::from_value(serde_json::Value::String(value.to_lowercase())).ok()
        })
        .unwrap_or_default();
    LibraryRequest {
        r#type: kind.filter(|v| !v.is_empty()).map(str::to_owned),
        sort,
        page: Default::default(),
    }
}

fn tvdb_host(url: &Url) -> bool {
    matches!(
        url.host_str(),
        Some("thetvdb.com" | "www.thetvdb.com" | "tvdb.com" | "www.tvdb.com")
    )
}

fn tvdb_search(url: &Url) -> Option<String> {
    if !tvdb_host(url) {
        return None;
    }
    let segments = parts(url);
    let segments = if segments.first().is_some_and(|s| s == "dereferrer") {
        &segments[1..]
    } else {
        segments.as_slice()
    };
    if matches!(
        segments.first().map(String::as_str),
        Some("series" | "movies" | "people")
    ) && let Some(slug) = segments.get(1).filter(|s| !s.is_empty())
        && !slug.contains('/')
    {
        return Some(slug.replace(['-', '_'], " "));
    }
    // Pass just the numeric ID. A legacy URL can also contain unrelated
    // query parameters that must not become part of a catalog search.
    for key in ["seriesid", "movieid", "id"] {
        if let Some((_, value)) = url.query_pairs().find(|(name, value)| {
            name.eq_ignore_ascii_case(key)
                && !value.is_empty()
                && value.bytes().all(|b| b.is_ascii_digit())
        }) {
            return Some(value.into_owned());
        }
    }
    None
}

fn imdb(value: &str) -> bool {
    value
        .strip_prefix("tt")
        .is_some_and(|n| n.len() >= 7 && n.bytes().all(|b| b.is_ascii_digit()))
}

impl State {
    pub(crate) fn follow(&mut self, url: &Url) {
        if internal(url).is_some() {
            self.open_link(url.as_str());
        } else if web(url) {
            self.external(url.as_str());
        } else {
            self.tell("Unsupported link");
        }
    }

    pub(crate) fn open_link(&mut self, input: &str) {
        let input = input.trim();
        if input.is_empty() {
            return;
        }
        if input.len() > 128 * 1024 {
            self.tell("This link is too long.");
            return;
        }
        if self.session.locked || self.account.waiting {
            self.session.launch = Some(crate::account::Launch::Link(input.into()));
            return;
        }
        if imdb(input) {
            self.go(Page::details("movie", input, None));
            return;
        }
        let Ok(url) = Url::parse(input) else {
            if input.contains("://") || input.starts_with("magnet:") {
                self.tell("Invalid link.");
            } else {
                self.go(Page::Search(input.to_owned()));
            }
            return;
        };
        if let Some(url) = internal(&url) {
            if !self.route(&url) {
                self.tell("Invalid or unsupported Stremio link.");
            }
        } else if url.scheme() == "stremio"
            || web(&url)
                && [
                    stremio_core::constants::ADDON_MANIFEST_PATH,
                    stremio_core::constants::ADDON_LEGACY_PATH,
                ]
                .iter()
                .any(|suffix| url.path().trim_end_matches('/').ends_with(suffix))
        {
            self.addon_url(input);
        } else if url.scheme() == "magnet" {
            self.torrent(CreateTorrentArgs::Magnet(url));
        } else if web(&url) {
            if matches!(
                url.host_str(),
                Some("imdb.com" | "www.imdb.com" | "m.imdb.com")
            ) && let Some(id) = parts(&url).get(1).filter(|s| imdb(s))
            {
                self.go(Page::details("movie", id, None));
            } else if let Some(query) = tvdb_search(&url) {
                self.go(Page::Search(query));
            } else if tvdb_host(&url) {
                self.tell("Paste a TVDB title or series link.");
            } else if let Some(id) = youtube_id(&url) {
                let stream = Stream {
                    source: StreamSource::YouTube { yt_id: id },
                    ..Default::default()
                };
                self.play(selection(stream, None, None), "YouTube".into());
            } else {
                self.play_url(url);
            }
        } else if input.contains("://") {
            self.tell("Unsupported link type");
        } else {
            self.go(Page::Search(input.to_owned()));
        }
    }

    fn route(&mut self, url: &Url) -> bool {
        let parts = parts(url);
        let path = parts.iter().map(String::as_str).collect::<Vec<_>>();
        match path.as_slice() {
            [""] | ["board"] => self.home(),
            ["intro"] => {
                if self.core.read().ctx.profile.auth.is_none() {
                    self.go(Page::Login);
                    self.account.registering =
                        url.query_pairs().any(|(k, v)| k == "form" && v == "signup");
                } else {
                    self.go(Page::Settings(None));
                }
            }
            ["user-profiles"] => {
                if crate::account::has_profiles(&self.core.read().ctx.profile) {
                    self.go(Page::Profiles);
                } else {
                    self.settings_route(Some("account"));
                }
            }
            ["manage-profiles", ..] => self.settings_route(Some("manage-profiles")),
            ["detail" | "metadetails", kind, id, tail @ ..]
                if !kind.is_empty() && !id.is_empty() =>
            {
                self.go(Page::details(kind, id, tail.first().copied()))
            }
            [
                route @ ("library" | "continuewatching" | "continue-watching"),
                args @ ..,
            ] if args.len() <= 1 => {
                self.go(if *route == "library" {
                    Page::Library
                } else {
                    Page::Continue
                });
                self.library(library_request(args.first().copied(), url));
            }
            ["calendar"] => self.go(Page::Calendar),
            ["calendar", year, month] => {
                let (Ok(y), Ok(m)) = (year.parse(), month.parse()) else {
                    return false;
                };
                if !(1..=9999).contains(&y) {
                    return false;
                }
                let Some(date) = NaiveDate::from_ymd_opt(y, m, 1) else {
                    return false;
                };
                self.go(Page::Calendar);
                self.month(Some(date.into()));
            }
            ["downloads"] => self.go(Page::Downloads),
            ["settings", args @ ..] => self.settings_route(args.first().copied()),
            ["addons", args @ ..] => {
                if let Some((_, base)) = url
                    .query_pairs()
                    .find(|(k, _)| k == "addon" || k == "transportUrl")
                {
                    self.addon_url(&base);
                } else {
                    self.go(Page::Addons);
                    match args {
                        [] => {}
                        [kind] => self.show_installed(Some((*kind).into())),
                        [kind, base, id] => {
                            let Some(base) = self.installed_link(base) else {
                                self.tell("Install the addon to open this catalog.");
                                return true;
                            };
                            self.show_remote(ResourceRequest::new(
                                base,
                                ResourcePath::without_extra("addon_catalog", kind, id),
                            ));
                        }
                        _ => return false,
                    }
                }
            }
            ["search"] => {
                let query = url
                    .query_pairs()
                    .find(|(k, _)| k == "query" || k == "search")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                self.go(Page::Search(query));
            }
            ["discover"] => {
                self.go(Page::Discover);
                if let Some((_, day)) = url.query_pairs().find(|(k, _)| k == "epg_date") {
                    let Ok(date) = NaiveDate::parse_from_str(&day, "%Y-%m-%d") else {
                        return false;
                    };
                    let request = self
                        .core
                        .read()
                        .discover
                        .selectable
                        .catalogs
                        .iter()
                        .find(|c| c.is_epg_guide)
                        .map(|c| c.request.clone());
                    if let Some(req) = request {
                        self.discover(Some(req.clone()));
                        self.guide(req, Some(date));
                    }
                }
            }
            ["discover", base, kind, id] => {
                let Some(base) = self.installed_link(base) else {
                    self.tell("Install the addon to open this catalog.");
                    return true;
                };
                let mut path = ResourcePath::without_extra("catalog", kind, id);
                let day = url
                    .query_pairs()
                    .find(|(k, _)| k == "epg_date")
                    .and_then(|(_, d)| NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok());
                path.extra = url
                    .query_pairs()
                    .filter(|(k, _)| k != "epg_date")
                    .map(|(name, value)| ExtraValue {
                        name: name.into_owned(),
                        value: value.into_owned(),
                    })
                    .collect();
                self.go(Page::Discover);
                let request = ResourceRequest::new(base, path);
                self.discover(Some(request.clone()));
                if day.is_some()
                    && self
                        .core
                        .read()
                        .discover
                        .selectable
                        .catalogs
                        .iter()
                        .any(|c| c.selected && c.is_epg_guide)
                {
                    self.guide(request, day);
                }
            }
            ["player", encoded, args @ ..] => {
                let Some(stream) = decode_stream(encoded) else {
                    return false;
                };
                let (meta, source) = if let [source, meta, kind, id, video] = args {
                    let (Some(source), Some(meta)) =
                        (self.installed_link(source), self.installed_link(meta))
                    else {
                        return false;
                    };
                    (
                        Some(ResourceRequest::new(
                            meta,
                            ResourcePath::without_extra("meta", kind, id),
                        )),
                        Some(ResourceRequest::new(
                            source,
                            ResourcePath::without_extra("stream", kind, video),
                        )),
                    )
                } else if args.is_empty() {
                    (None, None)
                } else {
                    return false;
                };
                let title = stream.name.clone().unwrap_or_else(|| "Video".into());
                self.play(selection(stream, meta, source), title);
            }
            _ => return false,
        }
        true
    }

    fn installed_link(&self, raw: &str) -> Option<Url> {
        let url = Url::parse(raw).ok()?;
        self.core
            .read()
            .ctx
            .profile
            .addons
            .iter()
            .any(|a| a.transport_url == url)
            .then_some(url)
    }

    pub(crate) fn torrent(&mut self, args: CreateTorrentArgs) {
        self.cancel_service_playback();
        if self.needs_local_service() {
            self.request_service(crate::ui::service::ServiceRequest::Torrent(args));
            return;
        }
        self.open_torrent(args);
    }

    pub(crate) fn open_torrent(&mut self, args: CreateTorrentArgs) {
        self.torrent_pending = true;
        self.core.send(
            Field::Server,
            Action::StreamingServer(ActionStreamingServer::CreateTorrent(args)),
        );
        self.tell("Opening torrent…");
    }

    pub(crate) fn poll_torrent(&mut self) -> bool {
        if !self.torrent_pending {
            return false;
        }
        let result = {
            self.core
                .read()
                .server
                .torrent
                .as_ref()
                .map(|(_, status)| status.clone())
        };
        match result {
            Some(Loadable::Loading) => return false,
            Some(Loadable::Ready(path)) => {
                self.toast = None;
                self.go(Page::details(&path.r#type, &path.id, None));
            }
            _ => {
                self.tell("Could not open the torrent. Check Stremio Service and the link or file.")
            }
        }
        self.torrent_pending = false;
        true
    }

    pub(crate) fn pick_video(&mut self, tx: &mut Tx) {
        tx.open_files(
            FileDialogOptions::new().filter(
                "Videos, subtitles and torrents",
                &[
                    "mp4", "mkv", "mov", "webm", "avi", "m4v", "m3u8", "ts", "flv", "mpg",
                    "torrent", "srt", "ass", "ssa", "vtt", "sup", "sub",
                ],
            ),
            |s: &mut State, answer, tx| match answer {
                Ok(Some(paths)) => s.open_files(&paths, tx),
                Err(_) => s.tell("Cannot open the desktop file picker."),
                _ => {}
            },
        );
    }

    // Rune independently routes scheme:// links and file: URIs. Raw launch
    // arguments cover desktop launchers that supply paths and magnet:? links.
    pub(crate) fn open_args(&mut self, launch: rune::LaunchArgs) {
        let mut paths = Vec::new();
        for value in launch.args() {
            let text = value.to_string_lossy();
            if text.starts_with('-') {
                continue;
            }
            if text
                .get(..8)
                .is_some_and(|s| s.eq_ignore_ascii_case("magnet:?"))
            {
                self.open_link(&text);
                return;
            }
            if text.contains("://") || text.starts_with("file:") {
                continue;
            }
            let path = launch
                .cwd()
                .map_or_else(|| PathBuf::from(value), |dir| dir.join(value));
            if path.is_file() {
                paths.push(path);
            }
        }
        if !paths.is_empty() {
            self.desktop_files(&paths);
        }
    }

    pub(crate) fn open_files(&mut self, paths: &[PathBuf], _: &mut Tx) {
        self.desktop_files(paths);
    }

    pub(crate) fn desktop_files(&mut self, paths: &[PathBuf]) {
        if self.session.locked || self.account.waiting {
            self.session.launch = Some(crate::account::Launch::Files(paths.to_vec()));
            return;
        }
        let mut videos = Vec::new();
        let mut subtitles = Vec::new();
        for path in paths
            .iter()
            .filter_map(|p| p.canonicalize().ok())
            .filter(|p| p.is_file())
        {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            match ext.as_str() {
                "srt" | "ass" | "ssa" | "vtt" | "sup" | "sub" => subtitles.push(path),
                "torrent" => {
                    if paths.len() != 1 {
                        self.tell("Open one torrent at a time.");
                        return;
                    }
                    match path
                        .metadata()
                        .ok()
                        .filter(|m| m.len() <= 16 * 1024 * 1024)
                        .and_then(|_| std::fs::read(&path).ok())
                    {
                        Some(bytes) => self.torrent(CreateTorrentArgs::File(bytes)),
                        None => self.tell("Cannot read torrent file."),
                    }
                    return;
                }
                _ => videos.push(path),
            }
        }
        if !videos.is_empty() {
            self.play_files(&videos, &subtitles);
        } else if let Some(path) = subtitles.first() {
            if self.playing.is_some() {
                self.open_subtitle(path);
            } else {
                self.tell("Open a video before adding subtitles.");
            }
        } else {
            self.tell("Cannot open this file.");
        }
    }
}

fn youtube_id(url: &Url) -> Option<String> {
    if !web(url) {
        return None;
    }
    let id = match url.host_str()? {
        "youtu.be" => parts(url).first()?.clone(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" => match parts(url).as_slice() {
            [kind, id] if matches!(kind.as_str(), "shorts" | "live" | "embed") => id.clone(),
            [page] if matches!(page.as_str(), "" | "watch") => {
                url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned()
            }
            _ => return None,
        },
        _ => return None,
    };
    valid_youtube_id(&id).then_some(id)
}

fn valid_youtube_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

// Keep the add-on's URL in Core for matching the last used stream. Only the
// playback request to Stremio Service needs a watch page converted to ytId.
pub(crate) fn service_stream(stream: &Stream) -> std::borrow::Cow<'_, Stream> {
    let mut request = std::borrow::Cow::Borrowed(stream);
    if let StreamSource::Url { url } = &stream.source
        && let Some(yt_id) = youtube_id(url)
    {
        request.to_mut().source = StreamSource::YouTube { yt_id };
    }
    request
}

pub(crate) fn youtube_watch_url(stream: &Stream) -> Option<Url> {
    let stream = service_stream(stream);
    let StreamSource::YouTube { yt_id } = &stream.source else {
        return None;
    };
    if !valid_youtube_id(yt_id) {
        return None;
    }
    let mut url = Url::parse("https://www.youtube.com/watch").unwrap();
    url.query_pairs_mut().append_pair("v", yt_id);
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use stremio_core::models::library_with_filters::Sort;

    #[test]
    fn youtube_handoff_keeps_only_the_video_id() {
        for link in [
            "https://www.youtube.com/watch?feature=shared&v=aBcD_12-345",
            "https://youtu.be/aBcD_12-345?t=23",
            "https://m.youtube.com/shorts/aBcD_12-345",
            "https://youtube.com/live/aBcD_12-345?foo=bar",
            "https://www.youtube.com/embed/aBcD_12-345",
        ] {
            let original = Stream {
                source: StreamSource::Url {
                    url: Url::parse(link).unwrap(),
                },
                ..Default::default()
            };
            assert_eq!(
                youtube_watch_url(&original).unwrap().as_str(),
                "https://www.youtube.com/watch?v=aBcD_12-345"
            );
        }
        for link in [
            "https://example.com/watch?v=aBcD_12-345",
            "https://youtu.be/not-an-id",
            "https://www.youtube.com/videoplayback?v=aBcD_12-345",
        ] {
            assert!(youtube_id(&Url::parse(link).unwrap()).is_none());
        }
        assert!(
            youtube_watch_url(&Stream {
                source: StreamSource::YouTube {
                    yt_id: "not-an-id".into()
                },
                ..Default::default()
            })
            .is_none()
        );
    }

    #[test]
    fn web_and_native_routes_preserve_nested_urls_and_unicode() {
        let link =
            Url::parse("https://web.stremio.com/#/metadetails/series/show%3A1/show%3A1%3A2%3A3")
                .unwrap();
        assert_eq!(
            parts(&internal(&link).unwrap()),
            ["metadetails", "series", "show:1", "show:1:2:3"]
        );
        let addon = Url::parse(
            "stremio:///addons/movie/https%3A%2F%2Fexample.invalid%2Fmanifest.json/Caf%C3%A9",
        )
        .unwrap();
        assert_eq!(
            parts(&addon),
            [
                "addons",
                "movie",
                "https://example.invalid/manifest.json",
                "Café"
            ]
        );
        let url = Url::parse("stremio:///library/movie?sort=namereverse").unwrap();
        let req = library_request(Some("movie"), &url);
        assert_eq!(req.r#type.as_deref(), Some("movie"));
        assert_eq!(req.sort, Sort::NameReverse);
    }

    #[test]
    fn tvdb_links_go_to_search() {
        let query = |s: &str| tvdb_search(&Url::parse(s).unwrap());
        assert_eq!(
            query("https://www.thetvdb.com/series/breaking-bad/seasons/official/1").as_deref(),
            Some("breaking bad")
        );
        let old = "https://thetvdb.com/?tab=series&id=81189";
        assert_eq!(query(old).as_deref(), Some("81189"));
        for url in [
            "https://thetvdb.com/series/81189",
            "https://thetvdb.com/dereferrer/series/81189",
            "https://thetvdb.com/?tab=episode&seriesid=81189&id=125&lang=eng",
        ] {
            assert_eq!(query(url).as_deref(), Some("81189"));
        }
        assert_eq!(query("https://thetvdb.com/login?ref=other"), None);
        assert_eq!(query("https://media.invalid/series/test.mp4"), None);
    }

    #[test]
    fn accept_core_player_links_and_limit_expansion() {
        let stream: Stream =
            serde_json::from_str(r#"{"name":"Demo","url":"https://example.invalid/test.mp4"}"#)
                .unwrap();
        assert_eq!(decode_stream(&stream.encode().unwrap()).unwrap(), stream);
        assert!(decode_stream("!").is_none());
        let mut encoder = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::fast());
        let json = serde_json::json!({"name":"a".repeat(1024*1024),"url":"https://example.invalid/test.mp4"});
        encoder.write_all(json.to_string().as_bytes()).unwrap();
        let oversized = data_encoding::BASE64.encode(&encoder.finish().unwrap());
        assert!(oversized.len() < 32 * 1024);
        assert!(decode_stream(&oversized).is_none());
    }
}

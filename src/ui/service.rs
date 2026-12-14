//! Streaming server settings and the Downloads page.
mod local;

use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use rune::{Align, Color, El, TextEdit, TextStyle, Tx, col, el, row, text_input};
use stremio_core::{
    constants::STREAMING_SERVER_URL,
    models::{common::Loadable, player::Selected, streaming_server::StreamingServer},
    runtime::msg::{Action, ActionCtx, ActionStreamingServer, CreateTorrentArgs},
    types::{
        profile::Profile,
        resource::Stream,
        streaming_server::{DownloadInfo, Settings, SettingsOptionValue},
    },
};
use url::Url;

use super::{Choice, Ui, button, scroll};
use crate::{
    Page, State,
    engine::{Desktop, Field, server::Companion},
    playback::Transition,
};
use local::{Downloads, Status};

#[derive(Clone, Copy, Default, PartialEq)]
enum Filter {
    #[default]
    All,
    Running,
    Finished,
}

pub(crate) enum ServiceRequest {
    Play(Box<Selected>, String, Transition),
    Torrent(CreateTorrentArgs),
    Download(Url, String, http::HeaderMap),
}

pub(crate) struct Service {
    pending: Vec<(ServiceRequest, Instant)>,
    companion: Companion,
    url: TextEdit,
    adding: bool,
    url_error: Option<String>,
    search: TextEdit,
    filter: Filter,
    local: Option<Downloads>,
    _temp: Option<tempfile::TempDir>,
    visible: bool,
    fetched: Option<Instant>,
    checking_external: Option<std::sync::mpsc::Receiver<bool>>,
    last_checked: Option<Instant>,
}

impl Service {
    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn new(profile: &Profile) -> Self {
        Self {
            pending: Vec::new(),
            companion: Companion::new(profile),
            url: Default::default(),
            adding: false,
            url_error: None,
            search: Default::default(),
            filter: Filter::All,
            local: None,
            _temp: None,
            visible: false,
            fetched: None,
            checking_external: None,
            last_checked: None,
        }
    }
    pub(super) fn available(&self, server: &StreamingServer) -> bool {
        server.selected.transport_url == *STREAMING_SERVER_URL
            && self.companion.prepared
            && self.companion.error.is_none()
    }

    fn local(&mut self) -> &mut Downloads {
        if self.local.is_none() {
            // Headless tooling never touches the real Downloads folder.
            let (dir, manifest) = if rune::is_headless() || cfg!(test) {
                let temp = tempfile::tempdir().expect("create a temporary download folder");
                let dir = temp.path().to_owned();
                self._temp = Some(temp);
                (dir.join("Downloads"), Some(dir.join("downloads.json")))
            } else {
                let base = dirs::download_dir()
                    .or_else(dirs::home_dir)
                    .unwrap_or_else(std::env::temp_dir);
                (
                    base.join("Stremio"),
                    Some(self.companion.profile.join("downloads.json")),
                )
            };
            self.local = Some(Downloads::open(dir, manifest));
        }
        self.local.as_mut().expect("opened above")
    }
}

/// Why a signed-in account can't download, mirroring Core's own feature gate.
fn gate(profile: &Profile) -> Result<(), &'static str> {
    if profile.auth.is_none() {
        return Err("Log in to download.");
    }
    if !profile.has_feature::<Desktop>(|f| f.downloads) {
        return Err("Downloads aren't included with this account.");
    }
    Ok(())
}

/// Core sends downloader requests only with an IPC key and a reachable server.
fn server_downloads(server: &StreamingServer) -> bool {
    server.selected.transport_url == *STREAMING_SERVER_URL
        && server
            .ipc_key
            .as_deref()
            .is_some_and(|key| key != "rune-stopped")
        && server.settings.is_ready()
}

// The companion advertises a LAN address in /settings even though its listener
// is loopback-only. Keep the private download path on the selected local origin.
pub(crate) fn download_stream(server: &StreamingServer, job: &DownloadInfo) -> Option<Stream> {
    if !server_downloads(server)
        || job.status != "finished"
        || !job.id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(Stream::from((
        job,
        &server.selected.transport_url,
        server.ipc_key.as_deref()?,
    )))
}

fn server_reason(server: &StreamingServer) -> Option<&'static str> {
    match &server.settings {
        Loadable::Loading => Some("Connecting to the streaming server…"),
        Loadable::Err(_) => Some("The streaming server isn't running."),
        Loadable::Ready(_) if !server_downloads(server) => {
            Some("Start the local service from Streaming settings to use its downloader.")
        }
        Loadable::Ready(_) => None,
    }
}

/// Validates and normalizes a streaming server address typed by the user.
fn server_url(input: &str) -> Result<Url, &'static str> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Enter the server address.");
    }
    let text = if input.contains("://") {
        input.to_owned()
    } else {
        format!("http://{input}")
    };
    let mut url = Url::parse(&text).map_err(|_| "This isn't a valid address.")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Use an http:// or https:// address.");
    }
    if !url.has_host() {
        return Err("This isn't a valid address.");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Remove the user name and password from the address.");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Remove the query from the address.");
    }
    // Core joins endpoint names onto the address, which needs a trailing slash.
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn local_server(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

const GIB: f64 = 1024. * 1024. * 1024.;
const CACHE_SIZES: [Option<f64>; 8] = [
    Some(0.),
    Some(2. * GIB),
    Some(5. * GIB),
    Some(10. * GIB),
    Some(50. * GIB),
    Some(100. * GIB),
    Some(200. * GIB),
    None,
];

fn cache_label(size: Option<f64>) -> String {
    match size {
        None => "Infinite".into(),
        Some(0.) => "No caching".into(),
        Some(s) => format!("{}GiB", ((s / GIB + f64::EPSILON) * 100.).ceil() / 100.),
    }
}

/// Torrent profiles: hard limit, soft limit, handshake timeout, max connections, peers for stable, request timeout.
const TORRENT: [(&str, [f64; 6]); 4] = [
    ("Default", [3670016., 2621440., 20000., 55., 5., 4000.]),
    ("Soft", [1677721.6, 1677721.6, 20000., 35., 5., 4000.]),
    ("Fast", [39321600., 4194304., 20000., 200., 10., 4000.]),
    (
        "Ultra fast",
        [78643200., 8388608., 25000., 400., 10., 6000.],
    ),
];

fn torrent_values(s: &Settings) -> [f64; 6] {
    [
        s.bt_download_speed_hard_limit,
        s.bt_download_speed_soft_limit,
        s.bt_handshake_timeout as f64,
        s.bt_max_connections as f64,
        s.bt_min_peers_for_stable as f64,
        s.bt_request_timeout as f64,
    ]
}

fn with_torrent(mut s: Settings, v: [f64; 6]) -> Settings {
    s.bt_download_speed_hard_limit = v[0];
    s.bt_download_speed_soft_limit = v[1];
    s.bt_handshake_timeout = v[2] as u64;
    s.bt_max_connections = v[3] as u64;
    s.bt_min_peers_for_stable = v[4] as u64;
    s.bt_request_timeout = v[5] as u64;
    s
}

fn torrent_label(s: &Settings) -> &'static str {
    let values = torrent_values(s);
    TORRENT
        .iter()
        .find(|(_, v)| *v == values)
        .map_or("Custom", |(name, _)| name)
}

/// Sizes the way Stremio shows them (1024-based, up to two decimals).
pub(super) fn bytes(n: u64) -> String {
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024. && unit < 4 {
        value /= 1024.;
        unit += 1;
    }
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text}{}", ["B", "KB", "MB", "GB", "TB"][unit])
}

type Act = Rc<dyn Fn(&mut State, &mut Tx)>;

struct Item {
    key: String,
    title: String,
    status: Status,
    downloaded: u64,
    total: Option<u64>,
    progress: f64,
    speed: u64,
    pause: Option<Act>,
    resume: Option<Act>,
    play: Option<Act>,
    folder: Option<Act>,
    remove: Vec<Choice>,
}

fn act(f: impl Fn(&mut State) + 'static) -> Option<Act> {
    Some(Rc::new(move |s, _| f(s)))
}

fn update_server(s: &mut State, change: impl FnOnce(Settings) -> Settings) {
    let settings = s.core.read().server.settings.ready().cloned();
    if let Some(settings) = settings {
        s.core.send(
            Field::Server,
            Action::StreamingServer(ActionStreamingServer::UpdateSettings(change(settings))),
        );
    }
}

fn select_server(s: &mut State, url: Url) {
    let mut settings = s.core.read().ctx.profile.settings.clone();
    if settings.streaming_server_url != url {
        settings.streaming_server_url = url;
        s.core.account(ActionCtx::UpdateSettings(settings));
    }
}

fn reload(s: &mut State) {
    s.core.send(
        Field::Server,
        Action::StreamingServer(ActionStreamingServer::Reload),
    );
}

impl State {
    pub(crate) fn needs_local_service(&mut self) -> bool {
        // The child may have exited since the last timer tick.
        self.poll_companion();
        let model = self.core.read();
        let server = &model.server;
        server.selected.transport_url == *STREAMING_SERVER_URL
            && (!server.settings.is_ready() || !self.service.companion.running())
            && (self.service.companion.prepared || self.service.companion.starting())
    }

    pub(crate) fn cancel_service_playback(&mut self) {
        // Downloads belong to the profile. They outlive the page where
        // the user requested them, even before the service has started.
        let pending = &mut self.service.pending;
        if !pending.is_empty() {
            pending.retain(|(request, _)| matches!(request, ServiceRequest::Download(..)));
            if pending.is_empty() {
                self.toast = None;
            }
        }
        self.torrent_pending = false;
    }

    fn cancel_service_request(&mut self) {
        if !self.service.pending.is_empty() {
            self.service.pending.clear();
            self.toast = None;
        }
        self.torrent_pending = false;
    }

    pub(crate) fn request_service(&mut self, request: ServiceRequest) {
        if let ServiceRequest::Download(url, ..) = &request
            && self.service.pending.iter().any(
                |(other, _)| matches!(other, ServiceRequest::Download(queued, ..) if queued == url),
            )
        {
            self.tell("Download already queued");
            return;
        }
        self.service.pending.push((request, Instant::now()));
        if self.service.pending.len() > 1 {
            return;
        }
        if !self.core.read().server.settings.is_ready() {
            self.tell("Starting Stremio Service…");
        }
        self.service.companion.error = None;
        // Check again in case an independent server came up after startup.
        if !self.service.companion.starting()
            && !matches!(self.core.read().server.settings, Loadable::Loading)
        {
            reload(self);
        }
        (self.wake)();
    }

    fn poll_request(&mut self, tx: &mut Tx) -> bool {
        let Some((_, since)) = self.service.pending.first() else {
            return false;
        };
        let (local, loading, ready) = {
            let model = self.core.read();
            let server = &model.server;
            (
                server.selected.transport_url == *STREAMING_SERVER_URL,
                matches!(server.settings, Loadable::Loading),
                server.settings.is_ready(),
            )
        };
        if !local || self.session.locked {
            self.cancel_service_request();
        } else if ready {
            self.toast = None;
            for (request, _) in std::mem::take(&mut self.service.pending) {
                match request {
                    ServiceRequest::Torrent(args) => self.open_torrent(args),
                    ServiceRequest::Download(url, title, headers) => {
                        self.begin_download(url, title, headers)
                    }
                    ServiceRequest::Play(selected, title, transition) => {
                        self.play_serviced(*selected, title, None, transition)
                    }
                }
            }
        } else if since.elapsed() > Duration::from_secs(25)
            || (!loading && self.service.companion.running())
        {
            self.cancel_service_request();
            self.tell("Cannot connect to Stremio Service. Check Settings → Streaming.");
        } else {
            if !loading && !self.service.companion.starting() {
                self.service.companion.start(false, self.wake.clone());
            }
            tx.wake_after(Duration::from_millis(250));
            return false;
        }
        true
    }

    pub(crate) fn auto_service(&mut self) {
        if self.service.companion.automatic
            && self.core.read().server.selected.transport_url == *STREAMING_SERVER_URL
        {
            self.service.companion.start(false, self.wake.clone());
        }
    }

    fn clear_downloader(&self) {
        if self.core.read().server.ipc_key.is_some() {
            self.core.send(
                Field::Server,
                Action::StreamingServer(ActionStreamingServer::SetIpcKey("rune-stopped".into())),
            );
        }
    }

    fn stop_service(&mut self) {
        self.cancel_service_request();
        self.clear_downloader();
        self.service.companion.stop();
        reload(self);
    }

    pub(crate) fn reset_service(&mut self) {
        self.cancel_service_request();
        self.clear_downloader();
        self.service = Service::new(&self.core.read().ctx.profile);
        reload(self);
        self.auto_service();
    }

    fn add_streaming_url(&mut self) {
        match server_url(&self.service.url.text) {
            Err(e) => self.service.url_error = Some(e.into()),
            Ok(url)
                if self
                    .core
                    .read()
                    .ctx
                    .streaming_server_urls
                    .items
                    .contains_key(&url) =>
            {
                self.service.url_error = Some("This address is already in the list.".into());
            }
            Ok(url) => {
                self.core.account(ActionCtx::AddServerUrl(url));
                self.service.url.clear();
                self.service.adding = false;
                self.service.url_error = None;
                self.tell("Server address added");
            }
        }
    }

    fn poll_companion(&mut self) -> bool {
        if let Some(result) = self.service.companion.poll() {
            match result {
                Ok(key) => {
                    self.core.send(
                        Field::Server,
                        Action::StreamingServer(ActionStreamingServer::SetIpcKey(key)),
                    );
                    self.tell("Local streaming service started");
                }
                Err(message) => {
                    self.cancel_service_request();
                    self.clear_downloader();
                    self.tell(message);
                }
            }
            reload(self);
            return true;
        }
        false
    }

    // An independently started server has no child handle to monitor. While
    // its status is on screen, check the loopback listener without resetting
    // settings menus. Ask Core for a full refresh only if the listener left.
    fn check_external_service(&mut self, tx: &mut Tx) -> bool {
        let watch = matches!(
            self.page,
            Page::Settings(Some(super::settings::Tab::Streaming))
        ) && !self.service.companion.running()
            && !self.service.companion.starting()
            && self.service.pending.is_empty()
            && {
                let model = self.core.read();
                model.server.selected.transport_url == *STREAMING_SERVER_URL
                    && model.server.settings.is_ready()
            };
        if !watch {
            self.service.checking_external = None;
            self.service.last_checked = None;
            return false;
        }
        if let Some(check) = &self.service.checking_external {
            match check.try_recv() {
                Ok(false) => {
                    self.service.checking_external = None;
                    reload(self);
                    return true;
                }
                Ok(true) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.service.checking_external = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            }
        }
        let interval = Duration::from_secs(3);
        let remaining = self.service.last_checked.map_or(Duration::ZERO, |time| {
            interval.saturating_sub(time.elapsed())
        });
        if !remaining.is_zero() {
            tx.wake_after(remaining);
            return false;
        }
        let (send, check) = std::sync::mpsc::channel();
        self.service.checking_external = Some(check);
        self.service.last_checked = Some(Instant::now());
        let wake = self.wake.clone();
        crate::engine::IO.spawn(async move {
            let port = STREAMING_SERVER_URL.port_or_known_default().unwrap();
            let online = matches!(
                tokio::time::timeout(
                    Duration::from_secs(2),
                    tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
                )
                .await,
                Ok(Ok(_))
            );
            if send.send(online).is_ok() {
                wake();
            }
        });
        false
    }

    pub(crate) fn poll_service(&mut self, tx: &mut Tx) -> bool {
        let mut changed = self.poll_companion();
        changed |= self.check_external_service(tx);
        changed |= self.poll_request(tx);
        if self.service.companion.running() {
            tx.wake_after(Duration::from_secs(3));
        }
        let (allowed, server, running) = {
            let m = self.core.read();
            let downloads = match &m.server.downloads {
                Some(Loadable::Ready(d)) => d.as_slice(),
                _ => &[],
            };
            (
                gate(&m.ctx.profile).is_ok(),
                server_downloads(&m.server),
                downloads.iter().any(|d| d.status == "running"),
            )
        };
        let on_page = self.page == Page::Downloads;
        if on_page && allowed && self.service.local.is_none() {
            self.service.local();
            changed = true;
        }
        if let Some(list) = &mut self.service.local {
            // Losing the account or its downloads feature stops transfers it started.
            if !allowed && list.active() {
                list.pause_all();
            }
            let (updated, notices) = list.poll();
            changed |= updated;
            if list.active() {
                tx.wake_after(Duration::from_millis(500));
            }
            if let Some(notice) = notices.into_iter().last() {
                self.tell(notice);
                changed = true;
            }
        }
        if on_page && allowed && server {
            let due = !self.service.visible
                || running
                    && self
                        .service
                        .fetched
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
            if due {
                self.service.fetched = Some(Instant::now());
                self.core.send(
                    Field::Server,
                    Action::StreamingServer(ActionStreamingServer::GetDownloads),
                );
            }
            if running {
                tx.wake_after(Duration::from_secs(1));
            }
        }
        self.service.visible = on_page;
        changed
    }

    /// Start a download from the stream list or the player.
    pub(crate) fn download_media(&mut self, url: Url, title: String, headers: http::HeaderMap) {
        if let Err(message) = {
            let model = self.core.read();
            gate(&model.ctx.profile)
        } {
            return self.tell(message);
        }
        if url.origin() == STREAMING_SERVER_URL.origin() && self.needs_local_service() {
            self.request_service(ServiceRequest::Download(url, title, headers));
            return;
        }
        self.begin_download(url, title, headers);
    }

    fn begin_download(&mut self, url: Url, title: String, headers: http::HeaderMap) {
        let (allowed, server) = {
            let m = self.core.read();
            (gate(&m.ctx.profile), server_downloads(&m.server))
        };
        if let Err(message) = allowed {
            return self.tell(message);
        }
        if server && headers.is_empty() {
            // Core puts the address into the query unescaped.
            let encoded = percent_encoding::utf8_percent_encode(
                url.as_str(),
                percent_encoding::NON_ALPHANUMERIC,
            )
            .to_string();
            self.core.send(
                Field::Server,
                Action::StreamingServer(ActionStreamingServer::AddDownload(encoded)),
            );
            return;
        }
        if !matches!(url.scheme(), "http" | "https") {
            return self.tell("This stream can only be downloaded by the streaming server, which isn't available.");
        }
        match self.service.local().add_with_headers(url, title, headers) {
            Ok(_) => self.tell("Download started"),
            Err(message) => self.tell(message),
        }
    }
}

impl Choice {
    pub(super) fn download(url: Url, title: String, stream: &Stream) -> Self {
        let headers = crate::playback::stream_headers(stream);
        Choice::new("Download", move |s| match &headers {
            Ok(headers) => s.download_media(url.clone(), title.clone(), headers.clone()),
            Err(message) => s.tell(*message),
        })
    }
}

impl Ui<'_> {
    fn srv_group(&self, title: &str, body: El) -> El {
        col()
            .key(format!("service-{title}"))
            .w_full()
            .child(
                self.label(title, 1.05, 600.)
                    .min_h(2. * self.u)
                    .align_y(Align::Center)
                    .mb(0.65 * self.u),
            )
            .child(body)
    }

    fn srv_card(&self) -> El {
        col().w_full().radius(1.25 * self.u).fill(self.c.surface)
    }

    fn srv_row(&self, label: &str, control: El) -> El {
        row()
            .w_full()
            .min_h(4.25 * self.u)
            .px(1.25 * self.u)
            .py(0.75 * self.u)
            .gap(1.5 * self.u)
            .center_y()
            .child(self.label(label, 1., 500.).grow(1.).shrink().wrap())
            .child(control)
    }

    fn srv_select(&self, anchor: &str, label: &str, choices: Vec<Choice>, disabled: bool) -> El {
        let choices = if disabled { Vec::new() } else { choices };
        let control = self
            .dropdown(anchor, label, choices)
            .w(18. * self.u)
            .disabled(disabled);
        if disabled {
            control.opacity(0.5)
        } else {
            control
        }
    }

    fn srv_action(&self, key: &str, icon: &'static str, label: &str, accent: bool) -> El {
        let u = self.u;
        button(self.tr(label))
            .key(key.to_owned())
            .h(2.6 * u)
            .px(1.65 * u)
            .gap(0.5 * u)
            .radius(1.5 * u)
            .fill(if accent { self.c.green } else { self.c.surface })
            .border(2., Color::srgb(0).alpha(0.))
            .hover_border(self.c.fg)
            .child(self.icon(icon, 1., self.c.fg))
            .child(self.label(label, 1., 500.))
    }

    pub(super) fn streaming_settings(&self) -> El {
        let (u, m) = (self.u, self.m);
        let server = &m.server;
        let selected = &m.ctx.profile.settings.streaming_server_url;
        let mut page = col()
            .key("streaming-settings")
            .w_full()
            .gap(2. * u)
            .pb(2. * u);

        // Server addresses
        let mut urls: Vec<&Url> = m.ctx.streaming_server_urls.items.keys().collect();
        urls.sort_by_key(|url| (*url != &*STREAMING_SERVER_URL, url.as_str().to_owned()));
        let mut list = col().w_full().gap(u).py(1.5 * u);
        for (i, url) in urls.into_iter().enumerate() {
            let chosen = url == selected;
            let mut dot = el()
                .size(1.75 * u, 1.75 * u)
                .radius(u)
                .border(0.2 * u, self.c.faint)
                .center();
            if chosen {
                dot = dot.child(el().size(0.95 * u, 0.95 * u).radius(u).fill(self.c.accent));
            }
            let pick = url.clone();
            let mut line = row()
                .key(format!("server-url-{i}"))
                .w_full()
                .h(3.5 * u)
                .px(1.65 * u)
                .gap(u)
                .center_y()
                .radius(2.5 * u)
                .fill(self.c.surface)
                .border(2., Color::srgb(0).alpha(0.))
                .hover_border(self.c.surface)
                .child(
                    button(url.as_str())
                        .role("radio")
                        .checked(chosen)
                        .gap(u)
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .justify_start()
                        .child(dot)
                        .child(self.txt(url.as_str(), 1., 400.).truncate().shrink())
                        .on_press(move |s: &mut State| select_server(s, pick.clone())),
                );
            if chosen {
                let (color, label) = match &server.settings {
                    Loadable::Ready(_) => (self.c.green, "Online"),
                    Loadable::Err(_) => (self.c.danger, "Error"),
                    Loadable::Loading => (self.c.muted, "Connecting…"),
                };
                line = line.child(
                    row()
                        .key("server-status")
                        .mr(if url == &*STREAMING_SERVER_URL {
                            4. * u
                        } else {
                            0.5 * u
                        })
                        .gap(0.5 * u)
                        .center_y()
                        .child(el().size(0.75 * u, 0.75 * u).radius(u).fill(color))
                        .child(self.label(label, 1., 400.)),
                );
            }
            if url != &*STREAMING_SERVER_URL {
                let (gone, was_selected) = (url.clone(), chosen);
                line = line.child(
                    self.icon_button("bin", "Remove address")
                        .key(format!("server-url-remove-{i}"))
                        .on_press(move |s: &mut State| {
                            s.core.account(ActionCtx::DeleteServerUrl(gone.clone()));
                            if was_selected {
                                select_server(s, STREAMING_SERVER_URL.clone());
                            }
                        }),
                );
            }
            list = list.child(line);
        }
        if self.s.service.adding {
            let input = self
                .field(
                    text_input(&self.s.service.url, TextStyle::new(u, 400.))
                        .single_line()
                        .on_edit(|s: &mut State| {
                            s.service.url_error = None;
                            &mut s.service.url
                        })
                        .on_submit(|s: &mut State, _| s.add_streaming_url()),
                    "server-url-input",
                    "http://127.0.0.1:11470",
                )
                .grow(1.)
                .shrink()
                .radius(2. * u);
            list = list.child(
                row()
                    .w_full()
                    .gap(u)
                    .center_y()
                    .child(input)
                    .child(
                        self.icon_button("checkmark", "Add address")
                            .key("server-url-save")
                            .on_press(State::add_streaming_url),
                    )
                    .child(
                        self.icon_button("close", "Cancel")
                            .key("server-url-cancel")
                            .on_press(|s: &mut State| {
                                s.service.adding = false;
                                s.service.url.clear();
                                s.service.url_error = None;
                            }),
                    ),
            );
            if let Some(error) = &self.s.service.url_error {
                list = list.child(
                    self.txt(error, 0.9, 500.)
                        .color(self.c.danger)
                        .role("alert"),
                );
            }
        }
        let header = row()
            .w_full()
            .px(3. * u)
            .justify_between()
            .child(self.label("URL", 1., 400.).color(self.c.muted))
            .child(
                self.label("Status", 1., 400.)
                    .color(self.c.muted)
                    .mr(3. * u),
            );
        let footer = row()
            .w_full()
            .justify_between()
            .child(
                self.srv_action("server-url-add", "add", "Add URL", true)
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.service.adding = true;
                        tx.focus("server-url-input", false);
                    }),
            )
            .child(
                self.srv_action("server-reload", "reset", "Reload", false)
                    .on_press(reload),
            );
        page = page.child(
            self.srv_group(
                "Streaming server",
                self.srv_card()
                    .padding(1.25 * u)
                    .child(header)
                    .child(list)
                    .child(footer),
            ),
        );

        if matches!(server.settings, Loadable::Err(_)) {
            let notice = col().grow(1.).w(0.).gap(0.15 * u)
                .child(self.label("Can't reach this streaming server", 1., 400.)
                    .min_h(1.4 * u).wrap())
                .child(self.paragraph(self.tr("Its cache, torrent and transcoding options appear when it is online. Start it, or select another URL above."), 0.875, 1.27)
                    .color(self.c.muted));
            page = page.child(
                self.srv_card().key("server-offline").child(
                    row()
                        .w_full()
                        .padding(1.25 * u)
                        .gap(0.9 * u)
                        .items_start()
                        .child(self.icon("warning", 1.5, self.c.muted))
                        .child(notice),
                ),
            );
        }

        let companion = &self.s.service.companion;
        if companion.running()
            || companion.starting()
            || selected == &*STREAMING_SERVER_URL && !server.settings.is_ready()
        {
            let label = if companion.running() {
                "Stop service"
            } else if companion.starting() {
                "Starting…"
            } else if companion.prepared {
                "Start service"
            } else {
                "Download and start"
            };
            let mut body=self.srv_card().padding(1.25*u).gap(u)
                .child(row().w_full().center_y().gap(u)
                    .child(self.txt(if companion.running(){"Stremio Service runs on this computer until you close Rune."}else if companion.prepared {"Stremio Service starts when a stream needs it. You can also start it here."}else{"Run Stremio Service on this computer for torrents and other streams. Requires Node.js and FFmpeg."},0.95,400.).wrap().grow(1.).shrink().color(self.c.muted))
                    .child(self.pill(label).key("local-service").disabled(companion.starting()).fill(self.c.accent)
                        .on_press(|s:&mut State|{
                            if s.service.companion.running(){s.stop_service();}
                            else{s.service.companion.start(true,s.wake.clone());}
                        })));
            if companion.prepared {
                body = body.child(
                    self.checkbox("Start service with Stremio Rune", companion.automatic)
                        .key("auto-service")
                        .on_press(|s: &mut State| {
                            s.service.companion.auto(!s.service.companion.automatic)
                        }),
                );
            }
            if let Some(error) = companion.error {
                body = body.child(self.txt(error, 0.95, 400.).color(self.c.danger).wrap());
            }
            page = page.child(self.srv_group("Local service", body));
        }

        if let Some(remote) = &server.remote_url {
            let link = remote.to_string();
            page = page.child(
                self.srv_group(
                    "Remote access",
                    self.srv_card().child(
                        self.srv_row(
                            "Remote URL",
                            self.pill("Copy").key("remote-copy").on_press(
                                move |s: &mut State, tx: &mut Tx| {
                                    tx.copy(link.clone());
                                    s.tell("Remote URL copied");
                                },
                            ),
                        )
                        .child(
                            self.txt(remote.as_str(), 0.9, 400.)
                                .color(self.c.muted)
                                .px(1.25 * u)
                                .pb(u)
                                .truncate(),
                        ),
                    ),
                ),
            );
        }

        if let Loadable::Ready(settings) = &server.settings {
            page = page.child(self.srv_options(settings));
        }
        page
    }

    fn srv_options(&self, settings: &Settings) -> El {
        let (u, server) = (self.u, &self.m.server);
        let busy = matches!(server.cache_root_update, Some(Loadable::Loading));
        let mut card = self.srv_card();
        if self.m.ctx.profile.auth.is_some()
            && let Loadable::Ready(network) = &server.network_info
        {
            let mut choices = vec![
                Choice::new("Disabled", |s| {
                    update_server(s, |mut v| {
                        v.remote_https = None;
                        v
                    })
                })
                .checked(settings.remote_https.is_none()),
            ];
            for address in &network.available_interfaces {
                let a = address.clone();
                choices.push(
                    Choice::new(address.clone(), move |s| {
                        let a = a.clone();
                        update_server(s, move |mut v| {
                            v.remote_https = Some(a);
                            v
                        })
                    })
                    .checked(settings.remote_https.as_ref() == Some(address)),
                );
            }
            card = card.child(self.srv_row(
                "HTTPS endpoint",
                self.srv_select(
                    "server-https",
                    settings.remote_https.as_deref().unwrap_or("Disabled"),
                    choices,
                    busy,
                ),
            ));
        }
        let sizes = CACHE_SIZES
            .iter()
            .map(|&size| {
                Choice::new(cache_label(size), move |s| {
                    update_server(s, move |mut v| {
                        v.cache_size = size;
                        v
                    })
                })
                .checked(settings.cache_size == size)
            })
            .collect();
        card = card.child(self.srv_row(
            "Cache size",
            self.srv_select(
                "server-cache",
                &cache_label(settings.cache_size),
                sizes,
                busy,
            ),
        ));
        let roots: Vec<_> = server
            .settings_options
            .iter()
            .find(|o| o.id == "cacheRoot")
            .map(|o| {
                o.selections
                    .iter()
                    .filter_map(|c| match &c.val {
                        SettingsOptionValue::String(v) => Some((c.name.clone(), v.clone())),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !roots.is_empty() && local_server(&server.selected.transport_url) {
            let current = roots
                .iter()
                .find(|(_, v)| *v == settings.cache_root)
                .map_or(settings.cache_root.clone(), |(n, _)| n.clone());
            let transport = server.selected.transport_url.clone();
            let choices = roots
                .into_iter()
                .map(|(name, value)| {
                    let (t, picked) = (transport.clone(), value.clone());
                    Choice::new(name, move |s| {
                        s.core.send(
                            Field::Server,
                            Action::StreamingServer(ActionStreamingServer::UpdateCacheRoot {
                                transport_url: t.clone(),
                                cache_root: picked.clone(),
                            }),
                        )
                    })
                    .checked(value == settings.cache_root)
                })
                .collect();
            let mut control = col().items_end().gap(0.5 * u).child(
                self.srv_select("server-cache-root", &current, choices, busy)
                    .help(settings.cache_root.clone()),
            );
            if let Some(Loadable::Err(e)) = &server.cache_root_update {
                control = control.child(
                    self.txt(e.message(), 0.9, 400.)
                        .color(self.c.danger)
                        .max_w(18. * u)
                        .wrap()
                        .role("alert"),
                );
            }
            card = card.child(self.srv_row("Caching drive", control));
        }
        let mut profiles: Vec<_> = TORRENT
            .iter()
            .map(|&(name, values)| {
                Choice::new(name, move |s| {
                    update_server(s, move |v| with_torrent(v, values))
                })
                .checked(torrent_values(settings) == values)
            })
            .collect();
        let current = torrent_label(settings);
        if current == "Custom" {
            profiles.push(Choice::new("Custom", |_| {}).checked(true));
        }
        card = card.child(self.srv_row(
            "Torrent profile",
            self.srv_select("server-torrent", current, profiles, busy),
        ));
        if let Loadable::Ready(device) = &server.device_info {
            let mut choices = vec![
                Choice::new("Disabled", |s| {
                    update_server(s, |mut v| {
                        v.transcode_profile = None;
                        v
                    })
                })
                .checked(settings.transcode_profile.is_none()),
            ];
            for name in &device.available_hardware_accelerations {
                let n = name.clone();
                choices.push(
                    Choice::new(name.clone(), move |s| {
                        let n = n.clone();
                        update_server(s, move |mut v| {
                            v.transcode_profile = Some(n);
                            v
                        })
                    })
                    .checked(settings.transcode_profile.as_ref() == Some(name)),
                );
            }
            card = card.child(self.srv_row(
                "Transcoding profile",
                self.srv_select(
                    "server-transcode",
                    settings.transcode_profile.as_deref().unwrap_or("Disabled"),
                    choices,
                    busy,
                ),
            ));
        }
        let title = if server.remote_url.is_some() {
            "Server options (also apply to remote access)"
        } else {
            "Server options"
        };
        self.srv_group(title, card).key("server-options")
    }

    pub(super) fn downloads(&self) -> El {
        let (u, m) = (self.u, self.m);
        if let Err(reason) = gate(&m.ctx.profile) {
            return self.dl_placeholder(reason, m.ctx.profile.auth.is_none());
        }
        let service = &self.s.service;
        let chips = [
            (Filter::All, "All"),
            (Filter::Running, "In progress"),
            (Filter::Finished, "Downloaded"),
        ];
        let mut header = row().w_full().gap(1.5 * u).padding(1.5 * u).center_y();
        let mut choices = row().gap(u).grow(1.).shrink().min_w(0.);
        for (filter, label) in chips {
            let active = service.filter == filter;
            choices = choices.child(
                button(self.tr(label))
                    .key(format!(
                        "downloads-filter-{}",
                        label.to_lowercase().replace(' ', "-")
                    ))
                    .role("radio")
                    .checked(active)
                    .h(3. * u)
                    .px(1.5 * u)
                    .radius(1.5 * u)
                    .fill(if active {
                        self.c.accent
                    } else {
                        self.c.surface
                    })
                    .hover(self.c.hover)
                    .child(self.label(label, 1., 500.))
                    .on_press(move |s: &mut State| s.service.filter = filter),
            );
        }
        header = header.child(choices).child(
            row()
                .w(20. * u)
                .h(3.25 * u)
                .radius(3. * u)
                .fill(self.c.surface)
                .px(1.55 * u)
                .gap(u)
                .center_y()
                .child(
                    text_input(&service.search, TextStyle::new(u, 400.))
                        .key("downloads-search")
                        .single_line()
                        .role("searchbox")
                        .label(self.tr("Search downloads"))
                        .placeholder(self.tr("Search downloads"), self.c.muted)
                        .grow(1.)
                        .h_full()
                        .align_y(Align::Center)
                        .color(self.c.fg)
                        .on_edit(|s: &mut State| &mut s.service.search),
                )
                .child(self.icon("search", 1.5, self.c.muted)),
        );

        let mut items = if server_downloads(&m.server) && service.companion.running() {
            self.dl_server_items()
        } else {
            Vec::new()
        };
        if let Some(list) = &service.local {
            items.extend(
                list.items
                    .iter()
                    .rev()
                    .map(|d| self.dl_local_item(d, &list.dir)),
            );
        }
        let query = service.search.text.trim().to_lowercase();
        items.retain(|item| {
            if !query.is_empty() {
                item.title.to_lowercase().contains(&query)
            } else {
                match service.filter {
                    Filter::All => true,
                    Filter::Running => matches!(item.status, Status::Running | Status::Paused),
                    Filter::Finished => item.status == Status::Finished,
                }
            }
        });

        let mut content = scroll("downloads-list")
            .px(1.5 * u)
            .pb(1.5 * u)
            .gap(1.5 * u)
            .items_center();
        if let Some(reason) = server_reason(&m.server) {
            content = content.child(
                row()
                    .key("downloads-server-status")
                    .w_full()
                    .padding(u)
                    .px(1.5 * u)
                    .gap(u)
                    .center_y()
                    .radius(0.75 * u)
                    .fill(self.c.surface)
                    .child(self.icon("warning", 1.3, self.c.muted))
                    .child(
                        self.txt(
                            format!(
                                "{reason} Direct downloads save to {}.",
                                service.local.as_ref().map_or(
                                    "your Downloads folder".into(),
                                    |l| l.dir.display().to_string()
                                )
                            ),
                            0.95,
                            400.,
                        )
                        .color(self.c.muted)
                        .wrap()
                        .grow(1.)
                        .shrink(),
                    )
                    .child(self.pill("Reload").key("downloads-reload").on_press(reload)),
            );
        }
        if items.is_empty() {
            content = content.child(
                self.txt(
                    if query.is_empty() {
                        "No downloads yet"
                    } else {
                        "No downloads match your search"
                    },
                    1.5,
                    400.,
                )
                .color(self.c.muted)
                .py(1.5 * u),
            );
        }
        for item in items {
            content = content.child(self.dl_row(item));
        }
        col()
            .key("downloads")
            .w_full()
            .h_full()
            .child(header)
            .child(content)
    }

    fn dl_placeholder(&self, reason: &str, login: bool) -> El {
        self.account_prompt(
            "downloads",
            if login {
                "You're not logged in"
            } else {
                reason
            },
            "empty.png",
            [
                ("movies-outline", "Guest accounts can access download links"),
                (
                    "download",
                    "Downloads lists are available for supporters accounts",
                ),
            ],
            login,
        )
    }

    fn dl_server_items(&self) -> Vec<Item> {
        let server = &self.m.server;
        let Some(Loadable::Ready(downloads)) = &server.downloads else {
            return Vec::new();
        };
        downloads
            .iter()
            .map(|d| {
                let title = d
                    .file_name
                    .as_deref()
                    .map(|n| {
                        percent_encoding::percent_decode_str(n)
                            .decode_utf8_lossy()
                            .into_owned()
                    })
                    .unwrap_or_else(|| "Loading…".into());
                let status = match (&d.error, d.status.as_str()) {
                    (Some(e), _) => Status::Failed(e.clone()),
                    (_, "running") => Status::Running,
                    (_, "finished") => Status::Finished,
                    _ => Status::Paused,
                };
                let send = |a: fn(String) -> ActionStreamingServer| {
                    let id = d.id.clone();
                    act(move |s| {
                        s.core
                            .send(Field::Server, Action::StreamingServer(a(id.clone())))
                    })
                };
                let play = download_stream(server, d).and_then(|stream| {
                    let title = title.clone();
                    act(move |s| {
                        s.play(
                            crate::playback::selection(stream.clone(), None, None),
                            title.clone(),
                        )
                    })
                });
                let id = d.id.clone();
                Item {
                    key: format!(
                        "server-{}",
                        d.id.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
                    ),
                    title,
                    downloaded: d.downloaded,
                    total: Some(d.total),
                    progress: (d.progress / 100.).clamp(0., 1.),
                    speed: d.speed,
                    pause: (status == Status::Running)
                        .then(|| send(ActionStreamingServer::PauseDownload))
                        .flatten(),
                    resume: (status == Status::Paused)
                        .then(|| send(ActionStreamingServer::ResumeDownload))
                        .flatten(),
                    play,
                    folder: None,
                    status,
                    remove: vec![Choice::new("Remove download", move |s| {
                        s.core.send(
                            Field::Server,
                            Action::StreamingServer(ActionStreamingServer::RemoveDownload(
                                id.clone(),
                            )),
                        )
                    })],
                }
            })
            .collect()
    }

    fn dl_local_item(&self, d: &local::Download, dir: &std::path::Path) -> Item {
        let (r, id) = (&d.record, d.record.id);
        let finished = r.status == Status::Finished;
        let play = r
            .path
            .clone()
            .filter(|_| finished)
            .and_then(|p| Url::from_file_path(p).ok())
            .map(|url| -> Act { Rc::new(move |s, _| s.play_url(url.clone())) });
        let folder = dir.to_owned();
        let remove = if finished {
            vec![
                Choice::new("Remove from list (keep file)", move |s| {
                    s.service.local().remove(id, false)
                }),
                Choice::new("Delete file", move |s| s.service.local().remove(id, true)),
            ]
        } else {
            vec![Choice::new("Cancel and delete partial file", move |s| {
                s.service.local().remove(id, true)
            })]
        };
        Item {
            key: format!("local-{id}"),
            title: r.title.clone(),
            status: r.status.clone(),
            downloaded: r.downloaded,
            total: r.total,
            speed: d.speed,
            progress: r
                .total
                .filter(|t| *t > 0)
                .map_or(0., |t| r.downloaded as f64 / t as f64)
                .clamp(0., 1.),
            pause: (r.status == Status::Running)
                .then(|| act(move |s| s.service.local().pause(id)))
                .flatten(),
            resume: (d.can_resume() && matches!(r.status, Status::Paused | Status::Failed(_)))
                .then(|| act(move |s| s.service.local().resume(id)))
                .flatten(),
            play,
            folder: act(move |s| {
                if open::that_detached(&folder).is_err() {
                    s.tell("Cannot open the download folder.");
                }
            }),
            remove,
        }
    }

    fn dl_row(&self, item: Item) -> El {
        let u = self.u;
        let finished = item.status == Status::Finished;
        let failed = matches!(item.status, Status::Failed(_));
        let mut stats = col().w_full().gap(u);
        let mut head = row().w_full().gap(u).center_y().justify_between();
        head = head.child(
            self.txt(&item.title, 1., 700.)
                .truncate()
                .shrink()
                .help_when_truncated(item.title.clone()),
        );
        if !finished && !matches!(item.status, Status::Failed(_)) {
            head = head.child(
                self.txt(format!("{:.1}%", item.progress * 100.), 1., 700.)
                    .color(self.c.accent),
            );
        }
        stats = stats.child(head);
        match &item.status {
            Status::Failed(message) => {
                stats = stats.child(
                    self.txt(format!("Error: {message}"), 0.95, 500.)
                        .color(self.c.danger)
                        .wrap(),
                )
            }
            Status::Finished => {
                stats = stats.child(
                    row()
                        .gap(0.5 * u)
                        .center_y()
                        .child(self.icon("local-import", 1., self.c.accent))
                        .child(self.txt(bytes(item.total.unwrap_or(item.downloaded)), 1., 400.)),
                )
            }
            status => {
                let total = item.total.map_or("unknown size".into(), bytes);
                let speed = if *status == Status::Paused {
                    "Paused".to_owned()
                } else {
                    format!("{}/s", bytes(item.speed))
                };
                stats = stats
                    .child(
                        el().w_full()
                            .h(0.775 * u)
                            .radius(0.4 * u)
                            .fill(self.c.surface)
                            .clip_rounded(0.4 * u)
                            .child(
                                el().h_full()
                                    .w_frac(item.progress as f32)
                                    .fill(self.c.accent)
                                    .radius(0.4 * u),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .center_y()
                            .child(
                                row()
                                    .gap(0.5 * u)
                                    .center_y()
                                    .child(self.icon("download", 1., self.c.muted))
                                    .child(self.txt(
                                        format!("{} of {total}", bytes(item.downloaded)),
                                        1.,
                                        400.,
                                    )),
                            )
                            .child(self.txt(speed, 1., 400.)),
                    );
            }
        }
        let mut actions = row().gap(u).center_y();
        let tool = |key: &str, icon, label: &str, f: Act| {
            self.icon_button(icon, label)
                .key(format!("{key}-{}", item.key))
                .size(3. * u, 3. * u)
                .on_press(move |s: &mut State, tx: &mut Tx| f(s, tx))
        };
        if let Some(f) = item.pause {
            actions = actions.child(tool("pause", "pause", "Pause", f));
        }
        if let Some(f) = item.resume {
            actions = actions.child(if failed {
                tool("retry", "reset", "Retry", f)
            } else {
                tool("resume", "play", "Resume", f)
            });
        }
        if let Some(f) = item.play {
            actions = actions.child(tool("play", "play", "Play", f));
        }
        if let Some(f) = item.folder {
            actions = actions.child(tool("folder", "local-import", "Open download folder", f));
        }
        let anchor = format!("remove-{}", item.key);
        let confirm = item.remove;
        actions = actions.child(
            self.icon_button("bin", "Remove")
                .key(anchor.clone())
                .size(3. * u, 3. * u)
                .on_press(move |s: &mut State| s.choices(anchor.clone(), confirm.clone())),
        );
        row()
            .key(item.key.clone())
            .w_full()
            .padding(u)
            .px(1.5 * u)
            .gap(2. * u)
            .center_y()
            .justify_between()
            .radius(0.75 * u)
            .fill(self.c.surface)
            .child(stats.w_frac(0.7).shrink())
            .child(actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses_are_validated_and_normalized() {
        assert_eq!(
            server_url(" 127.0.0.1:11470 ").unwrap().as_str(),
            "http://127.0.0.1:11470/"
        );
        assert_eq!(
            server_url("https://box.lan:12470/stremio")
                .unwrap()
                .as_str(),
            "https://box.lan:12470/stremio/"
        );
        assert_eq!(
            server_url("http://127.0.0.1:11470").unwrap(),
            *STREAMING_SERVER_URL
        );
        assert!(server_url("").is_err());
        assert!(server_url("ftp://box").is_err());
        assert!(server_url("http://user:pw@box").is_err());
        assert!(server_url("http://box/?x=1").is_err());
        assert!(server_url("http://").is_err());
    }

    #[test]
    fn labels_match_stremio() {
        assert_eq!(cache_label(Some(0.)), "No caching");
        assert_eq!(cache_label(Some(10. * GIB)), "10GiB");
        assert_eq!(cache_label(None), "Infinite");
        assert_eq!(bytes(0), "0B");
        assert_eq!(bytes(1536), "1.5KB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024), "5GB");
    }

    #[test]
    fn torrent_profiles_round_trip() {
        let base: Settings = serde_json::from_value(serde_json::json!({
            "appPath": "", "cacheRoot": "/tmp", "serverVersion": "4", "remoteHttps": "", "cacheSize": null,
            "btMaxConnections": 1, "btHandshakeTimeout": 1, "btRequestTimeout": 1,
            "btDownloadSpeedSoftLimit": 1.0, "btDownloadSpeedHardLimit": 1.0, "btMinPeersForStable": 1
        })).unwrap();
        assert_eq!(torrent_label(&base), "Custom");
        for (name, values) in TORRENT {
            assert_eq!(torrent_label(&with_torrent(base.clone(), values)), name);
        }
    }

    #[test]
    fn downloads_need_an_account_with_the_feature() {
        let mut profile = Profile::default();
        assert_eq!(gate(&profile), Err("Log in to download."));
        profile.auth = serde_json::from_value(serde_json::json!({
            "key": "k", "user": { "_id": "u", "email": "a@b.c", "avatar": null, "lastModified": "2024-01-01T00:00:00Z",
                "dateRegistered": "2024-01-01T00:00:00Z", "gdpr_consent": {"tos": true, "privacy": true, "marketing": false}}
        })).unwrap();
        assert!(gate(&profile).is_err());
        let user = &mut profile.auth.as_mut().unwrap().user;
        user.features = serde_json::from_value(serde_json::json!({"profiles": 1, "catalogWeights": false, "streamPresets": false, "downloads": true})).unwrap();
        assert_eq!(gate(&profile), Ok(()));
    }
}

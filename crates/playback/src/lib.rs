//! In-window video playback for Rune, backed by the system libmpv.
//!
//! mpv decodes video and plays audio. It draws into offscreen GPU textures
//! or CPU memory. The UI can import a DMA-BUF directly or pull the
//! newest frame with [`Player::latest_frame`] (a single slot, never a queue)
//! and reads a [`PlaybackState`] snapshot with [`Player::state`]. An optional
//! redraw callback fires from a background thread when either changes.
//!
//! Every control method only queues a request and returns immediately; mpv
//! reports results through the state snapshot. Dropping the [`Player`] stops
//! playback at once and finishes tearing mpv down in the background;
//! [`Player::shutdown`] waits for it.
//!
//! mpv runs isolated: no user or system config, scripts, auto profiles,
//! watch-later state, youtube-dl hook, default bindings or terminal output;
//! no auto-loaded sidecar subtitles/audio/cover art, no unsafe playlist
//! entries, and only `http(s)://`, `file://` and absolute-path sources.
//! mpv's log is never written anywhere because it can contain URLs. The event
//! thread only checks warnings for a failed request.
//!
//! libmpv requires the process `LC_NUMERIC` locale to be `"C"` (the default
//! for Rust programs unless something calls `setlocale`).

mod display;
mod events;
mod ffi;
mod gpu;
mod load;
mod mpv;
mod render;
mod tuning;

pub use gpu::{ExportedImage, Import, ImportTarget, OnRead, Presenter, Renderer, VideoOutput};
pub use tuning::Tuning;

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

pub use render::VideoFrame;

use mpv::Mpv;
use render::{RenderContext, RenderShared};

/// Thread-safe callback invoked when a new frame or state change is available.
///
/// It runs on a playback thread: keep it short and non-blocking (for example,
/// request a redraw of the Rune view) and do not call back into the player
/// synchronously from it if that may block. It must not panic.
pub type RedrawCallback = Arc<dyn Fn() + Send + Sync>;

/// Configuration for [`Player::new`].
#[derive(Clone)]
pub struct PlayerConfig {
    /// mpv `ao` value, e.g. `"pulse"`, `"pipewire"` or `"null"`; `None` lets mpv pick.
    pub audio_output: Option<String>,
    /// Upper bound for rendered frames in pixels, typically the video area
    /// size in physical pixels. Frames are never larger than the video itself.
    pub max_frame_size: (u32, u32),
    /// Called when a new frame or a state change is available.
    pub on_redraw: Option<RedrawCallback>,
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            audio_output: None,
            max_frame_size: (1920, 1080),
            on_redraw: None,
        }
    }
}

impl fmt::Debug for PlayerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlayerConfig")
            .field("audio_output", &self.audio_output)
            .field("max_frame_size", &self.max_frame_size)
            .field("on_redraw", &self.on_redraw.is_some())
            .finish()
    }
}

/// Per-stream options for [`Player::open`].
#[derive(Clone, Default)]
pub struct OpenOptions {
    /// Extra HTTP request headers (`name`, `value`), e.g. from Stremio
    /// `behaviorHints.proxyHeaders.request`. They are sent with every HTTP
    /// request mpv makes until the next `open`, including requests for
    /// subtitles added with [`Player::add_subtitle`]. Never logged.
    pub headers: Vec<(String, String)>,
    /// Start position in seconds.
    pub start_position: Option<f64>,
    /// Start paused.
    pub paused: bool,
    /// Memory for data after the current position, in bytes. mpv fills it as
    /// fast as the source allows. `None` keeps mpv's default.
    pub read_ahead: Option<u64>,
}

impl fmt::Debug for OpenOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("OpenOptions")
            .field("header_names", &names)
            .field("start_position", &self.start_position)
            .field("paused", &self.paused)
            .field("read_ahead", &self.read_ahead)
            .finish()
    }
}

/// An sRGB color with straight alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha (255 = opaque).
    pub a: u8,
}

impl Rgba {
    /// Creates a color from its components.
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    fn to_mpv(self) -> String {
        format!("#{:02X}{:02X}{:02X}{:02X}", self.a, self.r, self.g, self.b)
    }
}

/// Subtitle appearance for [`Player::set_subtitle_style`].
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleStyle {
    /// Font family; `None` uses `sans-serif`.
    pub font: Option<String>,
    /// Text color.
    pub color: Rgba,
    /// Outline color.
    pub outline_color: Rgba,
    /// Outline thickness in scaled pixels (mpv default 1.65).
    pub outline_size: f64,
    /// Draw a box of this color behind the text instead of a shadow.
    pub background: Option<Rgba>,
    /// Drop shadow offset (0 disables); uses a translucent black shadow.
    pub shadow_offset: f64,
    /// Bold text.
    pub bold: bool,
    /// Italic text.
    pub italic: bool,
    /// Also force this style onto styled (ASS/SSA) subtitles.
    pub override_ass: bool,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            font: None,
            color: Rgba::new(255, 255, 255, 255),
            outline_color: Rgba::new(0, 0, 0, 255),
            outline_size: 1.65,
            background: None,
            shadow_offset: 0.0,
            bold: false,
            italic: false,
            override_ass: false,
        }
    }
}

/// Kind of a media track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    /// Video (including embedded cover art).
    Video,
    /// Audio.
    Audio,
    /// Subtitles.
    Subtitle,
}

/// A track of the current file, from mpv's `track-list`.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// mpv track id, unique per kind; pass to the `select_*_track` methods.
    pub id: i64,
    /// Track kind.
    pub kind: TrackKind,
    /// Title, if the file (or [`Player::add_subtitle`]) provides one.
    pub title: Option<String>,
    /// Language tag, if known.
    pub language: Option<String>,
    /// Codec name, if known.
    pub codec: Option<String>,
    /// Currently selected.
    pub selected: bool,
    /// Flagged as default in the file.
    pub default: bool,
    /// Flagged as forced in the file.
    pub forced: bool,
    /// Added from an external file or URL.
    pub external: bool,
}

/// Which operation an asynchronous [`PlaybackError`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Opening or playing the stream failed; playback stopped.
    Load,
    /// Adding an external subtitle failed; playback continues.
    Subtitle,
}

/// An error reported asynchronously by mpv. Messages are mpv's generic error
/// strings and never contain URLs or headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackError {
    /// Origin of the error.
    pub kind: ErrorKind,
    /// Human-readable reason, e.g. "loading failed".
    pub message: String,
}

/// Snapshot of the player state; cheap to clone.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackState {
    /// No stream is open (initially, after [`Player::stop`], or after a load error).
    pub idle: bool,
    /// A stream is being opened and is not playable yet.
    pub loading: bool,
    /// Paused by the user (or by reaching the end).
    pub paused: bool,
    /// Playback is stalled waiting for network data.
    pub buffering: bool,
    /// Cache fill percentage while `buffering`.
    pub buffering_percent: Option<u8>,
    /// A seek is in progress.
    pub seeking: bool,
    /// The end of the stream was reached (the last frame stays visible).
    pub eof: bool,
    /// Current position in seconds.
    pub position: Option<f64>,
    /// Stream duration in seconds, if known.
    pub duration: Option<f64>,
    /// Container video rate in frames per second, when available.
    pub frame_rate: Option<f64>,
    /// Source size in bytes, if known.
    pub file_size: Option<u64>,
    /// Timestamp in seconds up to which data is buffered ahead.
    pub buffered_until: Option<f64>,
    /// Volume, 0-100 (up to 130 with software boost).
    pub volume: f64,
    /// Audio muted.
    pub muted: bool,
    /// Playback rate.
    pub speed: f64,
    /// Subtitle delay in seconds.
    pub subtitle_delay: f64,
    /// Display size of the video (aspect-corrected), if a video track plays.
    pub video_size: Option<(u32, u32)>,
    /// Path used for presentation, independent of hardware decoding.
    pub renderer: Renderer,
    /// OpenGL renderer name, when available.
    pub gpu: Option<Arc<str>>,
    /// Frames rendered for the current file, including redraws.
    pub rendered_frames: u64,
    /// Active hardware decoder reported by mpv, e.g. nvdec.
    pub hwdec: Option<String>,
    /// Transfer function at the decoder, before any tone mapping.
    pub transfer: Option<String>,
    /// Matrix reported by the decoder, including Dolby Vision when recognized.
    pub color_matrix: Option<String>,
    /// Matrix of the picture mpv delivers after its video filters.
    pub output_matrix: Option<String>,
    /// Transfer function after any FFmpeg video filters, before display mapping.
    pub output_transfer: Option<String>,
    /// Pixel format before conversion.
    pub pixel_format: Option<String>,
    /// Video output frames mpv had to drop.
    pub dropped_frames: u64,
    /// Frames skipped at the decoder.
    pub decoder_drops: u64,
    /// Current audio/video clock difference, in seconds.
    pub av_sync: Option<f64>,
    /// All tracks of the current file.
    pub tracks: Vec<Track>,
    /// Last asynchronous error; cleared by the next [`Player::open`].
    pub error: Option<PlaybackError>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            idle: true,
            loading: false,
            paused: false,
            buffering: false,
            buffering_percent: None,
            seeking: false,
            eof: false,
            position: None,
            duration: None,
            frame_rate: None,
            file_size: None,
            buffered_until: None,
            volume: 100.0,
            muted: false,
            speed: 1.0,
            subtitle_delay: 0.0,
            video_size: None,
            renderer: Renderer::Software,
            gpu: None,
            rendered_frames: 0,
            hwdec: None,
            transfer: None,
            color_matrix: None,
            output_matrix: None,
            output_transfer: None,
            pixel_format: None,
            dropped_frames: 0,
            decoder_drops: 0,
            av_sync: None,
            tracks: Vec::new(),
            error: None,
        }
    }
}

impl PlaybackState {
    /// Tracks of one kind.
    pub fn tracks_of(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(move |t| t.kind == kind)
    }

    /// The selected track of one kind.
    pub fn selected_track(&self, kind: TrackKind) -> Option<&Track> {
        self.tracks_of(kind).find(|t| t.selected)
    }
}

/// Synchronous errors from [`Player`] methods.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// libmpv could not be created or initialized.
    Init(String),
    /// The source is not an `http(s)://` or `file://` URL or an absolute path.
    UnsupportedSource,
    /// A header name or value is empty or contains forbidden characters.
    InvalidHeader,
    /// An argument contained a NUL byte or a non-finite number.
    InvalidArgument,
    /// There is no loaded entry to reopen.
    NoMedia,
    /// libmpv refused to queue the request.
    Mpv(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Init(msg) => write!(f, "failed to initialize mpv: {msg}"),
            Error::UnsupportedSource => f.write_str("unsupported media source"),
            Error::InvalidHeader => f.write_str("invalid HTTP header"),
            Error::InvalidArgument => f.write_str("invalid argument"),
            Error::NoMedia => f.write_str("no loaded media"),
            Error::Mpv(msg) => write!(f, "mpv: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

/// State shared with the playback threads.
pub(crate) struct Shared {
    state: Mutex<PlaybackState>,
    transport: Mutex<load::Transport>,
    render: RenderShared,
    on_redraw: Option<RedrawCallback>,
    /// Set when the player is dropped; suppresses callbacks and stops threads.
    closed: AtomicBool,
}

impl Shared {
    fn transport(&self) -> MutexGuard<'_, load::Transport> {
        self.transport
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn state(&self) -> MutexGuard<'_, PlaybackState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self) {
        if let Some(cb) = &self.on_redraw
            && !self.closed.load(Ordering::SeqCst)
        {
            cb();
        }
    }
}

/// Options applied before mpv initializes. Isolation options must succeed.
const OPTIONS: &[(&str, &str)] = &[
    ("vo", "libmpv"),
    ("config", "no"),
    ("load-scripts", "no"),
    ("ytdl", "no"),
    ("osc", "no"),
    ("load-stats-overlay", "no"),
    ("load-console", "no"),
    ("load-auto-profiles", "no"),
    ("input-default-bindings", "no"),
    ("input-vo-keyboard", "no"),
    ("terminal", "no"),
    ("msg-level", "all=no"),
    ("resume-playback", "no"),
    ("save-position-on-quit", "no"),
    ("use-filedir-conf", "no"),
    ("sub-auto", "no"),
    ("audio-file-auto", "no"),
    ("cover-art-auto", "no"),
    ("autoload-files", "no"),
    ("load-unsafe-playlists", "no"),
    ("directory-mode", "ignore"),
    ("idle", "yes"),
    // The event thread advances a playlist once it knows that an end is real.
    ("keep-open", "always"),
    ("hwdec", "no"),
    ("osd-level", "0"),
];

/// Built-in scripts that only exist in newer mpv versions; failure to set
/// them means the script does not exist either.
const OPTIONAL_OPTIONS: &[(&str, &str)] = &[
    ("load-select", "no"),
    ("load-commands", "no"),
    ("load-positioning", "no"),
    ("load-context-menu", "no"),
];

/// ffmpeg protocols nested opens (HLS/DASH segments, keys) may use for
/// network sources, so a remote playlist cannot reach local files.
const NETWORK_PROTOCOLS: &str = "http,https,tcp,tls,crypto,data,httpproxy";

/// Settings applied before loading the first stream.
#[derive(Debug, Clone, Copy, Default)]
pub struct DecoderOptions {
    /// Prefer a supported hardware decoder, with direct GPU interop where available.
    pub hardware_decoding: bool,
    /// With hardware decoding enabled, try Vulkan tone mapping for HDR video.
    pub gpu_video_processing: bool,
    /// Send multichannel audio when supported by the selected output.
    pub surround_sound: bool,
    /// Forward compatible compressed audio to a receiver for decoding.
    pub audio_passthrough: bool,
}

/// An in-window mpv player. `Send + Sync`; share it with `Arc` if needed.
pub struct Player {
    inner: Option<Inner>,
}

struct Inner {
    shared_output: bool,
    mpv: Arc<Mpv>,
    shared: Arc<Shared>,
    events: JoinHandle<()>,
    render: JoinHandle<()>,
}

impl Player {
    /// Creates and initializes an idle player. Takes a few milliseconds.
    pub fn new(config: PlayerConfig) -> Result<Self, Error> {
        Self::with_decoder(config, DecoderOptions::default())
    }

    /// Creates the player with the requested Linux decode and audio output settings.
    pub fn with_decoder(config: PlayerConfig, decoder: DecoderOptions) -> Result<Self, Error> {
        Self::with_tuning(config, decoder, &Tuning::default())
    }

    /// As [`Self::with_decoder`], with user-selected playback options.
    pub fn with_tuning(
        config: PlayerConfig,
        decoder: DecoderOptions,
        tuning: &Tuning,
    ) -> Result<Self, Error> {
        Self::with_output(config, decoder, tuning, VideoOutput::Software)
    }

    /// Request a GPU surface or an explicit software renderer. The current
    /// renderer and decoder are available in [`Player::state`].
    pub fn with_output(
        config: PlayerConfig,
        decoder: DecoderOptions,
        tuning: &Tuning,
        mut output: VideoOutput,
    ) -> Result<Self, Error> {
        let mpv = Mpv::create()?;
        for (name, value) in OPTIONS {
            mpv.set_option(name, value)
                .map_err(|e| Error::Init(format!("option {name}: {e}")))?;
        }
        for (name, value) in OPTIONAL_OPTIONS {
            let _ = mpv.set_option(name, value);
        }
        if let Some(ao) = &config.audio_output {
            mpv.set_option("ao", ao)
                .map_err(|e| Error::Init(format!("option ao: {e}")))?;
        }
        let want_gpu = !matches!(output, VideoOutput::Software);
        let shared_output = matches!(output, VideoOutput::Shared { .. });
        if decoder.hardware_decoding {
            mpv.set_option(
                "hwdec",
                if want_gpu {
                    "auto-safe"
                } else {
                    "auto-copy-safe"
                },
            )?;
        }
        if want_gpu && display::prepare(&mpv, output.hdr_peak()).is_err() {
            // An older libmpv may accept only part of the HDR target.
            // Reset its options and the consumer format together.
            if let VideoOutput::Shared { peak_nits, .. } = &mut output {
                *peak_nits = None;
            }
            display::prepare(&mpv, None)?;
        }
        mpv.set_option(
            "audio-channels",
            if decoder.surround_sound {
                "auto-safe"
            } else {
                "stereo"
            },
        )?;
        if decoder.audio_passthrough {
            mpv.set_option("audio-spdif", "ac3,eac3,dts,dts-hd,truehd")?;
        }
        tuning.apply(&mpv)?;
        mpv.initialize()?;
        let mpv = Arc::new(mpv);
        events::observe(&mpv)?;
        mpv.register_load_hook()?;
        mpv.receive_warnings()?;

        let shared = Arc::new(Shared {
            state: Mutex::new(PlaybackState::default()),
            transport: Mutex::new(load::Transport::new(&mpv)),
            render: RenderShared::new(config.max_frame_size),
            on_redraw: config.on_redraw,
            closed: AtomicBool::new(false),
        });
        let spawn_err = |e: std::io::Error| Error::Init(e.to_string());
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let render = {
            let (mpv, shared) = (Arc::clone(&mpv), Arc::clone(&shared));
            thread::Builder::new()
                .name("rune-playback-render".into())
                .spawn(move || match RenderContext::new(mpv, shared, output) {
                    Ok(ctx) => {
                        if ready.send(Ok(())).is_ok() {
                            render::run(ctx);
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                })
                .map_err(spawn_err)?
        };
        started
            .recv()
            .map_err(|_| Error::Init("render thread stopped".into()))??;
        let software = shared.state().renderer == Renderer::Software;
        let map_in_filter = software && decoder.hardware_decoding && decoder.gpu_video_processing;
        if software && want_gpu && decoder.hardware_decoding {
            let _ = mpv.set_string("hwdec", "auto-copy-safe");
        }
        let events = {
            let (mpv, shared) = (Arc::clone(&mpv), Arc::clone(&shared));
            thread::Builder::new()
                .name("rune-playback-events".into())
                .spawn(move || events::run(&mpv, &shared, map_in_filter))
        };
        let events = match events {
            Ok(handle) => handle,
            Err(e) => {
                shared.render.shutdown();
                let _ = render.join();
                return Err(spawn_err(e));
            }
        };
        Ok(Self {
            inner: Some(Inner {
                shared_output: shared_output && !software,
                mpv,
                shared,
                events,
                render,
            }),
        })
    }

    fn inner(&self) -> &Inner {
        self.inner.as_ref().expect("player used after shutdown")
    }

    fn mpv(&self) -> &Mpv {
        &self.inner().mpv
    }

    fn shared(&self) -> &Shared {
        &self.inner().shared
    }

    /// Opens a stream, replacing the current one. Returns immediately; watch
    /// [`PlaybackState::loading`], `error` and frames for the outcome.
    ///
    /// `source` must be an `http://`, `https://` or `file://` URL or an
    /// absolute local path.
    pub fn open(&self, source: &str, options: &OpenOptions) -> Result<(), Error> {
        check_source(source)?;
        let headers = options
            .headers
            .iter()
            .map(|(name, value)| header_line(name, value))
            .collect::<Result<Vec<_>, _>>()?;
        let start = options
            .start_position
            .map(finite)
            .transpose()?
            .map(|t| t.max(0.0));
        let mut batch = self.shared().transport();
        let mpv = self.mpv();
        // Pause before opening so there is no audible first frame. Only
        // unpause after replacing the old file, or keep-open at its EOF
        // can immediately reapply pause. A file-local pause option would
        // override controls issued while the next file is still loading.
        if options.paused {
            mpv.set_string("pause", "yes")?;
        }
        {
            let mut st = self.shared().state();
            st.idle = false;
            st.loading = true;
            st.eof = false;
            st.error = None;
        }
        self.shared().render.clear();
        batch.open(mpv, source, start, headers, options.read_ahead)?;
        batch.paused = options.paused;
        if !options.paused {
            mpv.set_string("pause", "no")?;
        }
        drop(batch);
        self.shared().notify();
        Ok(())
    }

    /// Reopens the current or failed entry at the given position in seconds.
    /// This cancels pending network reads, including a stalled seek. The
    /// entry, headers, pause and audio settings stay in effect. As with
    /// [`Self::open`], add external subtitles again after the load completes.
    pub fn reload_at(&self, seconds: f64) -> Result<(), Error> {
        let start = finite(seconds)?.max(0.);
        let mut batch = self.shared().transport();
        {
            let mut st = self.shared().state();
            if st.loading || st.eof {
                return Err(Error::NoMedia);
            }
            batch.reload(self.mpv(), start)?;
            st.idle = false;
            st.loading = true;
            st.error = None;
        }
        self.shared().render.clear();
        drop(batch);
        self.shared().notify();
        Ok(())
    }

    /// Stops playback and clears the current frame; the player stays usable.
    pub fn stop(&self) -> Result<(), Error> {
        let mut batch = self.shared().transport();
        batch.cancel();
        self.mpv().command(0, &["stop"])?;
        {
            let mut st = self.shared().state();
            *st = PlaybackState {
                renderer: st.renderer,
                gpu: st.gpu.clone(),
                output_matrix: st.output_matrix.take(),
                output_transfer: st.output_transfer.take(),
                volume: st.volume,
                muted: st.muted,
                speed: st.speed,
                subtitle_delay: st.subtitle_delay,
                ..PlaybackState::default()
            };
        }
        self.shared().render.clear();
        drop(batch);
        self.shared().notify();
        Ok(())
    }

    /// Pauses or resumes.
    pub fn set_paused(&self, paused: bool) -> Result<(), Error> {
        let mut batch = self.shared().transport();
        batch.paused = paused;
        self.mpv().set_string("pause", yes_no(paused))
    }

    /// Seeks to an absolute position in seconds.
    pub fn seek(&self, seconds: f64) -> Result<(), Error> {
        let target = finite(seconds)?.max(0.0);
        let mut batch = self.shared().transport();
        batch.seek_target = Some(target);
        self.mpv()
            .command(0, &["seek", &target.to_string(), "absolute"])
    }

    /// Seeks relative to the current position in seconds.
    pub fn seek_relative(&self, seconds: f64) -> Result<(), Error> {
        let delta = finite(seconds)?;
        let mut batch = self.shared().transport();
        let from = batch.seek_target.or(self.shared().state().position);
        batch.seek_target = from.map(|t| t + delta);
        self.mpv()
            .command(0, &["seek", &delta.to_string(), "relative"])
    }

    /// Sets the volume, clamped to 0-130 (above 100 boosts in software).
    pub fn set_volume(&self, volume: f64) -> Result<(), Error> {
        self.mpv()
            .set_string("volume", &finite(volume)?.clamp(0.0, 130.0).to_string())
    }

    /// Mutes or unmutes audio.
    pub fn set_muted(&self, muted: bool) -> Result<(), Error> {
        self.mpv().set_string("mute", yes_no(muted))
    }

    /// Sets the playback rate, clamped to 0.1-4 (pitch is corrected).
    pub fn set_speed(&self, speed: f64) -> Result<(), Error> {
        self.mpv()
            .set_string("speed", &finite(speed)?.clamp(0.1, 4.0).to_string())
    }

    /// Selects an audio track by [`Track::id`], or disables audio with `None`.
    pub fn select_audio_track(&self, id: Option<i64>) -> Result<(), Error> {
        self.mpv().set_string("aid", &track_value(id))
    }

    /// Selects a subtitle track by [`Track::id`], or hides subtitles with `None`.
    pub fn select_subtitle_track(&self, id: Option<i64>) -> Result<(), Error> {
        self.mpv().set_string("sid", &track_value(id))
    }

    /// Adds an external subtitle (`http(s)://`, `file://` or absolute path).
    /// It appears in [`PlaybackState::tracks`] once loaded and is selected if
    /// `select` is true. Failures are reported as [`ErrorKind::Subtitle`].
    pub fn add_subtitle(
        &self,
        source: &str,
        title: Option<&str>,
        language: Option<&str>,
        select: bool,
    ) -> Result<(), Error> {
        check_source(source)?;
        {
            let mut state = self.shared().state();
            if state
                .error
                .as_ref()
                .is_some_and(|e| e.kind == ErrorKind::Subtitle)
            {
                state.error = None;
            }
        }
        let flag = if select { "select" } else { "auto" };
        self.mpv().command(
            events::REPLY_SUBTITLE,
            &[
                "sub-add",
                source,
                flag,
                title.unwrap_or(""),
                language.unwrap_or(""),
            ],
        )
    }

    /// Sets the audio delay in seconds. Positive values delay audio.
    pub fn set_audio_delay(&self, seconds: f64) -> Result<(), Error> {
        self.mpv()
            .set_string("audio-delay", &finite(seconds)?.to_string())
    }

    /// Sets the subtitle delay in seconds (positive shows subtitles later).
    pub fn set_subtitle_delay(&self, seconds: f64) -> Result<(), Error> {
        self.mpv()
            .set_string("sub-delay", &finite(seconds)?.to_string())
    }

    /// Sets the subtitle size multiplier (1.0 = default), clamped to 0.1-10.
    pub fn set_subtitle_scale(&self, scale: f64) -> Result<(), Error> {
        self.mpv()
            .set_string("sub-scale", &finite(scale)?.clamp(0.1, 10.0).to_string())
    }

    /// Sets the vertical subtitle position in percent of the frame height
    /// (100 = bottom, 0 = top), clamped to 0-150.
    pub fn set_subtitle_position(&self, percent: f64) -> Result<(), Error> {
        self.mpv()
            .set_string("sub-pos", &finite(percent)?.clamp(0.0, 150.0).to_string())
    }

    /// Applies font, colors, outline, background and emphasis to text subtitles.
    pub fn set_subtitle_style(&self, style: &SubtitleStyle) -> Result<(), Error> {
        let (border_style, back) = match style.background {
            Some(color) => ("background-box", color),
            None => ("outline-and-shadow", Rgba::new(0, 0, 0, 128)),
        };
        let values = [
            (
                "sub-font",
                style.font.clone().unwrap_or_else(|| "sans-serif".into()),
            ),
            ("sub-color", style.color.to_mpv()),
            ("sub-border-color", style.outline_color.to_mpv()),
            (
                "sub-border-size",
                finite(style.outline_size)?.max(0.0).to_string(),
            ),
            ("sub-border-style", border_style.into()),
            ("sub-back-color", back.to_mpv()),
            (
                "sub-shadow-offset",
                finite(style.shadow_offset)?.max(0.0).to_string(),
            ),
            ("sub-bold", yes_no(style.bold).into()),
            ("sub-italic", yes_no(style.italic).into()),
            (
                "sub-ass-override",
                if style.override_ass { "force" } else { "scale" }.into(),
            ),
        ];
        values
            .iter()
            .try_for_each(|(name, value)| self.mpv().set_string(name, value))
    }

    /// Changes the maximum frame size (e.g. on window resize); the current
    /// frame is re-rendered at the new size even while paused.
    pub fn set_max_frame_size(&self, width: u32, height: u32) {
        self.shared().render.set_max_size((width, height));
    }

    /// Discard imports owned by a previous display device and redraw the
    /// current picture, even when paused. The next draw queries the new device.
    pub fn refresh_output(&self) {
        self.shared().render.recreate_imports();
    }

    /// Update a shared GPU output after a display mode change, without
    /// reopening the video. None selects SDR. The peak is in cd/m².
    pub fn set_hdr_peak(&self, peak: Option<u16>) {
        if self.inner.as_ref().is_some_and(|i| i.shared_output) {
            let peak = peak.filter(|p| (204..=10_000).contains(p));
            self.shared().render.request_target(display::Target(peak));
            self.mpv().wakeup();
        }
    }

    /// The newest rendered frame, if any. Compare [`VideoFrame::serial`] to
    /// skip re-uploading an unchanged frame.
    pub fn latest_frame(&self) -> Option<Arc<VideoFrame>> {
        self.shared().render.latest()
    }

    /// Removes the most recent frame, transferring its pixel buffer to a single renderer.
    /// Returns None until a new frame is published.
    pub fn take_frame(&self) -> Option<Arc<VideoFrame>> {
        self.shared().render.take()
    }

    /// Return one no-longer-visible pixel buffer to the renderer for reuse.
    pub fn recycle_pixels(&self, pixels: Vec<u8>) {
        self.shared().render.recycle(pixels);
    }

    /// A snapshot of the current playback state.
    pub fn state(&self) -> PlaybackState {
        self.shared().state().clone()
    }

    /// Stops playback and waits until mpv is fully shut down (audio device
    /// closed). Dropping does the same without waiting.
    pub fn shutdown(mut self) {
        if let Some(inner) = self.inner.take() {
            inner.teardown();
        }
    }

    /// Shut down the player and ask glibc to return unused heap pages to Linux.
    /// This can touch all allocator arenas in the process. Use it on a worker
    /// after leaving playback, and use [`Self::shutdown`] between videos.
    pub fn shutdown_and_trim(self) {
        self.shutdown();
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        // SAFETY: malloc_trim is thread-safe and takes no pointers.
        unsafe {
            libc::malloc_trim(0);
        }
    }
}

impl Inner {
    /// Stops audio right away and tells both threads to exit. Each thread
    /// holds an `Arc<Mpv>`; whichever finishes last destroys the core, always
    /// after the render thread freed the render context.
    fn close(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.transport().cancel();
        let _ = self.mpv.command(0, &["stop"]);
        self.mpv.wakeup();
        self.shared.render.shutdown();
    }

    fn teardown(self) {
        self.close();
        let _ = self.events.join();
        let _ = self.render.join();
        // `self.mpv` is now the last reference; dropping it destroys the core.
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Non-blocking: the threads finish and destroy mpv in the background.
        if let Some(inner) = self.inner.take() {
            inner.close();
        }
    }
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player").finish_non_exhaustive()
    }
}

fn check_source(source: &str) -> Result<(), Error> {
    let lower = source.get(..8).unwrap_or(source).to_ascii_lowercase();
    let allowed = source.starts_with('/')
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://");
    if !allowed || source.contains(['\0', '\n', '\r']) {
        return Err(Error::UnsupportedSource);
    }
    Ok(())
}

fn is_dash(source: &str) -> bool {
    source
        .split(['?', '#'])
        .next()
        .and_then(|path| path.rsplit_once('.'))
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("mpd"))
}

fn is_network(source: &str) -> bool {
    source
        .get(..4)
        .is_some_and(|s| s.eq_ignore_ascii_case("http"))
}

fn header_line(name: &str, value: &str) -> Result<String, Error> {
    let name_ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&b));
    let value_ok = !value.contains(['\0', '\r', '\n']);
    if name_ok && value_ok {
        Ok(format!("{name}: {value}"))
    } else {
        Err(Error::InvalidHeader)
    }
}

fn finite(v: f64) -> Result<f64, Error> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(Error::InvalidArgument)
    }
}

fn yes_no(v: bool) -> &'static str {
    if v { "yes" } else { "no" }
}

fn track_value(id: Option<i64>) -> String {
    id.map_or_else(|| "no".into(), |id| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_restricted() {
        for ok in ["/tmp/a.mkv", "http://x/y", "HTTPS://x", "file:///tmp/a.mkv"] {
            assert_eq!(check_source(ok), Ok(()), "{ok}");
        }
        for bad in [
            "edl://%3%a.mkv",
            "av://lavfi:sine",
            "memory://abc",
            "lavfi://x",
            "a.mkv",
            "",
            "http://x/\n",
            "ytdl://x",
        ] {
            assert_eq!(check_source(bad), Err(Error::UnsupportedSource), "{bad}");
        }
    }

    #[test]
    fn headers_are_validated() {
        assert_eq!(
            header_line("X-Token", "a, b: c").as_deref(),
            Ok("X-Token: a, b: c")
        );
        for (name, value) in [("", "v"), ("X Y", "v"), ("X:Y", "v"), ("X", "a\r\nB: c")] {
            assert_eq!(header_line(name, value), Err(Error::InvalidHeader));
        }
    }

    #[test]
    fn debug_output_redacts_header_values() {
        let options = OpenOptions {
            headers: vec![("Authorization".into(), "secret".into())],
            ..Default::default()
        };
        let debug = format!("{options:?}");
        assert!(debug.contains("Authorization") && !debug.contains("secret"));
    }

    #[test]
    fn colors_use_mpv_argb_hex() {
        assert_eq!(Rgba::new(0x11, 0x22, 0x33, 0x44).to_mpv(), "#44112233");
    }
}

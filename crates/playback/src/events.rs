//! Event thread: blocks on mpv events and folds them into `PlaybackState`.

use std::ffi::{CStr, c_int};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::mpv::{Mpv, Node, error_string};
use crate::{
    Error, ErrorKind, PlaybackError, PlaybackState, Renderer, Shared, Track, TrackKind, ffi,
};

/// `reply_userdata` tags for commands whose failures we report.
pub(crate) const REPLY_SUBTITLE: u64 = 1;

// The software renderer targets SDR. Request a BT.2390 transform before
// subtitle composition. mpv keeps the original graph if FFmpeg cannot
// initialize libplacebo (e.g. no Vulkan driver).
const HDR_FILTER: &str = concat!(
    "lavfi=[libplacebo=colorspace=bt709:color_primaries=bt709:color_trc=bt709:",
    "format=yuv420p10le:peak_detect=0:tonemapping=bt.2390]"
);
// For the CPU path, express the peak in units of the 203 nit reference
// white. PQ has a 10,000 nit ceiling and HLG uses a 1,000 nit reference.
macro_rules! software_hdr {
    ($peak:literal) => {
        concat!(
            "lavfi=[zscale=t=linear:npl=203,format=gbrpf32le,zscale=p=bt709,",
            "tonemap=reinhard:param=0.45:desat=0:peak=",
            $peak,
            ",zscale=npl=203:t=iec61966-2-1:m=bt709:r=limited,format=yuv420p10le]"
        )
    };
}
const SOFTWARE_PQ: &str = software_hdr!("49.261");
const SOFTWARE_HLG: &str = software_hdr!("4.926");

// The embedded mpv OpenGL renderer does not reshape Dolby Vision. Ask
// libplacebo to apply the RPU metadata and return normal BT.2020 PQ. The
// display still performs the final HDR or SDR conversion. Direct hardware
// frames require a transfer into P010 for the FFmpeg filter.
macro_rules! dolby_vision {
    ($input:literal) => {
        concat!(
            "lavfi=[",
            $input,
            "libplacebo=colorspace=bt2020nc:",
            "color_primaries=bt2020:color_trc=smpte2084:format=yuv420p10le:",
            "apply_dolbyvision=1:peak_detect=0]"
        )
    };
}
const DOLBY_VISION: &str = dolby_vision!("");
const DOLBY_VISION_HW: &str = dolby_vision!("hwdownload,format=p010le,");

/// An end further than this from the last played position needs an explanation.
const END_MARGIN: f64 = 5.;
const LOST_CONNECTION: &str = "The connection to the server was lost.";

/// Observed properties; the observation id is the index + 1.
const OBSERVED: &[(&CStr, c_int)] = &[
    (c"time-pos", ffi::FORMAT_DOUBLE),
    (c"duration", ffi::FORMAT_DOUBLE),
    (c"container-fps", ffi::FORMAT_DOUBLE),
    (c"file-size", ffi::FORMAT_INT64),
    (c"pause", ffi::FORMAT_FLAG),
    (c"paused-for-cache", ffi::FORMAT_FLAG),
    (c"cache-buffering-state", ffi::FORMAT_INT64),
    (c"seeking", ffi::FORMAT_FLAG),
    (c"eof-reached", ffi::FORMAT_FLAG),
    (c"demuxer-cache-time", ffi::FORMAT_DOUBLE),
    (c"volume", ffi::FORMAT_DOUBLE),
    (c"mute", ffi::FORMAT_FLAG),
    (c"speed", ffi::FORMAT_DOUBLE),
    (c"sub-delay", ffi::FORMAT_DOUBLE),
    (c"dwidth", ffi::FORMAT_INT64),
    (c"dheight", ffi::FORMAT_INT64),
    (c"video-dec-params/gamma", ffi::FORMAT_STRING),
    (c"video-dec-params/colormatrix", ffi::FORMAT_STRING),
    (c"video-out-params/colormatrix", ffi::FORMAT_STRING),
    (c"video-out-params/gamma", ffi::FORMAT_STRING),
    (c"video-dec-params/pixelformat", ffi::FORMAT_STRING),
    (c"hwdec-current", ffi::FORMAT_STRING),
    (c"frame-drop-count", ffi::FORMAT_INT64),
    (c"decoder-frame-drop-count", ffi::FORMAT_INT64),
    (c"avsync", ffi::FORMAT_DOUBLE),
    (c"track-list", ffi::FORMAT_NODE),
];

pub(crate) fn observe(mpv: &Mpv) -> Result<(), Error> {
    for (id, (name, format)) in (1..).zip(OBSERVED) {
        mpv.observe(id, name, *format)?;
    }
    Ok(())
}

#[derive(Default)]
struct Video {
    entry: i64,
    observed_seeking: bool,
    open_ended_transport: bool,
    width: u32,
    height: u32,
    filter: &'static str,
    map_in_filter: bool,
    filter_start: u64,
    /// The last position that playback actually reached.
    played: Option<f64>,
    /// A request failed since the file was opened.
    lost_request: bool,
    /// mpv jumped to the end. Nothing is published until its warnings are read.
    held: Option<Instant>,
}

impl Video {
    fn size(&self) -> Option<(u32, u32)> {
        (self.width > 0 && self.height > 0).then_some((self.width, self.height))
    }

    fn filter_for(&self, state: &PlaybackState) -> &'static str {
        if state.renderer == Renderer::Software {
            return match state.transfer.as_deref() {
                Some("pq" | "hlg") if self.map_in_filter => HDR_FILTER,
                _ if matches!(state.color_matrix.as_deref(), None | Some("dolbyvision")) => "",
                Some("pq") => SOFTWARE_PQ,
                Some("hlg") => SOFTWARE_HLG,
                _ => "",
            };
        }
        if state.color_matrix.as_deref() != Some("dolbyvision") {
            return "";
        }
        match state.pixel_format.as_deref() {
            Some("cuda" | "vaapi" | "drm_prime" | "vulkan" | "vdpau") => DOLBY_VISION_HW,
            Some(_) => DOLBY_VISION,
            None => "",
        }
    }

    fn update_color(&mut self, mpv: &Mpv, state: &PlaybackState) {
        let filter = self.filter_for(state);
        if self.filter != filter && mpv.set_string("file-local-options/vf", filter).is_ok() {
            self.filter = filter;
            self.filter_start = state.rendered_frames;
        }
    }

    /// mpv moves the position to the end when it cannot read any further.
    /// Without this check a failed request looks like a finished video. A
    /// requested position proves nothing until playback has reached it.
    fn short_of(&self, end: f64, target: Option<f64>) -> bool {
        match target {
            Some(target) => target < end - 0.5,
            None => self.played.is_some_and(|played| end - played > END_MARGIN),
        }
    }

    /// The end is real. Entries of a remote playlist follow each other, and
    /// only the last one ends playback.
    fn finish(&mut self, mpv: &Mpv, shared: &Shared) -> bool {
        if has_next(mpv) {
            let batch = shared.transport();
            if batch.accepts(self.entry) {
                let _ = mpv.command(0, &["playlist-next"]);
                let _ = mpv.set_string("pause", crate::yes_no(batch.paused));
            }
            return false;
        }
        shared.state().eof = true;
        true
    }

    fn accept_position(&mut self, shared: &Shared, position: Option<f64>) -> bool {
        let Some(position) = position else {
            return true;
        };
        let target = shared.transport().seek_target;
        let duration = shared.state().duration;
        if duration.is_some_and(|end| position > end - 0.5 && self.short_of(end, target)) {
            self.held.get_or_insert_with(Instant::now);
            return false;
        }
        self.played = Some(position);
        true
    }

    /// All events that mpv sent before the jump have been read.
    fn release(&mut self, mpv: &Mpv, shared: &Shared) -> bool {
        let Some(since) = self.held else {
            return false;
        };
        // An unrelated wakeup can return before the messages are read.
        if since.elapsed() < Duration::from_millis(15) {
            return false;
        }
        let ended = mpv.property(c"eof-reached").as_deref() == Some("yes");
        if self.lost_request {
            if ended {
                self.held = None;
                return self.fail(mpv, shared);
            }
            // The position can change just before mpv reports the end.
            if since.elapsed() < Duration::from_secs(1) {
                return false;
            }
        }
        self.held = None;
        let position = mpv.property(c"time-pos").and_then(|v| v.parse().ok());
        let seeking = mpv.property(c"seeking").as_deref() == Some("yes");
        self.played = position;
        let mut batch = shared.transport();
        if !batch.accepts(self.entry) {
            return false;
        }
        batch.seek_target = None;
        let mut state = shared.state();
        if state.idle || state.loading {
            return false;
        }
        state.position = position;
        state.seeking = seeking;
        drop(state);
        drop(batch);
        if ended {
            self.finish(mpv, shared);
        }
        true
    }

    fn fail(&mut self, mpv: &Mpv, shared: &Shared) -> bool {
        let mut batch = shared.transport();
        if !batch.interrupt(mpv, self.entry) {
            return false;
        }
        shared.render.clear();
        let mut state = shared.state();
        state.error = Some(PlaybackError {
            kind: ErrorKind::Load,
            message: LOST_CONNECTION.into(),
        });
        state.idle = true;
        state.loading = false;
        state.eof = false;
        state.seeking = false;
        state.buffering = false;
        state.position = None;
        state.paused = batch.paused;
        true
    }

    // An accepted libplacebo graph can fail during Vulkan initialization.
    // mpv then keeps presenting PQ/HLG unchanged. Allow several actual draws
    // for reconfiguration, so a paused or buffering video doesn't time out.
    fn check_conversion(&mut self, mpv: &Mpv, state: &PlaybackState) {
        if self.filter == HDR_FILTER
            && matches!(state.output_transfer.as_deref(), Some("pq" | "hlg"))
            && state.rendered_frames.saturating_sub(self.filter_start) >= 5
            && state
                .color_matrix
                .as_deref()
                .is_some_and(|m| m != "dolbyvision")
        {
            self.map_in_filter = false;
            self.update_color(mpv, state);
        }
    }
}

fn has_next(mpv: &Mpv) -> bool {
    let number = |name| mpv.property(name).and_then(|v| v.parse::<i64>().ok());
    number(c"playlist-pos")
        .zip(number(c"playlist-count"))
        .is_some_and(|(current, count)| current >= 0 && current + 1 < count)
}

pub(crate) fn run(mpv: &Mpv, shared: &Shared, map_in_filter: bool) {
    let mut video = Video {
        map_in_filter,
        ..Video::default()
    };
    loop {
        // mpv sends log messages last, so a held position waits for a timeout.
        let timeout = if video.held.is_some() { 0.02 } else { -1.0 };
        // SAFETY: valid handle; only this thread waits for events. The event
        // stays valid until the next mpv_wait_event call.
        let event = unsafe { &*ffi::mpv_wait_event(mpv.raw(), timeout) };
        if shared.closed.load(Ordering::SeqCst) || event.event_id == ffi::EVENT_SHUTDOWN {
            return;
        }
        if let Some(requested) = shared.render.requested_target() {
            let prepared = crate::display::change(mpv, requested);
            shared.render.target_ready(requested, prepared);
        }
        let changed = if event.event_id == ffi::EVENT_NONE {
            video.release(mpv, shared)
        } else {
            // SAFETY: `event` was just returned by mpv_wait_event.
            unsafe { handle(mpv, shared, &mut video, event) }
        };
        if changed {
            shared.notify();
        }
    }
}

// mpv can report the requested time before the seek starts, and deliver
// the decoded frame's timestamp after the seek ends. Publish the latter
// together with completion. Synchronous reads run only on the event thread
// with no player locks held.
fn seek_changed(mpv: &Mpv, shared: &Shared, video: &mut Video, seeking: bool) -> bool {
    {
        let mut state = shared.state();
        if state.idle || state.seeking == seeking {
            return false;
        }
        if seeking {
            state.seeking = true;
            return true;
        }
    }
    let position = mpv.property(c"time-pos").and_then(|v| v.parse().ok());
    if mpv.property(c"seeking").as_deref() == Some("yes") {
        // A later seek has already started.
        return false;
    }
    if !video.accept_position(shared, position) {
        return false;
    }
    shared.transport().seek_target = None;
    let mut state = shared.state();
    if state.idle || state.loading {
        return false;
    }
    state.position = position;
    state.seeking = false;
    true
}

/// Applies one event; returns whether the state may have changed.
///
/// # Safety
/// `event` must be the current event returned by `mpv_wait_event`.
unsafe fn handle(mpv: &Mpv, shared: &Shared, video: &mut Video, event: &ffi::mpv_event) -> bool {
    match event.event_id {
        ffi::EVENT_SEEK => seek_changed(mpv, shared, video, true),
        // Prefer the corresponding seeking=false if the property changed.
        // A quick seek may coalesce both notifications into one restart.
        ffi::EVENT_PLAYBACK_RESTART => {
            let is = |name| mpv.property(name).as_deref() == Some("yes");
            if !is(c"seeking") && !is(c"eof-reached") {
                // The first frame at the requested position is ready.
                shared.transport().seek_target = None;
            }
            !video.observed_seeking && seek_changed(mpv, shared, video, false)
        }
        ffi::EVENT_LOG_MESSAGE => {
            // SAFETY: LOG_MESSAGE carries an mpv_event_log_message with C
            // strings valid until the next call to mpv_wait_event.
            let (message, prefix, text) = unsafe {
                let message = &*event.data.cast::<ffi::mpv_event_log_message>();
                (
                    message,
                    CStr::from_ptr(message.prefix).to_bytes(),
                    CStr::from_ptr(message.text).to_string_lossy(),
                )
            };
            // mpv's HTTP client is "curl". Older versions only use FFmpeg.
            video.lost_request |= text.contains("HTTP error")
                || (prefix == b"curl" && message.log_level <= ffi::LOG_LEVEL_ERROR);
            false
        }
        ffi::EVENT_PROPERTY_CHANGE => {
            // SAFETY: PROPERTY_CHANGE carries an mpv_event_property.
            let prop = unsafe { &*event.data.cast::<ffi::mpv_event_property>() };
            // SAFETY: `data` matches `format` (NONE means unavailable).
            let value = unsafe { Node::from_data(prop.format, prop.data) };
            let index = usize::try_from(event.reply_userdata)
                .unwrap_or(0)
                .wrapping_sub(1);
            let Some((name, _)) = OBSERVED.get(index) else {
                return false;
            };
            let name = name.to_str().unwrap_or_default();
            if name == "dwidth" || name == "dheight" {
                let v = value
                    .as_i64()
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
                if name == "dwidth" {
                    video.width = v
                } else {
                    video.height = v
                }
                let size = video.size();
                shared.state().video_size = size;
                shared.render.set_video_size(size);
                return true;
            }
            if name == "seeking" {
                video.observed_seeking = value.as_bool();
                return seek_changed(mpv, shared, video, video.observed_seeking);
            }
            if name == "duration" && video.open_ended_transport {
                return false;
            }
            if name == "time-pos" && !video.accept_position(shared, value.as_f64()) {
                return false;
            }
            if name == "eof-reached" && value.as_bool() {
                let target = shared.transport().seek_target;
                let duration = shared.state().duration;
                // Without a duration only a warning tells a lost connection
                // from the end of a broadcast.
                if duration.is_none_or(|end| video.short_of(end, target)) {
                    video.held.get_or_insert_with(Instant::now);
                    return false;
                }
                return video.finish(mpv, shared);
            }
            // mpv pauses at the end of every entry.
            if name == "pause" && value.as_bool() && !shared.transport().paused && has_next(mpv) {
                return false;
            }
            let mut state = shared.state();
            apply_property(&mut state, name, &value);
            // Select the transform from the decoder. Check its result
            // separately to avoid a reconfiguration loop.
            if name.starts_with("video-dec-params/") && value.as_str().is_some() {
                video.update_color(mpv, &state);
            } else if name == "time-pos" {
                video.check_conversion(mpv, &state);
            }
            true
        }
        ffi::EVENT_HOOK => {
            // SAFETY: only on_load is registered. A HOOK event includes the
            // hook ID for this handle, valid until the next mpv_wait_event.
            let hook = unsafe { &*event.data.cast::<ffi::mpv_event_hook>() };
            let mut batch = shared.transport();
            if !batch.accepts(video.entry) || batch.prepare(mpv, video.entry).is_err() {
                mpv.reject_load();
            }
            // SAFETY: continue exactly once with the ID from this hook event.
            unsafe { ffi::mpv_hook_continue(mpv.raw(), hook.id) };
            false
        }
        ffi::EVENT_START_FILE => {
            // SAFETY: START_FILE carries an mpv_event_start_file.
            video.entry =
                unsafe { &*event.data.cast::<ffi::mpv_event_start_file>() }.playlist_entry_id;
            let mut batch = shared.transport();
            if !batch.accepts(video.entry) {
                return false;
            }
            video.filter = "";
            video.open_ended_transport = false;
            video.played = Some(0.);
            batch.seek_target = batch.start;
            video.lost_request = false;
            video.held = None;
            shared.render.clear();
            let mut st = shared.state();
            *st = PlaybackState {
                idle: false,
                loading: true,
                renderer: st.renderer,
                gpu: st.gpu.clone(),
                // The VO survives file changes. mpv only reports a new
                // value when the output actually changes or goes away.
                video_size: video.size(),
                output_matrix: st.output_matrix.take(),
                output_transfer: st.output_transfer.take(),
                paused: st.paused,
                volume: st.volume,
                muted: st.muted,
                speed: st.speed,
                subtitle_delay: st.subtitle_delay,
                ..PlaybackState::default()
            };
            true
        }
        ffi::EVENT_FILE_LOADED => {
            // For a nonseekable MPEG transport stream mpv reports the end
            // of the buffered packets as the duration. It moves as data
            // arrives and cannot be used as a watched threshold.
            let open_ended = mpv.property(c"file-format").as_deref() == Some("mpegts")
                && (mpv.property(c"seekable").as_deref() == Some("no")
                    || mpv.property(c"partially-seekable").as_deref() == Some("yes"));
            // The first position can arrive before mpv reports the duration.
            let duration = mpv.property(c"duration").and_then(|v| v.parse().ok());
            let mut batch = shared.transport();
            if !batch.accepts(video.entry) {
                return false;
            }
            batch.loaded();
            video.open_ended_transport = open_ended;
            let mut state = shared.state();
            state.duration = duration.filter(|_| !open_ended);
            state.loading = false;
            true
        }
        ffi::EVENT_END_FILE => {
            // SAFETY: END_FILE carries an mpv_event_end_file.
            let end = unsafe { &*event.data.cast::<ffi::mpv_event_end_file>() };
            let mut batch = shared.transport();
            if !batch.finish(mpv, end) {
                return false;
            }
            // Drop frames the VO rendered between a stop request and here.
            shared.render.clear();
            let mut st = shared.state();
            if end.reason == ffi::END_FILE_REASON_ERROR {
                st.error = Some(PlaybackError {
                    kind: ErrorKind::Load,
                    message: error_string(end.error),
                });
                st.idle = true;
                st.loading = false;
            }
            true
        }
        ffi::EVENT_COMMAND_REPLY if event.reply_userdata != 0 => {
            let mut batch = shared.transport();
            let kind = match event.reply_userdata {
                REPLY_SUBTITLE if event.error < 0 => ErrorKind::Subtitle,
                tag if batch.awaiting(tag) => {
                    if event.error >= 0 {
                        // SAFETY: a successful COMMAND_REPLY carries an mpv_event_command
                        // whose result is valid until the next call to mpv_wait_event.
                        let result = unsafe {
                            let reply = &*event.data.cast::<ffi::mpv_event_command>();
                            Node::from_node(&reply.result)
                        };
                        batch.assigned(result.get("playlist_entry_id").and_then(Node::as_i64));
                        return false;
                    }
                    batch.cancel();
                    ErrorKind::Load
                }
                _ => return false,
            };
            let mut st = shared.state();
            if kind == ErrorKind::Load {
                st.idle = true;
                st.loading = false;
            }
            st.error = Some(PlaybackError {
                kind,
                message: error_string(event.error),
            });
            true
        }
        _ => false,
    }
}

fn apply_property(st: &mut PlaybackState, name: &str, value: &Node) {
    match name {
        "time-pos" => st.position = value.as_f64(),
        "duration" => st.duration = value.as_f64(),
        "container-fps" => {
            st.frame_rate = value.as_f64().filter(|fps| *fps > 0.0 && *fps <= 1000.0)
        }
        "file-size" => st.file_size = value.as_i64().filter(|size| *size > 0).map(|n| n as u64),
        "pause" => st.paused = value.as_bool(),
        "paused-for-cache" => st.buffering = value.as_bool(),
        "cache-buffering-state" => {
            st.buffering_percent = value.as_i64().map(|v| v.clamp(0, 100) as u8);
        }
        "eof-reached" => st.eof = value.as_bool(),
        "demuxer-cache-time" => st.buffered_until = value.as_f64(),
        "volume" => st.volume = value.as_f64().unwrap_or(st.volume),
        "mute" => st.muted = value.as_bool(),
        "speed" => st.speed = value.as_f64().unwrap_or(st.speed),
        "sub-delay" => st.subtitle_delay = value.as_f64().unwrap_or(st.subtitle_delay),
        "video-dec-params/gamma" => st.transfer = value.as_str().map(str::to_owned),
        "video-dec-params/colormatrix" => st.color_matrix = value.as_str().map(str::to_owned),
        "video-out-params/colormatrix" => st.output_matrix = value.as_str().map(str::to_owned),
        "video-out-params/gamma" => st.output_transfer = value.as_str().map(str::to_owned),
        "video-dec-params/pixelformat" => st.pixel_format = value.as_str().map(str::to_owned),
        "hwdec-current" => {
            st.hwdec = value
                .as_str()
                .filter(|s| !s.is_empty() && *s != "no")
                .map(str::to_owned)
        }
        "frame-drop-count" => st.dropped_frames = value.as_i64().unwrap_or_default().max(0) as u64,
        "decoder-frame-drop-count" => {
            st.decoder_drops = value.as_i64().unwrap_or_default().max(0) as u64
        }
        "avsync" => st.av_sync = value.as_f64().filter(|n| n.is_finite()),
        "track-list" => st.tracks = parse_tracks(value),
        _ => {}
    }
}

/// Converts mpv's `track-list`, deliberately skipping `external-filename`
/// (it may contain a URL with credentials).
fn parse_tracks(list: &Node) -> Vec<Track> {
    let Node::Array(items) = list else {
        return Vec::new();
    };
    let text = |t: &Node, key| t.get(key).and_then(Node::as_str).map(str::to_owned);
    let flag = |t: &Node, key| t.get(key).is_some_and(Node::as_bool);
    items
        .iter()
        .filter_map(|t| {
            let kind = match t.get("type")?.as_str()? {
                "video" => TrackKind::Video,
                "audio" => TrackKind::Audio,
                "sub" => TrackKind::Subtitle,
                _ => return None,
            };
            Some(Track {
                id: t.get("id")?.as_i64()?,
                kind,
                title: text(t, "title").filter(|s| !s.is_empty()),
                language: text(t, "lang").filter(|s| !s.is_empty()),
                codec: text(t, "codec"),
                selected: flag(t, "selected"),
                default: flag(t, "default"),
                forced: flag(t, "forced"),
                external: flag(t, "external"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_only_the_active_source() {
        let mut video = Video::default();
        let mut state = PlaybackState {
            renderer: Renderer::Hdr(420),
            ..Default::default()
        };
        let field = |state: &mut PlaybackState, name, value: &str| {
            apply_property(state, name, &Node::Str(value.into()))
        };
        field(&mut state, "video-dec-params/gamma", "pq");
        field(&mut state, "video-dec-params/pixelformat", "cuda");
        assert_eq!(video.filter_for(&state), "");
        field(&mut state, "video-dec-params/colormatrix", "dolbyvision");
        field(&mut state, "video-out-params/colormatrix", "bt.2020-ncl");
        assert_eq!(video.filter_for(&state), DOLBY_VISION_HW);
        field(&mut state, "video-dec-params/pixelformat", "p010");
        assert_eq!(video.filter_for(&state), DOLBY_VISION);
        field(&mut state, "video-dec-params/colormatrix", "bt.2020-ncl");
        assert_eq!(video.filter_for(&state), "");
        state.renderer = Renderer::Software;
        assert_eq!(video.filter_for(&state), SOFTWARE_PQ);
        field(&mut state, "video-dec-params/colormatrix", "dolbyvision");
        assert_eq!(video.filter_for(&state), "");
        field(&mut state, "video-dec-params/colormatrix", "bt.2020-ncl");
        field(&mut state, "video-dec-params/gamma", "hlg");
        assert_eq!(video.filter_for(&state), SOFTWARE_HLG);
        video.map_in_filter = true;
        assert_eq!(video.filter_for(&state), HDR_FILTER);
        field(&mut state, "video-dec-params/gamma", "bt.1886");
        assert_eq!(video.filter_for(&state), "");
    }

    #[test]
    fn parses_tracks_without_external_filename() {
        let track = |kind: &str, id, extra: Vec<(String, Node)>| {
            let mut entries = vec![
                ("type".to_owned(), Node::Str(kind.into())),
                ("id".to_owned(), Node::Int(id)),
            ];
            entries.extend(extra);
            Node::Map(entries)
        };
        let list = Node::Array(vec![
            track("video", 1, vec![("codec".into(), Node::Str("h264".into()))]),
            track(
                "sub",
                2,
                vec![
                    ("selected".into(), Node::Flag(true)),
                    ("external".into(), Node::Flag(true)),
                    ("title".into(), Node::Str("English".into())),
                    (
                        "external-filename".into(),
                        Node::Str("https://u:p@host/s.srt".into()),
                    ),
                ],
            ),
            track("mystery", 3, vec![]),
        ]);
        let tracks = parse_tracks(&list);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].kind, TrackKind::Video);
        assert_eq!(tracks[0].codec.as_deref(), Some("h264"));
        let sub = &tracks[1];
        assert!(sub.selected && sub.external && sub.kind == TrackKind::Subtitle);
        assert_eq!(sub.title.as_deref(), Some("English"));
        assert!(!format!("{tracks:?}").contains("host"));
    }
}

//! Configure each entry before mpv opens it, including entries in a playlist.
use std::sync::OnceLock;

use crate::{Error, NETWORK_PROTOCOLS, ffi, is_dash, is_network, mpv::Mpv};

/// Command tags below this are reserved for controls and subtitles.
const FIRST_LOAD: u64 = 2;

/// Held across each open, stop or pause operation. The event thread takes
/// the same lock so a format retry cannot replace a newer selection.
pub(super) struct Transport {
    normal_formats: Option<&'static str>,
    serial: u64,
    selection: Selection,
    remote: bool,
    headers: Vec<String>,
    read_ahead: Option<u64>,
    /// The requested position, until the video has loaded.
    pub start: Option<f64>,
    playlist_index: Option<usize>,
    retry_unknown: bool,
    /// The pause state requested by the user. mpv also pauses at the end.
    pub paused: bool,
    /// A requested position that playback has not reached yet.
    pub seek_target: Option<f64>,
}

enum Selection {
    Stopped,
    AwaitingReply,
    Entry(i64),
    Retrying(i64),
    // Restarting the same entry sends END_FILE for the old decoder first.
    Reloading(i64),
    // Stay on this entry for the user's next Retry. A video that cannot
    // load must never start the next one.
    Failed(i64),
    // mpv can expand a playlist into entries without another loadfile.
    Playlist,
}

impl Transport {
    pub fn new(mpv: &Mpv) -> Self {
        static NORMAL: OnceLock<Option<String>> = OnceLock::new();
        let normal_formats = NORMAL.get_or_init(|| {
            let names = mpv.property(c"demuxer-lavf-list")?;
            let mut formats: Vec<_> = names.split(',').collect();
            let dash = formats.iter().position(|name| *name == "dash")?;
            formats.remove(dash);
            (!formats.is_empty()).then(|| formats.join(","))
        });
        Self {
            normal_formats: normal_formats.as_deref(),
            serial: FIRST_LOAD - 1,
            selection: Selection::Stopped,
            remote: false,
            headers: Vec::new(),
            read_ahead: None,
            start: None,
            playlist_index: None,
            retry_unknown: false,
            paused: false,
            seek_target: None,
        }
    }

    pub fn cancel(&mut self) {
        self.selection = Selection::Stopped;
        self.headers.clear();
        self.read_ahead = None;
        self.start = None;
        self.playlist_index = None;
        self.retry_unknown = false;
        self.seek_target = None;
    }

    pub fn open(
        &mut self,
        mpv: &Mpv,
        source: &str,
        start: Option<f64>,
        headers: Vec<String>,
        read_ahead: Option<u64>,
    ) -> Result<(), Error> {
        self.cancel();
        self.serial = self.serial.wrapping_add(1).max(FIRST_LOAD);
        mpv.command(self.serial, &["loadfile", source, "replace"])?;
        self.start = start;
        self.selection = Selection::AwaitingReply;
        self.remote = is_network(source);
        self.headers = headers;
        self.read_ahead = read_ahead;
        Ok(())
    }

    pub fn reload(&mut self, mpv: &Mpv, start: f64) -> Result<(), Error> {
        let (Selection::Entry(entry) | Selection::Failed(entry)) = self.selection else {
            return Err(Error::NoMedia);
        };
        // "current" no longer points to this item after a failed reload.
        let index = self.playlist_index.ok_or(Error::NoMedia)?;
        self.serial = self.serial.wrapping_add(1).max(FIRST_LOAD);
        mpv.command(self.serial, &["playlist-play-index", &index.to_string()])?;
        self.start = Some(start);
        self.seek_target = None;
        self.selection = Selection::Reloading(entry);
        Ok(())
    }

    /// The loadfile reply maps our request tag to mpv's playlist entry.
    pub fn awaiting(&self, tag: u64) -> bool {
        self.serial == tag
            && matches!(
                self.selection,
                Selection::AwaitingReply | Selection::Retrying(_) | Selection::Reloading(_)
            )
    }

    pub fn assigned(&mut self, entry: Option<i64>) {
        if matches!(self.selection, Selection::AwaitingReply) {
            self.selection = entry.map_or(Selection::Playlist, Selection::Entry);
        }
    }

    pub fn accepts(&self, entry: i64) -> bool {
        match self.selection {
            Selection::Stopped | Selection::AwaitingReply | Selection::Failed(_) => false,
            Selection::Entry(id) | Selection::Retrying(id) | Selection::Reloading(id) => {
                id == entry
            }
            Selection::Playlist => true,
        }
    }

    /// Called inside mpv's on_load hook. All options are file-local and
    /// applied synchronously before opening the URL or any of its segments.
    pub fn prepare(&mut self, mpv: &Mpv, entry: i64) -> Result<(), Error> {
        let path = mpv
            .property(c"stream-open-filename")
            .ok_or(Error::UnsupportedSource)?;
        let dash = matches!(self.selection, Selection::Retrying(_)) || is_dash(&path);
        self.selection = Selection::Entry(entry);
        self.playlist_index = mpv.property(c"playlist-pos").and_then(|p| p.parse().ok());
        self.retry_unknown = false;
        // An M3U expansion drops loadfile's options. Carry the position
        // through redirects and format retries until actual media loads.
        if let Some(start) = self.start {
            mpv.load_number(c"file-local-options/start", start)?;
        }
        if let Some(bytes) = self.read_ahead {
            mpv.load_number(c"file-local-options/demuxer-max-bytes", bytes)?;
        }
        if !self.headers.is_empty() {
            let headers: Vec<_> = self.headers.iter().map(String::as_str).collect();
            mpv.load_option(c"file-local-options/http-header-fields", &[], &headers)?;
        }
        let remote = self.remote || is_network(&path);
        let mut keys = Vec::with_capacity(2);
        let mut values = Vec::with_capacity(2);
        if remote {
            keys.push("protocol_whitelist");
            values.push(NETWORK_PROTOCOLS);
        }
        if dash {
            // FFmpeg 9.1 can loop in its outer packet parser when a seek or
            // stop interrupts a DASH segment. The inner MP4/WebM demuxer
            // already supplies complete packets and timestamps.
            keys.push("fflags");
            values.push("+noparse+nofillin");
        } else if remote
            && let Some(formats) = self.normal_formats
            && self.playlist_index.is_some()
        {
            // Keep normal parsing for HLS, transport streams and raw video.
            // DASH is declined before any of its segments are requested.
            keys.push("format_whitelist");
            values.push(formats);
            self.retry_unknown = true;
        }
        if !keys.is_empty() {
            mpv.load_option(c"file-local-options/demuxer-lavf-o", &keys, &values)?;
        }
        Ok(())
    }

    pub fn loaded(&mut self) {
        self.start = None;
        self.retry_unknown = false;
    }

    /// The connection was lost and mpv took it for the end of this entry.
    /// Unload it, but keep it selected for a reload.
    pub fn interrupt(&mut self, mpv: &Mpv, entry: i64) -> bool {
        if !self.accepts(entry) {
            return false;
        }
        self.selection = Selection::Failed(entry);
        self.seek_target = None;
        let _ = mpv.idle_playlist();
        // Undo the pause that mpv applies at the end of a file.
        let _ = mpv.set_string("pause", crate::yes_no(self.paused));
        true
    }

    /// Suppress obsolete events and a recoverable format error. Restarting the
    /// entry preserves the current pause state and the rest of the playlist.
    pub fn finish(&mut self, mpv: &Mpv, end: &ffi::mpv_event_end_file) -> bool {
        if matches!(self.selection, Selection::Reloading(_)) || !self.accepts(end.playlist_entry_id)
        {
            return false;
        }
        self.selection = if end.reason == ffi::END_FILE_REASON_ERROR {
            Selection::Failed(end.playlist_entry_id)
        } else {
            Selection::Playlist
        };
        if std::mem::take(&mut self.retry_unknown)
            && let Some(index) = self.playlist_index
            && end.reason == ffi::END_FILE_REASON_ERROR
            && end.error == ffi::ERROR_UNKNOWN_FORMAT
            && mpv
                .command(self.serial, &["playlist-play-index", &index.to_string()])
                .is_ok()
        {
            self.selection = Selection::Retrying(end.playlist_entry_id);
            return false;
        }
        if end.reason == ffi::END_FILE_REASON_ERROR {
            // mpv may already have queued the next START_FILE. Keep that
            // entry out of the load hook and leave the playlist intact.
            let _ = mpv.idle_playlist();
        }
        if end.reason != ffi::END_FILE_REASON_REDIRECT {
            self.start = None;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Player, PlayerConfig};

    #[test]
    fn queued_format_error_is_obsolete_after_stop_or_replacement() {
        let player = Player::new(PlayerConfig {
            audio_output: Some("null".into()),
            ..Default::default()
        })
        .unwrap();
        let mut batch = player.shared().transport();
        batch.selection = Selection::Entry(7);
        batch.playlist_index = Some(0);
        batch.retry_unknown = true;
        let delayed = ffi::mpv_event_end_file {
            reason: ffi::END_FILE_REASON_ERROR,
            error: ffi::ERROR_UNKNOWN_FORMAT,
            playlist_entry_id: 7,
            playlist_insert_id: 0,
            playlist_insert_num_entries: 0,
        };
        batch.cancel();
        assert!(!batch.finish(player.mpv(), &delayed));
        assert!(matches!(batch.selection, Selection::Stopped));

        batch.selection = Selection::AwaitingReply;
        batch.start = Some(10.);
        assert!(!batch.finish(player.mpv(), &delayed));
        batch.assigned(Some(8));
        batch.playlist_index = Some(1);
        batch.retry_unknown = true;
        assert!(!batch.finish(player.mpv(), &delayed));
        assert!(matches!(batch.selection, Selection::Entry(8)));
        assert_eq!(batch.playlist_index, Some(1));
        assert!(batch.retry_unknown);
        assert_eq!(batch.start, Some(10.));
    }
}

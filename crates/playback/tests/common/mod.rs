//! Shared helpers: ffmpeg fixtures and a callback-driven wait loop.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rune_playback::{DecoderOptions, PlaybackState, Player, PlayerConfig, VideoFrame};

pub fn tmp() -> PathBuf {
    // Cargo releases its build lock before running the tests. Concurrent
    // binaries must never replace each other's manifests or media segments.
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("rune-playback")
        .join(std::process::id().to_string())
}

pub fn ffmpeg(args: &[&str]) {
    let status = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-nostdin"])
        .args(args)
        .status()
        .expect("ffmpeg must be installed");
    assert!(status.success(), "ffmpeg failed: {args:?}");
}

/// 3 s 320x240 test pattern with two audio tracks (eng 440 Hz, fra 880 Hz).
pub fn video() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pattern.mkv");
        let out = path.to_str().unwrap();
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=25:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=3",
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-c:v",
            "mpeg4",
            "-q:v",
            "4",
            "-c:a",
            "mp2",
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:a:1",
            "language=fra",
            "-metadata:s:a:1",
            "title=French",
            out,
        ]);
        path
    })
}

pub fn subtitle() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("subs.srt");
        std::fs::write(
            &path,
            "1\n00:00:00,000 --> 00:00:10,000\nSUBTITLE TEXT WWWW\n",
        )
        .unwrap();
        path
    })
}

pub struct Harness {
    pub player: Player,
    pub calls: Arc<AtomicUsize>,
    wake: Receiver<()>,
}

impl Harness {
    pub fn new(max_frame_size: (u32, u32)) -> Self {
        Self::with_decoder(max_frame_size, DecoderOptions::default())
    }

    pub fn with_decoder(max_frame_size: (u32, u32), decoder: DecoderOptions) -> Self {
        Self::with_output(
            max_frame_size,
            decoder,
            rune_playback::VideoOutput::Software,
        )
    }

    pub fn with_output(
        max_frame_size: (u32, u32),
        decoder: DecoderOptions,
        output: rune_playback::VideoOutput,
    ) -> Self {
        let (tx, wake) = sync_channel(1);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let player = Player::with_output(
            PlayerConfig {
                audio_output: Some("null".into()),
                max_frame_size,
                on_redraw: Some(Arc::new(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let _ = tx.try_send(());
                })),
            },
            decoder,
            &Default::default(),
            output,
        )
        .expect("player");
        Self {
            player,
            calls,
            wake,
        }
    }

    /// Waits (driven by the redraw callback, no busy loop) until `pred` holds.
    pub fn wait(
        &self,
        what: &str,
        pred: impl Fn(&PlaybackState, Option<&VideoFrame>) -> bool,
    ) -> (PlaybackState, Option<Arc<VideoFrame>>) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (state, frame) = (self.player.state(), self.player.latest_frame());
            if pred(&state, frame.as_deref()) {
                return (state, frame);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if let Err(RecvTimeoutError::Timeout) = self.wake.recv_timeout(left)
                && Instant::now() >= deadline
            {
                panic!("timed out waiting for {what}; state: {state:#?}; frame: {frame:?}");
            }
        }
    }
}

pub fn close(a: f64, b: f64, tolerance: f64) -> bool {
    (a - b).abs() <= tolerance
}

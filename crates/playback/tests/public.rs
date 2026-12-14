//! Opt-in playback tests against public sample streams, without a desktop,
//! a Stremio account, or a physical audio output.
use rune_playback::{
    DecoderOptions, OpenOptions, PlaybackState, Player, PlayerConfig, VideoOutput,
};
use std::{
    sync::{
        Arc,
        mpsc::{Receiver, sync_channel},
    },
    time::{Duration, Instant},
};

fn wait(
    player: &Player,
    wake: &Receiver<()>,
    ready: impl Fn(&PlaybackState) -> bool,
) -> Result<PlaybackState, &'static str> {
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let state = player.state();
        if state.error.is_some() {
            return Err("player reported a stream error");
        }
        if ready(&state) {
            return Ok(state);
        }
        if Instant::now() >= deadline
            || wake
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .is_err()
        {
            return Err("no progress within 45 seconds");
        }
    }
}

fn exercise(
    player: &Player,
    wake: &Receiver<()>,
    url: &str,
) -> Result<PlaybackState, &'static str> {
    let start = Instant::now();
    player
        .open(url, &OpenOptions::default())
        .map_err(|_| "open")?;
    let initial = wait(player, wake, |s| {
        !s.loading && s.rendered_frames > 0 && s.position.is_some()
    })?;
    eprintln!(
        "first picture in {:.2}s, {:?} {:?}, {:?}, {:?}, {:?}",
        start.elapsed().as_secs_f64(),
        initial.video_size,
        initial.transfer,
        initial.renderer,
        initial.hwdec,
        initial.frame_rate
    );
    let played = wait(player, wake, |s| {
        s.position.is_some_and(|t| t >= 3.) && s.rendered_frames >= initial.rendered_frames + 25
    })?;
    player.set_paused(true).map_err(|_| "pause")?;
    wait(player, wake, |s| s.paused)?;
    player.seek(15.).map_err(|_| "seek")?;
    wait(player, wake, |s| {
        !s.seeking && s.paused && s.position.is_some_and(|t| (t - 15.).abs() < 0.5)
    })?;
    player.set_paused(false).map_err(|_| "resume")?;
    let resumed = wait(player, wake, |s| {
        s.position.is_some_and(|t| t >= 17.) && s.rendered_frames > played.rendered_frames + 20
    })?;
    eprintln!(
        "resumed at {:.2}s, {} rendered, {} dropped, A/V {:+.1} ms",
        resumed.position.unwrap(),
        resumed.rendered_frames,
        resumed.dropped_frames + resumed.decoder_drops,
        resumed.av_sync.unwrap_or_default() * 1000.
    );
    Ok(resumed)
}

fn stream(url: &str) -> PlaybackState {
    let (tx, rx) = sync_channel(1);
    let player = Player::with_output(
        PlayerConfig {
            audio_output: Some("null".into()),
            max_frame_size: (1920, 1080),
            on_redraw: Some(Arc::new(move || {
                let _ = tx.try_send(());
            })),
        },
        DecoderOptions {
            hardware_decoding: true,
            ..Default::default()
        },
        &Default::default(),
        VideoOutput::OpenGl,
    )
    .unwrap();
    let result = exercise(&player, &rx, url);
    let closing = Instant::now();
    player.shutdown();
    eprintln!("shutdown in {:.3}s", closing.elapsed().as_secs_f64());
    result.unwrap()
}

#[test]
#[ignore = "public Internet test"]
fn mp4() {
    stream("https://media.w3.org/2010/05/sintel/trailer.mp4");
}

#[test]
#[ignore = "public Internet test"]
fn hls() {
    stream("https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8");
}

#[test]
#[ignore = "public Internet test"]
fn dash() {
    let state = stream("https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps.mpd");
    assert!(
        state
            .selected_track(rune_playback::TrackKind::Audio)
            .is_some()
    );
    // A repeated four-second video segment after a seek can leave audio
    // seconds ahead even when the renderer reports zero dropped frames.
    assert!(state.av_sync.is_some_and(|offset| offset.abs() < 0.25));
}

// Direct video renditions from developer.apple.com/streaming/examples.
// These do not contain the audio tracks from the multivariant playlist.
#[test]
#[ignore = "public Internet, hardware OpenGL and FFmpeg with Vulkan libplacebo"]
fn dolby_vision_profile_five() {
    let state = stream(concat!(
        "https://devstreaming-cdn.apple.com/videos/streaming/examples/adv_dv_atmos/",
        "Job2dae5735-d6ca-48ca-91be-0ec0bead535c-107702578-hls_bundle_hdrhls797_dolbyvision/",
        "prog_index.m3u8"
    ));
    assert_eq!(state.color_matrix.as_deref(), Some("dolbyvision"));
    assert_eq!(state.output_matrix.as_deref(), Some("bt.2020-ncl"));
    assert_eq!(state.output_transfer.as_deref(), Some("pq"));
    assert_eq!(state.transfer.as_deref(), Some("pq"));
}

#[test]
#[ignore = "public Internet test"]
fn hdr10_base_layer() {
    let state = stream(concat!(
        "https://devstreaming-cdn.apple.com/videos/streaming/examples/adv_dv_atmos/",
        "Job8208634a-0add-4223-9782-600c14a70339-139240443-hls_bundle_hdrhls797_hdr10plus/",
        "prog_index.m3u8"
    ));
    assert_eq!(state.video_size, Some((3840, 2160)));
    assert_eq!(state.transfer.as_deref(), Some("pq"));
}

#[test]
#[ignore = "public Internet test"]
fn av1() {
    let state = stream(concat!(
        "https://devstreaming-cdn.apple.com/videos/streaming/examples/av1-sample/",
        "Job2dae5735-d6ca-48ca-91be-0ec0bead535c-107702578-hls_bundle_av1hls598_3840_20M/",
        "prog_index.m3u8"
    ));
    assert_eq!(state.video_size, Some((3840, 2160)));
    assert_eq!(
        state
            .selected_track(rune_playback::TrackKind::Video)
            .and_then(|t| t.codec.as_deref()),
        Some("av1")
    );
}

//! Local-file playback, controls, errors and shutdown with ffmpeg fixtures.
mod common;

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use common::{Harness, close, subtitle, video};
use rune_playback::{
    Error, ErrorKind, OpenOptions, Player, PlayerConfig, Rgba, SubtitleStyle, TrackKind,
};

fn path(p: &std::path::Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn plays_local_file_to_eof_with_scaled_rgba_frames() {
    let h = Harness::new((160, 160));
    h.player
        .open(path(video()), &OpenOptions::default())
        .unwrap();

    let (state, frame) = h.wait("first frame", |s, f| !s.loading && f.is_some());
    let frame = frame.unwrap();
    assert_eq!(
        (frame.width, frame.height),
        (160, 120),
        "fit 320x240 into 160x160"
    );
    assert_eq!(frame.pixels.len(), 160 * 120 * 4);
    assert!(
        frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255),
        "opaque alpha"
    );
    let colors: HashSet<_> = frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| [px[0], px[1], px[2]])
        .collect();
    assert!(
        colors.len() > 50,
        "test pattern should be colorful, got {} colors",
        colors.len()
    );
    assert!(
        close(state.duration.unwrap(), 3.0, 0.1),
        "duration {:?}",
        state.duration
    );
    assert_eq!(state.video_size, Some((320, 240)));
    assert_eq!(state.file_size, Some(video().metadata().unwrap().len()));
    assert!(close(state.frame_rate.unwrap(), 25., 0.01));
    assert_eq!(state.tracks_of(TrackKind::Video).count(), 1);
    let audio: Vec<_> = state.tracks_of(TrackKind::Audio).collect();
    assert_eq!(audio.len(), 2);
    assert_eq!(audio[1].language.as_deref(), Some("fra"));
    assert_eq!(audio[1].title.as_deref(), Some("French"));

    let (state, last) = h.wait("eof (paused, last frame kept)", |s, f| {
        s.eof && s.paused && f.is_some()
    });
    assert!(
        state.position.unwrap() > 2.5,
        "position at eof {:?}",
        state.position
    );
    assert!(
        last.unwrap().serial > frame.serial + 20,
        "frames kept coming during playback"
    );
    assert!(state.error.is_none());

    // Replaying after the end needs a seek and an unpause.
    h.player.seek(0.0).unwrap();
    h.player.set_paused(false).unwrap();
    h.wait("replaying", |s, _| {
        !s.eof && !s.paused && s.position.is_some_and(|p| p < 2.0)
    });
}

#[test]
fn replacing_a_finished_video_keeps_dimensions_and_applies_the_new_pause_state() {
    let h = Harness::new((320, 240));
    for (paused, change) in [
        (false, None),
        (false, None),
        (true, None),
        (false, Some(true)),
        (true, Some(false)),
    ] {
        h.player
            .open(
                path(video()),
                &OpenOptions {
                    start_position: Some(2.4),
                    paused,
                    ..Default::default()
                },
            )
            .unwrap();
        if let Some(change) = change {
            h.player.set_paused(change).unwrap();
        }
        let expected = change.unwrap_or(paused);
        let (s, _) = h.wait("replacement picture", |s, f| {
            !s.loading
                && !s.seeking
                && f.is_some()
                && s.position.is_some_and(|p| p >= 2.35)
                && s.paused == expected
        });
        assert!(!s.eof);
        assert_eq!(s.video_size, Some((320, 240)));
        if expected {
            h.player.set_paused(false).unwrap();
        }
        h.wait("replacement reached EOF", |s, _| s.eof && s.paused);
    }
    h.player.shutdown();
}

#[test]
fn player_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Player>();
}

#[test]
fn controls_apply_while_paused() {
    let h = Harness::new((320, 320));
    let options = OpenOptions {
        start_position: Some(1.0),
        paused: true,
        ..Default::default()
    };
    h.player.open(path(video()), &options).unwrap();
    h.wait("paused at 1s", |s, f| {
        !s.loading && s.paused && f.is_some() && s.position.is_some_and(|p| close(p, 1.0, 0.1))
    });

    h.player.set_volume(40.0).unwrap();
    h.player.set_muted(true).unwrap();
    h.player.set_speed(2.0).unwrap();
    h.player.select_audio_track(Some(2)).unwrap();
    h.wait("volume, mute, speed, audio track", |s, _| {
        s.volume == 40.0
            && s.muted
            && s.speed == 2.0
            && s.selected_track(TrackKind::Audio)
                .is_some_and(|t| t.id == 2)
    });

    h.player.seek(2.0).unwrap();
    h.wait("seek to 2s", |s, _| {
        !s.seeking && s.position.is_some_and(|p| close(p, 2.0, 0.1))
    });

    // Resizing re-renders the paused frame at the new size.
    h.player.set_max_frame_size(80, 80);
    let (_, frame) = h.wait("80px frame", |_, f| f.is_some_and(|f| f.width == 80));
    let plain = frame.unwrap();
    assert_eq!(plain.height, 60);

    h.player.set_max_frame_size(320, 320);
    let (_, plain) = h.wait("full size frame", |_, f| f.is_some_and(|f| f.width == 320));
    let plain = plain.unwrap();
    h.player
        .add_subtitle(path(subtitle()), Some("Test subs"), Some("eng"), true)
        .unwrap();
    let (state, _) = h.wait("external subtitle selected", |s, _| {
        s.selected_track(TrackKind::Subtitle)
            .is_some_and(|t| t.external)
    });
    let sub = state.selected_track(TrackKind::Subtitle).unwrap();
    assert_eq!(sub.title.as_deref(), Some("Test subs"));
    assert_eq!(sub.language.as_deref(), Some("eng"));
    let (_, with_subs) = h.wait("frame with subtitle", |_, f| {
        f.is_some_and(|f| f.serial > plain.serial && f.pixels != plain.pixels)
    });

    h.player.set_subtitle_delay(0.5).unwrap();
    h.player.set_subtitle_scale(1.5).unwrap();
    h.player.set_subtitle_position(90.0).unwrap();
    let style = SubtitleStyle {
        font: Some("monospace".into()),
        color: Rgba::new(255, 255, 0, 255),
        background: Some(Rgba::new(0, 0, 0, 200)),
        bold: true,
        ..Default::default()
    };
    h.player.set_subtitle_style(&style).unwrap();
    let with_subs = with_subs.unwrap();
    h.wait("subtitle delay and restyled frame", |s, f| {
        s.subtitle_delay == 0.5 && f.is_some_and(|f| f.pixels != with_subs.pixels)
    });

    h.player.select_subtitle_track(None).unwrap();
    h.wait("subtitles hidden", |s, _| {
        s.selected_track(TrackKind::Subtitle).is_none()
    });

    h.player.set_paused(false).unwrap();
    h.wait("playing again", |s, _| {
        !s.paused && s.position.is_some_and(|p| p > 2.3)
    });

    h.player.stop().unwrap();
    let (state, frame) = h.wait("stopped", |s, f| s.idle && f.is_none());
    assert!(frame.is_none() && state.position.is_none());
    thread::sleep(Duration::from_millis(200));
    assert!(h.player.latest_frame().is_none(), "no frames after stop");
    assert!(h.player.state().idle, "stays idle after stop");
}

#[test]
fn reports_errors_without_paths() {
    let h = Harness::new((160, 160));
    let missing = "/nonexistent/rune-playback-secret-name.mkv";
    h.player.open(missing, &OpenOptions::default()).unwrap();
    let (state, _) = h.wait("load error", |s, _| s.error.is_some());
    let error = state.error.unwrap();
    assert_eq!(error.kind, ErrorKind::Load);
    assert!(state.idle && !state.loading);
    assert!(!error.message.contains("secret"), "{}", error.message);

    // Recovers on the next open; a bad subtitle is a non-fatal error.
    h.player
        .open(path(video()), &OpenOptions::default())
        .unwrap();
    h.wait("playing", |s, f| {
        s.error.is_none() && !s.loading && f.is_some()
    });
    h.player
        .add_subtitle("/nonexistent/subs.srt", None, None, true)
        .unwrap();
    let (state, _) = h.wait("subtitle error", |s, _| s.error.is_some());
    assert_eq!(state.error.unwrap().kind, ErrorKind::Subtitle);
    assert!(!state.idle);
}

#[test]
fn rejects_unsafe_sources_and_headers() {
    let h = Harness::new((160, 160));
    for source in [
        "edl://%10%/etc/passwd",
        "av://lavfi:sine",
        "memory://x",
        "relative.mkv",
    ] {
        assert_eq!(
            h.player.open(source, &OpenOptions::default()),
            Err(Error::UnsupportedSource)
        );
        assert_eq!(
            h.player.add_subtitle(source, None, None, true),
            Err(Error::UnsupportedSource)
        );
    }
    let options = OpenOptions {
        headers: vec![("X-Test".into(), "a\r\nInjected: yes".into())],
        ..Default::default()
    };
    assert_eq!(
        h.player.open("http://127.0.0.1:9/", &options),
        Err(Error::InvalidHeader)
    );
    assert_eq!(h.player.seek(f64::NAN), Err(Error::InvalidArgument));
    assert!(h.player.state().idle);
}

#[test]
fn drop_stops_promptly_and_silences_callbacks() {
    let h = Harness::new((160, 160));
    h.player
        .open(path(video()), &OpenOptions::default())
        .unwrap();
    h.wait("playing", |s, f| !s.loading && f.is_some());
    let common::Harness { player, calls, .. } = h;
    let started = Instant::now();
    drop(player);
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "drop must not block"
    );
    thread::sleep(Duration::from_millis(50));
    let after_drop = calls.load(Ordering::SeqCst);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        after_drop,
        "no callbacks after drop"
    );
}

#[test]
fn shutdown_joins_cleanly_in_any_state() {
    // Idle, loading and playing players all shut down quickly.
    for wait_for_frame in [None, Some(false), Some(true)] {
        let h = Harness::new((160, 160));
        if let Some(wait) = wait_for_frame {
            h.player
                .open(path(video()), &OpenOptions::default())
                .unwrap();
            if wait {
                h.wait("playing", |_, f| f.is_some());
            }
        }
        let started = Instant::now();
        h.player.shutdown();
        assert!(started.elapsed() < Duration::from_secs(5));
    }
    // Without a callback or audio override the player still works.
    let player = Player::new(PlayerConfig {
        audio_output: Some("null".into()),
        ..Default::default()
    })
    .unwrap();
    assert!(player.state().idle && player.latest_frame().is_none());
    player.shutdown();
}

#[test]
fn leaving_playback_releases_the_old_player_without_disturbing_a_new_one() {
    let old = Harness::new((160, 160));
    let new = Harness::new((160, 160));
    let paused = OpenOptions {
        paused: true,
        ..Default::default()
    };
    for h in [&old, &new] {
        h.player.open(path(video()), &paused).unwrap();
        h.wait("paused picture", |s, f| s.paused && f.is_some());
    }
    let first = new.player.latest_frame().unwrap();
    let retiring = thread::spawn(move || old.player.shutdown_and_trim());
    new.player.seek(1.5).unwrap();
    retiring.join().unwrap();
    new.wait("seek after previous player closed", |s, f| {
        s.paused
            && !s.seeking
            && s.position.is_some_and(|p| close(p, 1.5, 0.1))
            && f.is_some_and(|f| f.serial > first.serial)
    });
    new.player.set_paused(false).unwrap();
    new.wait("resumed", |s, _| {
        !s.paused && s.position.is_some_and(|p| p > 1.8)
    });
    new.player.shutdown_and_trim();
}

#[test]
fn applies_selected_mpv_options_before_the_first_frame() {
    let (options, skipped) =
        rune_playback::Tuning::parse("volume=37\nsub-auto=all\nvo=x11\n").unwrap();
    assert_eq!(skipped, 2);
    let player = Player::with_tuning(
        PlayerConfig {
            audio_output: Some("null".into()),
            ..Default::default()
        },
        Default::default(),
        &options,
    )
    .unwrap();
    player
        .open(
            path(video()),
            &OpenOptions {
                paused: true,
                ..Default::default()
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while player.latest_frame().is_none() || !close(player.state().volume, 37., 0.1) {
        assert!(
            Instant::now() < deadline,
            "selected volume must reach libmpv"
        );
        thread::park_timeout(Duration::from_millis(10));
    }
    player.shutdown();
}

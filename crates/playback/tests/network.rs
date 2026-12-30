//! HTTP playback through a local server: headers and the protocol whitelist.
mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use common::{Harness, ffmpeg, tmp};
use rune_playback::{ErrorKind, OpenOptions, Player, PlayerConfig};

/// HLS stream (3 one-second segments) plus a playlist pointing at the same
/// segments through file:// URLs.
fn hls_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tmp().join("hls");
        std::fs::create_dir_all(&dir).unwrap();
        let segment = dir.join("seg%d.ts");
        let index = dir.join("index.m3u8");
        #[rustfmt::skip]
        ffmpeg(&[
            "-f", "lavfi", "-i", "testsrc=size=320x240:rate=25:duration=3",
            "-c:v", "mpeg2video", "-g", "25", "-f", "hls", "-hls_time", "1",
            "-hls_list_size", "0", "-hls_playlist_type", "vod",
            "-hls_segment_filename", segment.to_str().unwrap(), index.to_str().unwrap(),
        ]);
        let playlist = std::fs::read_to_string(&index).unwrap();
        let absolute: String = playlist
            .lines()
            .map(|line| match line.starts_with("seg") {
                true => format!("file://{}\n", dir.join(line).display()),
                false => format!("{line}\n"),
            })
            .collect();
        std::fs::write(dir.join("absolute.m3u8"), absolute).unwrap();
        dir
    })
}

type Requests = Arc<Mutex<Vec<(String, Vec<String>)>>>;

/// Minimal HTTP/1.1 file server that records each request's path and headers.
fn serve(dir: &'static Path) -> (String, Requests) {
    serve_with(dir, |path| {
        if path == "/chunk-stream0-00003.m4s" {
            thread::sleep(Duration::from_secs(2));
        }
    })
}

fn serve_with(
    dir: &'static Path,
    on_request: impl Fn(&str) + Send + Sync + 'static,
) -> (String, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Requests::default();
    let log = Arc::clone(&requests);
    let on_request = Arc::new(on_request);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let log = Arc::clone(&log);
            let on_request = Arc::clone(&on_request);
            thread::spawn(move || {
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).ok();
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut headers = Vec::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    headers.push(line.trim().to_ascii_lowercase());
                }
                log.lock().unwrap().push((path.clone(), headers));
                let mut stream = &stream;
                let filename = path.split('?').next().unwrap().trim_start_matches('/');
                match std::fs::read(dir.join(filename)) {
                    Ok(body) => {
                        let content_type = if filename.ends_with(".m3u") {
                            "Content-Type: audio/x-mpegurl\r\n"
                        } else if body.starts_with(b"#EXTM3U") {
                            "Content-Type: application/vnd.apple.mpegurl\r\n"
                        } else {
                            ""
                        };
                        let head = format!(
                            "HTTP/1.1 200 OK\r\n{content_type}Content-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        if stream.write_all(head.as_bytes()).is_err() {
                            return;
                        }
                        // Hold a DASH segment mid-read and other responses before the body.
                        let split = if filename.ends_with(".m4s") {
                            16_384.min(body.len())
                        } else {
                            0
                        };
                        let (first, rest) = body.split_at(split);
                        let _ = stream.write_all(first);
                        on_request(&path);
                        let _ = stream.write_all(rest);
                    }
                    Err(_) => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
            });
        }
    });
    (base, requests)
}

#[test]
fn a_nonseekable_transport_stream_has_no_fixed_duration() {
    let (base, _) = serve(hls_dir());
    let h = Harness::new((160, 160));
    h.player
        .open(&format!("{base}/seg0.ts"), &OpenOptions::default())
        .unwrap();
    let (state, _) = h.wait("transport stream", |s, f| {
        !s.loading && s.position.is_some_and(|p| p > 0.15) && f.is_some()
    });
    assert!(!state.eof);
    assert_eq!(state.duration, None, "buffered time mistaken for runtime");
    h.wait("transport stream end", |s, _| s.eof);
    let file = hls_dir().join("seg0.ts");
    h.player
        .open(file.to_str().unwrap(), &OpenOptions::default())
        .unwrap();
    let (local, _) = h.wait("seekable file", |s, f| {
        !s.loading && !s.eof && s.position.is_some_and(|p| p > 0.15) && f.is_some()
    });
    assert!(local.duration.is_some_and(|d| d > 0.8 && d < 1.2));
}

#[test]
fn hls_over_http_sends_headers_on_every_request() {
    let (base, requests) = serve(hls_dir());
    let h = Harness::new((160, 160));
    let options = OpenOptions {
        headers: vec![("X-Rune-Test".into(), "token, with: punctuation".into())],
        ..Default::default()
    };
    h.player
        .open(&format!("{base}/index.m3u8"), &options)
        .unwrap();
    let (state, frame) = h.wait("hls frame", |_, f| f.is_some());
    assert_eq!(frame.map(|f| (f.width, f.height)), Some((160, 120)));
    assert!(state.error.is_none());
    h.wait("hls eof", |s, _| s.eof);

    let requests = requests.lock().unwrap();
    let segments = requests.iter().filter(|(p, _)| p.ends_with(".ts")).count();
    assert!(segments >= 3, "segments fetched: {requests:?}");
    for (path, headers) in requests.iter() {
        assert!(
            headers
                .iter()
                .any(|h| h == "x-rune-test: token, with: punctuation"),
            "{path} lacks the header: {headers:?}"
        );
    }
}

#[test]
fn hls_that_loses_its_remaining_segments_is_an_error() {
    let dir = hls_dir();
    let mut playlist = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n");
    playlist += "#EXTINF:1,\nseg0.ts\n";
    for n in 0..5 {
        playlist += &format!("#EXTINF:4,\nlost{n}.ts\n");
    }
    playlist += "#EXT-X-ENDLIST\n";
    std::fs::write(dir.join("lost.m3u8"), playlist).unwrap();
    let (base, _) = serve(dir);
    let h = Harness::new((160, 160));
    h.player
        .open(&format!("{base}/lost.m3u8"), &OpenOptions::default())
        .unwrap();
    let (state, _) = h.wait("lost segments", |s, _| s.eof || s.error.is_some());
    assert_eq!(state.error.map(|e| e.kind), Some(ErrorKind::Load));
    assert!(!state.eof);
}

#[test]
fn a_local_playlist_can_follow_network_playback() {
    let (base, _requests) = serve(hls_dir());
    let h = Harness::new((160, 160));
    h.player
        .open(&format!("{base}/index.m3u8"), &OpenOptions::default())
        .unwrap();
    h.wait("network frame", |_, f| f.is_some());
    h.player.stop().unwrap();
    let index = hls_dir().join("absolute.m3u8");
    h.player
        .open(index.to_str().unwrap(), &OpenOptions::default())
        .unwrap();
    let (state, frame) = h.wait("local HLS", |s, f| {
        s.error.is_some() || (!s.loading && s.position.is_some_and(|p| p > 0.3) && f.is_some())
    });
    assert_eq!(state.error, None);
    assert!(frame.is_some());
}

#[test]
fn remote_playlist_cannot_read_local_files() {
    let (base, requests) = serve(hls_dir());
    let h = Harness::new((160, 160));
    h.player
        .open(&format!("{base}/absolute.m3u8"), &OpenOptions::default())
        .unwrap();
    let (state, _) = h.wait("load failure", |s, f| s.error.is_some() || f.is_some());
    assert_eq!(state.error.map(|e| e.kind), Some(ErrorKind::Load));
    thread::sleep(Duration::from_millis(300));
    assert!(
        h.player.latest_frame().is_none(),
        "no frame decoded from local files"
    );
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|(p, _)| p == "/absolute.m3u8")
    );
}

fn dash_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tmp().join("dash");
        std::fs::create_dir_all(&dir).unwrap();
        let index = dir.join("index.mpd");
        #[rustfmt::skip]
        ffmpeg(&[
            "-f", "lavfi", "-i", "testsrc2=duration=16:size=384x216:rate=30",
            "-f", "lavfi", "-i", "sine=frequency=697:duration=16",
            "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-preset", "ultrafast",
            "-g", "60", "-c:a", "aac", "-f", "dash", "-seg_duration", "2",
            "-use_timeline", "0", "-use_template", "1", "-adaptation_sets",
            "id=0,streams=v id=1,streams=a", index.to_str().unwrap()
        ]);
        std::fs::copy(&index, dir.join("stream")).unwrap();
        for path in ["index.mpd", "stream"] {
            std::fs::write(
                dir.join(format!("{path}.m3u")),
                format!("#EXTM3U\n#EXTINF:-1,Video\n{path}\n"),
            )
            .unwrap();
        }
        dir
    })
}

fn interrupt_dash(path: &str) {
    let (base, requests) = serve(dash_dir());
    let h = Harness::new((160, 90));
    h.player
        .open(
            &format!("{base}/{path}?quality=auto"),
            &OpenOptions {
                headers: vec![("X-Rune-Test".into(), "media".into())],
                ..Default::default()
            },
        )
        .unwrap();
    h.wait("DASH prefetch", |s, f| {
        s.position.is_some_and(|t| t >= 0.6)
            && f.is_some()
            && requests
                .lock()
                .unwrap()
                .iter()
                .any(|(p, _)| p.ends_with("chunk-stream0-00003.m4s"))
    });
    let (send, done) = std::sync::mpsc::channel();
    thread::spawn(move || {
        h.player.shutdown();
        send.send(()).ok();
    });
    done.recv_timeout(Duration::from_secs(4))
        .expect("DASH shutdown stalled");
    let requests = requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|(_, headers)| headers.iter().any(|h| h == "x-rune-test: media"))
    );
    let manifests = requests
        .iter()
        .filter(|(p, _)| p.ends_with("?quality=auto"))
        .count();
    assert_eq!(manifests, if path == "stream" { 2 } else { 1 });
}

#[test]
fn dash_closes_during_a_segment_read() {
    interrupt_dash("index.mpd");
}

#[test]
fn extensionless_dash_closes_during_a_segment_read() {
    interrupt_dash("stream");
}

#[test]
fn a_blocked_seek_reports_completion_only_at_the_decoded_frame() {
    blocked_seek(None);
}

#[test]
fn a_blocked_seek_can_be_retargeted_while_paused() {
    blocked_seek(Some(13.417));
}

fn blocked_seek(second: Option<f64>) {
    // Sample every state change, including the position reported by mpv
    // before it has updated its "seeking" property.
    let (entered, waiting) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let (base, _) = serve_with(dash_dir(), move |path| {
        if path == "/chunk-stream0-00007.m4s" {
            let _ = entered.send(());
            let _ = released
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(12));
        }
    });
    let (notify, updates) = std::sync::mpsc::channel();
    // Keep state snapshots from the event and rendering threads in order.
    let notify = Mutex::new(notify);
    let observed = Arc::new(OnceLock::<std::sync::Weak<Player>>::new());
    let observer = Arc::clone(&observed);
    let player = Arc::new(
        Player::new(PlayerConfig {
            audio_output: Some("null".into()),
            max_frame_size: (160, 90),
            on_redraw: Some(Arc::new(move || {
                if let Some(p) = observer.get().and_then(std::sync::Weak::upgrade) {
                    let sender = notify.lock().unwrap();
                    let s = p.state();
                    let _ = sender.send((Instant::now(), s.position, s.seeking, s.paused));
                }
            })),
        })
        .unwrap(),
    );
    observed.set(Arc::downgrade(&player)).unwrap();
    player
        .open(
            &format!("{base}/index.mpd"),
            &OpenOptions {
                paused: true,
                ..Default::default()
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let next = || {
        updates
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("player update")
    };
    loop {
        let (_, pos, busy, paused) = next();
        if pos.is_some() && !busy && paused && player.latest_frame().is_some() {
            break;
        }
    }
    // Ask for a position between frames of the 30 fps video.
    let target = 12.517;
    player.seek(target).unwrap();
    waiting.recv_timeout(Duration::from_secs(6)).unwrap();
    let mut gate = Some(release);
    let mut retarget = second;
    let mut unblocked = None;
    loop {
        let (sampled, Some(position), busy, paused) = next() else {
            continue;
        };
        if position < 12. {
            continue;
        }
        if !busy {
            assert!(
                unblocked.is_some_and(|when| sampled >= when),
                "reported a completed seek to {position} while the segment was blocked"
            );
            assert!(paused);
            let frame = position * 30.;
            assert!(
                (frame - frame.round()).abs() < 0.05,
                "reported the provisional target {position} as a decoded frame"
            );
            if (position - second.unwrap_or(target)).abs() < 0.1 {
                break;
            }
            assert!(
                (position - target).abs() < 0.1,
                "unexpected time {position}"
            );
        }
        if let Some(next_target) = retarget.take() {
            player.seek(next_target).unwrap();
        }
        // The seek command is asynchronous. Keep the server blocked
        // until mpv itself reports the last requested target as pending.
        if (position - second.unwrap_or(target)).abs() < 0.001
            && let Some(release) = gate.take()
        {
            unblocked = Some(Instant::now());
            drop(release);
        }
    }
}

#[test]
fn reload_bypasses_a_stalled_dash_segment_and_keeps_the_seek() {
    let (entered, stalled) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let resume = Mutex::new(resume);
    let (sent, outcome) = std::sync::mpsc::channel();
    let (base, requests) = serve_with(dash_dir(), move |path| {
        if path == "/chunk-stream0-00003.m4s" {
            let _ = entered.send(());
            let released = resume.lock().unwrap().recv_timeout(Duration::from_secs(7));
            let _ = sent.send(released.is_ok());
        }
    });
    let h = Harness::new((160, 90));
    h.player
        .open(
            &format!("{base}/stream"),
            &OpenOptions {
                headers: vec![("X-Rune-Test".into(), "media, with: punctuation".into())],
                ..Default::default()
            },
        )
        .unwrap();
    stalled.recv_timeout(Duration::from_secs(6)).unwrap();
    h.wait("playback before the gap", |s, f| {
        s.position.is_some_and(|p| p >= 0.5) && f.is_some()
    });
    h.player.set_paused(true).unwrap();
    h.player.set_muted(true).unwrap();
    h.wait("paused", |s, _| s.paused && s.muted);
    h.player.seek(12.).unwrap();
    h.wait("seeking into a later segment", |s, _| s.seeking);
    h.player.reload_at(12.).unwrap();
    let (reloaded, _) = h.wait("paused after the reload", |s, f| {
        !s.loading && !s.seeking && s.position.is_some_and(|p| (p - 12.).abs() < 0.2) && f.is_some()
    });
    assert!(reloaded.paused && reloaded.muted);
    h.player.set_paused(false).unwrap();
    h.wait("playback after the gap", |s, f| {
        !s.seeking && s.position.is_some_and(|p| p > 12.25) && f.is_some()
    });
    release.send(()).unwrap();
    assert!(
        outcome.recv_timeout(Duration::from_secs(2)).unwrap(),
        "reload waited for the stalled segment"
    );
    let requests = requests.lock().unwrap();
    assert!(requests.iter().all(|(_, headers)| {
        headers
            .iter()
            .any(|h| h == "x-rune-test: media, with: punctuation")
    }));
}

#[test]
fn a_failed_reload_can_retry_the_same_entry_without_restarting_the_playlist() {
    retry_entry("one.m3u", "one.mpd", false);
}

#[test]
fn a_failed_manual_reload_waits_for_retry_before_advancing() {
    retry_entry("reload.m3u", "retry", true);
}

fn retry_entry(playlist: &str, filename: &str, with_next: bool) {
    let dir = dash_dir();
    let entry = dir.join(filename);
    std::fs::copy(dir.join("index.mpd"), &entry).unwrap();
    let next = if with_next {
        "#EXTINF:-1,Next\nindex.mpd\n"
    } else {
        ""
    };
    std::fs::write(
        dir.join(playlist),
        format!("#EXTM3U\n#EXTINF:-1,Retry\n{filename}\n{next}"),
    )
    .unwrap();
    let (base, requests) = serve_with(dir, |_| {});
    let h = Harness::new((160, 90));
    h.player
        .open(
            &format!("{base}/{playlist}"),
            &OpenOptions {
                paused: true,
                ..Default::default()
            },
        )
        .unwrap();
    h.wait("playlist entry", |s, f| {
        !s.loading && s.paused && f.is_some()
    });

    h.player.set_muted(true).unwrap();
    h.wait("muted before reload", |s, _| s.muted);
    // The manifest returns 404 until the user explicitly tries again.
    std::fs::remove_file(&entry).unwrap();
    h.player.reload_at(10.).unwrap();
    h.wait("failed reload", |s, _| s.idle && s.error.is_some());
    std::fs::copy(dir.join("index.mpd"), &entry).unwrap();
    h.player.reload_at(10.).unwrap();
    let (s, _) = h.wait("second attempt", |s, f| {
        !s.loading && !s.seeking && f.is_some() && s.position.is_some_and(|p| (p - 10.).abs() < 0.1)
    });
    assert!(s.paused && s.muted && s.error.is_none());
    let count = |name: &str| {
        let path = format!("/{name}");
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == &path)
            .count()
    };
    assert_eq!(count(playlist), 1);
    // Hidden DASH needs an initial format probe on each successful open.
    assert_eq!(
        count(filename),
        if filename.ends_with(".mpd") { 3 } else { 5 }
    );
    assert_eq!(count("index.mpd"), 0, "advanced while retrying");
    if with_next {
        h.player.seek(15.5).unwrap();
        h.player.set_paused(false).unwrap();
        h.wait("normal advancement after retry", |s, f| {
            !s.loading
                && f.is_some()
                && s.position.is_some_and(|p| (0.1..1.5).contains(&p))
                && count("index.mpd") == 1
        });
    }
}

fn dash_in_playlist(entry: &str, expected_requests: usize) {
    let (base, requests) = serve(dash_dir());
    let h = Harness::new((160, 90));
    h.player
        .open(
            &format!("{base}/{entry}.m3u"),
            &OpenOptions {
                headers: vec![("X-Rune-Test".into(), "playlist".into())],
                paused: true,
                start_position: Some(8.),
                ..Default::default()
            },
        )
        .unwrap();
    let (s, _) = h.wait("DASH inside M3U", |s, f| {
        s.error.is_some() || (s.paused && !s.seeking && s.position.is_some() && f.is_some())
    });
    assert_eq!(s.error, None);
    assert!(
        s.position.is_some_and(|p| (p - 8.).abs() < 0.2),
        "resumed at {:?}",
        s.position
    );
    let requests = requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|(_, headers)| headers.iter().any(|h| h == "x-rune-test: playlist"))
    );
    let manifest = format!("/{entry}");
    assert_eq!(
        requests.iter().filter(|(p, _)| *p == manifest).count(),
        expected_requests
    );
}

#[test]
fn playlist_can_open_a_direct_dash_entry() {
    dash_in_playlist("index.mpd", 1);
}

#[test]
fn playlist_can_retry_a_hidden_dash_entry() {
    dash_in_playlist("stream", 2);
}

#[test]
fn dash_retry_leaves_the_next_playlist_entry_playable() {
    let dir = dash_dir();
    // Both entries are seekable for 16 seconds. A leaked 14-second start
    // would be valid on the second entry and skip nearly all of it.
    std::fs::write(
        dir.join("mixed.m3u"),
        "#EXTM3U\n#EXTINF:-1,DASH\nstream\n#EXTINF:-1,Next\nindex.mpd\n",
    )
    .unwrap();
    let (base, requests) = serve(dir);
    let h = Harness::new((160, 120));
    h.player
        .open(
            &format!("{base}/mixed.m3u"),
            &OpenOptions {
                start_position: Some(14.),
                ..Default::default()
            },
        )
        .unwrap();
    let (first, _) = h.wait("first playlist entry", |s, f| {
        s.video_size == Some((384, 216)) && f.is_some() && s.position.is_some_and(|p| p > 0.1)
    });
    assert!(first.position.unwrap() >= 13.9);
    h.wait("next playlist entry", |s, f| {
        !s.loading
            && f.is_some()
            && s.position.is_some_and(|p| (0.1..1.5).contains(&p))
            && requests
                .lock()
                .unwrap()
                .iter()
                .any(|(p, _)| p == "/index.mpd")
    });
    h.player.reload_at(10.).unwrap();
    h.wait("reload the second entry in place", |s, f| {
        !s.loading && f.is_some() && s.position.is_some_and(|p| (10.0..11.0).contains(&p))
    });
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.iter().filter(|(p, _)| p == "/index.mpd").count(),
        2
    );
    assert_eq!(requests.iter().filter(|(p, _)| p == "/stream").count(), 2);
    assert_eq!(
        requests.iter().filter(|(p, _)| p == "/mixed.m3u").count(),
        1
    );
}

#[test]
fn dash_fallback_preserves_pause_resume_position_and_seek() {
    let (base, requests) = serve(dash_dir());
    let h = Harness::new((160, 90));
    h.player
        .open(
            &format!("{base}/stream"),
            &OpenOptions {
                paused: true,
                start_position: Some(8.),
                headers: vec![("X-Rune-Test".into(), "dash".into())],
                ..Default::default()
            },
        )
        .unwrap();
    h.wait("paused DASH resume", |s, f| {
        s.paused && !s.seeking && s.position.is_some_and(|p| (p - 8.).abs() < 0.2) && f.is_some()
    });
    h.player.seek(12.).unwrap();
    h.wait("paused DASH seek", |s, _| {
        s.paused && !s.seeking && s.position.is_some_and(|p| (p - 12.).abs() < 0.2)
    });
    h.player.set_paused(false).unwrap();
    h.wait("resume DASH", |s, _| s.position.is_some_and(|p| p > 12.25));
    let requests = requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|(_, headers)| headers.iter().any(|h| h == "x-rune-test: dash"))
    );
    assert_eq!(requests.iter().filter(|(p, _)| p == "/stream").count(), 2);
}

#[test]
fn invalid_media_does_not_retry_indefinitely() {
    let dir = hls_dir();
    std::fs::write(dir.join("broken"), b"not a video").unwrap();
    let (base, requests) = serve(dir);
    let h = Harness::new((160, 90));
    h.player
        .open(&format!("{base}/broken"), &OpenOptions::default())
        .unwrap();
    h.wait("unrecognized media", |s, _| s.error.is_some());
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[test]
fn extensionless_hls_plays_without_an_extra_request() {
    let dir = hls_dir();
    std::fs::copy(dir.join("index.m3u8"), dir.join("stream")).unwrap();
    let (base, requests) = serve(dir);
    let h = Harness::new((160, 90));
    h.player
        .open(
            &format!("{base}/stream"),
            &OpenOptions {
                paused: true,
                start_position: Some(1.3),
                ..Default::default()
            },
        )
        .unwrap();
    h.wait("HLS frame", |s, f| {
        s.paused && !s.loading && f.is_some() && s.position.is_some_and(|p| (p - 1.3).abs() < 0.2)
    });
    assert_eq!(
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == "/stream")
            .count(),
        1
    );
}

#[test]
fn an_http_failure_is_not_a_format_retry() {
    let (base, requests) = serve(hls_dir());
    let h = Harness::new((160, 90));
    h.player
        .open(&format!("{base}/absent"), &OpenOptions::default())
        .unwrap();
    h.wait("missing media", |s, _| s.error.is_some());
    assert_eq!(requests.lock().unwrap().len(), 1);
}

fn interrupt_pending_open(replace: bool) {
    let (seen, first) = std::sync::mpsc::channel();
    let (send, respond) = std::sync::mpsc::channel();
    let respond = Mutex::new(respond);
    let (base, requests) = serve_with(dash_dir(), move |path| {
        if path == "/stream?first" {
            let _ = seen.send(());
            let _ = respond
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
    });
    let caller = thread::current().id();
    let (blocked, ready) = std::sync::mpsc::channel();
    let (resume, release) = std::sync::mpsc::channel();
    use std::sync::mpsc::{Receiver, Sender};
    let trigger = Arc::new(Mutex::new(None::<(Sender<()>, Receiver<()>)>));
    let gate = trigger.clone();
    let player = Player::new(PlayerConfig {
        audio_output: Some("null".into()),
        max_frame_size: (160, 90),
        on_redraw: Some(Arc::new(move || {
            if thread::current().id() != caller
                && let Some((blocked, release)) = gate.lock().unwrap().take()
            {
                blocked.send(()).unwrap();
                let _ = release.recv_timeout(Duration::from_secs(10));
            }
        })),
    })
    .unwrap();
    player
        .open(&format!("{base}/stream?first"), &OpenOptions::default())
        .unwrap();
    // Stall only event handling. Let mpv process the network response
    // while Stop or a second Open makes its format error obsolete.
    first.recv_timeout(Duration::from_secs(5)).unwrap();
    *trigger.lock().unwrap() = Some((blocked, release));
    player.set_volume(21.).unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    send.send(()).unwrap();
    if replace {
        player
            .open(
                &format!("{base}/stream?second"),
                &OpenOptions {
                    paused: true,
                    start_position: Some(8.),
                    ..Default::default()
                },
            )
            .unwrap();
    } else {
        player.stop().unwrap();
    }
    resume.send(()).unwrap();
    player.set_volume(43.).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let s = player.state();
        assert_eq!(s.error, None);
        if s.volume == 43. && (!replace || player.latest_frame().is_some()) {
            assert!(!s.loading);
            assert_eq!(s.idle, !replace);
            if replace {
                assert!(s.paused && s.position.is_some_and(|p| (p - 8.).abs() < 0.2));
            }
            break;
        }
        assert!(Instant::now() < deadline, "no response to the new command");
        thread::sleep(Duration::from_millis(5));
    }
    player.shutdown();
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|(p, _)| p.ends_with("?first"))
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|(p, _)| p.ends_with("?second"))
            .count(),
        if replace { 2 } else { 0 }
    );
}

#[test]
fn stop_cancels_a_pending_dash_retry() {
    interrupt_pending_open(false);
}

#[test]
fn replacement_cancels_only_the_previous_dash_retry() {
    interrupt_pending_open(true);
}

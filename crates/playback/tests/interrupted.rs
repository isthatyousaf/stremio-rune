//! A server can fail a range request after the video has opened. mpv reports
//! that as the end of the file. The player must report a lost connection.
mod common;

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use common::{Harness, ffmpeg, tmp};
use rune_playback::{ErrorKind, OpenOptions, PlaybackState, Player, PlayerConfig};

const LENGTH: f64 = 60.;

/// Large enough that a distant position always needs another request.
fn video() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        std::fs::create_dir_all(tmp()).unwrap();
        let path = tmp().join("long.mkv");
        #[rustfmt::skip]
        ffmpeg(&[
            "-f", "lavfi", "-i", "testsrc=size=320x240:rate=10:duration=60",
            "-c:v", "rawvideo", "-pix_fmt", "yuv420p", path.to_str().unwrap(),
        ]);
        path
    })
}

struct Server {
    url: String,
    /// Requests numbered from zero fail with 503 inside this range.
    from: Arc<AtomicUsize>,
    until: Arc<AtomicUsize>,
    seen: Arc<AtomicUsize>,
    /// Requests for the second playlist entry.
    next: Arc<AtomicUsize>,
}

impl Server {
    fn new(from: usize, until: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Self {
            url: format!("http://{}/video.mkv", listener.local_addr().unwrap()),
            from: Arc::new(from.into()),
            until: Arc::new(until.into()),
            seen: Arc::default(),
            next: Arc::default(),
        };
        let (from, until) = (server.from.clone(), server.until.clone());
        let (seen, next) = (server.seen.clone(), server.next.clone());
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let (from, until) = (from.clone(), until.clone());
                let (seen, next) = (seen.clone(), next.clone());
                thread::spawn(move || {
                    let mut start = 0;
                    let mut request = String::new();
                    for line in BufReader::new(&stream).lines().map_while(Result::ok) {
                        if line.is_empty() {
                            break;
                        }
                        if request.is_empty() {
                            request.clone_from(&line);
                        }
                        if let Some(range) = line.to_ascii_lowercase().strip_prefix("range: bytes=")
                        {
                            start = range.split('-').next().unwrap().parse().unwrap();
                        }
                    }
                    // Neither the playlist nor its second entry can fail.
                    if request.contains("/list.m3u") {
                        let list = "#EXTM3U\n#EXTINF:-1,One\nvideo.mkv\n#EXTINF:-1,Two\nnext.mkv\n";
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: audio/x-mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{list}",
                            list.len()
                        );
                        return;
                    }
                    if request.contains("/next.mkv") {
                        next.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        return;
                    }
                    let number = seen.fetch_add(1, Ordering::SeqCst);
                    if (from.load(Ordering::SeqCst)..until.load(Ordering::SeqCst)).contains(&number)
                    {
                        let _ = stream.write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nOops",
                        );
                        return;
                    }
                    let mut file = std::fs::File::open(video()).unwrap();
                    let size = file.metadata().unwrap().len();
                    file.seek(SeekFrom::Start(start)).unwrap();
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{}/{size}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        size - 1,
                        size - start
                    );
                    let _ = stream.write_all(head.as_bytes());
                    // About ten seconds at full speed, then a trickle. mpv must
                    // not have a later position in its cache already.
                    let _ = std::io::copy(&mut (&file).take(12 << 20), &mut stream);
                    let mut chunk = [0; 64 << 10];
                    while let Ok(n @ 1..) = file.read(&mut chunk) {
                        if stream.write_all(&chunk[..n]).is_err() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(4));
                    }
                });
            }
        });
        server
    }

    fn fail_from_now(&self) {
        self.from
            .store(self.seen.load(Ordering::SeqCst), Ordering::SeqCst);
        self.until.store(usize::MAX, Ordering::SeqCst);
    }

    fn recover(&self) {
        self.until.store(0, Ordering::SeqCst);
    }
}

/// Fails on the first snapshot that could count as watching to the end.
fn never_ended(state: &PlaybackState) {
    assert!(!state.eof, "a lost connection was reported as the end");
    assert!(
        state.idle || state.position.is_none_or(|p| p < LENGTH - 0.5),
        "a lost connection moved the position to {:?}",
        state.position
    );
}

#[test]
fn a_failed_resume_is_an_error_and_can_be_retried_in_place() {
    failed_resume(30.);
}

#[test]
fn a_failed_resume_near_the_end_is_an_error() {
    failed_resume(LENGTH - 3.);
}

fn failed_resume(position: f64) {
    // The video and its index open. The jump to the saved position fails.
    let server = Server::new(1, usize::MAX);
    let h = Harness::new((160, 120));
    h.player
        .open(
            &server.url,
            &OpenOptions {
                start_position: Some(position),
                ..Default::default()
            },
        )
        .unwrap();
    let (state, _) = h.wait("lost connection", |s, _| {
        never_ended(s);
        s.error.is_some()
    });
    assert_eq!(state.error.map(|e| e.kind), Some(ErrorKind::Load));
    assert!(state.idle && !state.loading && state.position.is_none());

    server.recover();
    h.player.reload_at(position).unwrap();
    let (state, _) = h.wait("playback after retry", |s, f| {
        never_ended(s);
        !s.loading
            && f.is_some()
            && s.position
                .is_some_and(|p| (position + 0.05..position + 5.).contains(&p))
    });
    assert_eq!(state.error, None);
}

#[test]
fn a_failed_seek_is_an_error() {
    failed_seek(40.);
}

#[test]
fn a_failed_seek_near_the_end_is_an_error() {
    failed_seek(LENGTH - 3.);
}

fn failed_seek(position: f64) {
    let server = Server::new(0, 0);
    let h = Harness::new((160, 120));
    h.player.open(&server.url, &OpenOptions::default()).unwrap();
    h.wait("playback", |s, f| {
        f.is_some() && s.position.is_some_and(|p| p > 0.1)
    });
    server.fail_from_now();
    h.player.seek(position).unwrap();
    let (state, _) = h.wait("lost connection", |s, _| {
        never_ended(s);
        s.error.is_some()
    });
    assert_eq!(state.error.map(|e| e.kind), Some(ErrorKind::Load));
    assert!(state.idle);
}

#[test]
fn an_earlier_failure_does_not_hide_the_real_end() {
    // The request for the index fails. mpv recovers and plays to the end.
    let server = Server::new(1, 2);
    let h = Harness::new((160, 120));
    h.player
        .open(
            &server.url,
            &OpenOptions {
                start_position: Some(LENGTH - 1.5),
                ..Default::default()
            },
        )
        .unwrap();
    let (state, _) = h.wait("end of the video", |s, _| s.eof || s.error.is_some());
    assert_eq!(state.error, None);
    assert!(server.seen.load(Ordering::SeqCst) > 2, "no failed request");
}

#[test]
fn seeking_to_the_end_still_ends_the_video() {
    let server = Server::new(1, 2);
    let h = Harness::new((160, 120));
    h.player
        .open(
            &server.url,
            &OpenOptions {
                start_position: Some(20.),
                ..Default::default()
            },
        )
        .unwrap();
    h.wait("playback", |s, f| {
        !s.loading && f.is_some() && s.position.is_some_and(|p| p > 20.05)
    });
    h.player.seek(LENGTH).unwrap();
    let (state, _) = h.wait("end of the video", |s, _| s.eof || s.error.is_some());
    assert_eq!(state.error, None);
}

#[test]
fn a_failed_resume_is_an_error_when_its_events_arrive_together() {
    // A busy event thread sees the jump to the end first, without the
    // duration, the warning or any earlier position.
    for delay in [2, 5, 10, 25, 60] {
        let server = Server::new(1, usize::MAX);
        let caller = thread::current().id();
        let player = Player::new(PlayerConfig {
            audio_output: Some("null".into()),
            max_frame_size: (160, 120),
            on_redraw: Some(Arc::new(move || {
                if thread::current().id() != caller {
                    thread::sleep(Duration::from_millis(delay));
                }
            })),
        })
        .unwrap();
        player
            .open(
                &server.url,
                &OpenOptions {
                    start_position: Some(30.),
                    ..Default::default()
                },
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = player.state();
            never_ended(&state);
            if state.error.is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "no error after {delay} ms");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn a_failed_playlist_entry_does_not_start_the_next_one() {
    let server = Server::new(0, 0);
    let h = Harness::new((160, 120));
    let list = server.url.replace("video.mkv", "list.m3u");
    h.player.open(&list, &OpenOptions::default()).unwrap();
    h.wait("first entry", |s, f| {
        f.is_some() && s.position.is_some_and(|p| p > 0.1)
    });
    server.fail_from_now();
    h.player.seek(40.).unwrap();
    h.wait("lost connection", |s, _| {
        never_ended(s);
        s.error.is_some()
    });
    server.recover();
    h.player.reload_at(LENGTH - 1.).unwrap();
    h.wait("first entry again", |s, f| {
        !s.loading && f.is_some() && s.position.is_some_and(|p| p > LENGTH - 1.)
    });
    assert_eq!(server.next.load(Ordering::SeqCst), 0, "skipped the entry");
    // The second entry starts once the first has really ended.
    h.wait("second entry", |s, _| {
        assert!(!s.eof && !s.paused, "the end of an entry became visible");
        server.next.load(Ordering::SeqCst) > 0
    });
}

#[test]
fn a_truncated_broadcast_is_an_error() {
    let path = tmp().join("live.ts");
    std::fs::create_dir_all(tmp()).unwrap();
    #[rustfmt::skip]
    ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc=size=320x240:rate=25:duration=4",
        "-c:v", "mpeg2video", "-f", "mpegts", path.to_str().unwrap(),
    ]);
    let body = std::fs::read(path).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/live", listener.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            // No ranges. The connection closes long before the promised length.
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len() * 20
            );
            let _ = stream.write_all(&body);
        }
    });
    let h = Harness::new((160, 120));
    h.player.open(&url, &OpenOptions::default()).unwrap();
    let (state, _) = h.wait("lost broadcast", |s, _| s.eof || s.error.is_some());
    assert_eq!(state.error.map(|e| e.kind), Some(ErrorKind::Load));
}

#[test]
fn a_playlist_entry_that_never_opens_does_not_start_the_next_one() {
    let server = Server::new(0, usize::MAX);
    let h = Harness::new((160, 120));
    let list = server.url.replace("video.mkv", "list.m3u");
    h.player.open(&list, &OpenOptions::default()).unwrap();
    h.wait("failed entry", |s, _| s.error.is_some());
    // Leave time for a wrong advance.
    thread::sleep(Duration::from_millis(300));
    assert!(h.player.state().error.is_some());
    assert_eq!(server.next.load(Ordering::SeqCst), 0, "skipped the entry");
    server.recover();
    h.player.reload_at(0.).unwrap();
    h.wait("the same entry", |s, f| !s.loading && f.is_some());
    assert_eq!(server.next.load(Ordering::SeqCst), 0);
}

#[test]
fn the_buffer_grows_to_the_requested_size() {
    let ahead = |bytes| {
        let server = Server::new(0, 0);
        let h = Harness::new((160, 120));
        h.player
            .open(
                &server.url,
                &OpenOptions {
                    paused: true,
                    read_ahead: Some(bytes),
                    ..Default::default()
                },
            )
            .unwrap();
        h.wait("buffer", |s, _| s.buffered_until.is_some_and(|t| t > 2.));
        thread::sleep(Duration::from_millis(1500));
        h.player.state().buffered_until.unwrap()
    };
    // One second of this video is 1.15 MB.
    let small = ahead(8 << 20);
    assert!((4. ..12.).contains(&small), "buffered {small} s");
    let large = ahead(24 << 20);
    assert!((16. ..30.).contains(&large), "buffered {large} s");
}

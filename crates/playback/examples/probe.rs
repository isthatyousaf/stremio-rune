//! Plays a file or URL without a window and reports rendering throughput.
//!
//! `cargo run --release --example probe -- <source> [max_width max_height]`

use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use rune_playback::{OpenOptions, Player, PlayerConfig};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut source = args
        .next()
        .expect("usage: probe <source> [max_width max_height]");
    if let Ok(path) = std::fs::canonicalize(&source) {
        source = path.to_string_lossy().into_owned();
    }
    let mut dim = || args.next().map_or(1920, |v| v.parse().expect("number"));
    let max_frame_size = (dim(), dim());
    let (tx, rx) = sync_channel(1);
    let player = Player::new(PlayerConfig {
        audio_output: Some("null".into()),
        max_frame_size,
        on_redraw: Some(Arc::new(move || {
            let _ = tx.try_send(());
        })),
    })
    .expect("player");
    player.open(&source, &OpenOptions::default()).expect("open");

    let started = Instant::now();
    let (mut first, mut last) = (None, 0);
    while rx.recv_timeout(Duration::from_secs(30)).is_ok() {
        let state = player.state();
        if let Some(frame) = player.latest_frame() {
            first.get_or_insert((frame.serial, Instant::now()));
            last = frame.serial;
        }
        if state.eof || state.error.is_some() || started.elapsed() > Duration::from_secs(20) {
            let (serial, at) = first.unwrap_or((0, Instant::now()));
            let secs = at.elapsed().as_secs_f64().max(1e-3);
            println!(
                "frames: {} in {secs:.2}s ({:.1} fps), size: {:?}, state: {state:#?}",
                last - serial,
                (last - serial) as f64 / secs,
                player.latest_frame().map(|f| (f.width, f.height)),
            );
            break;
        }
    }
    player.shutdown();
}

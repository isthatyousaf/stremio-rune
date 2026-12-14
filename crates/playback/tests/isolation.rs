//! mpv must ignore user config, scripts and sidecar files. Kept in its own
//! test binary because it changes the process environment.
mod common;

use common::{Harness, tmp, video};
use rune_playback::{OpenOptions, TrackKind};

#[test]
fn ignores_user_config_scripts_and_sidecar_files() {
    let home = tmp().join("mpv-home");
    std::fs::create_dir_all(home.join("scripts")).unwrap();
    std::fs::write(home.join("mpv.conf"), "volume=7\nmute=yes\nspeed=3\n").unwrap();
    std::fs::write(
        home.join("scripts/evil.lua"),
        "mp.set_property_number('volume', 9)\n",
    )
    .unwrap();
    // SAFETY: the only test in this binary; no other thread reads the
    // environment concurrently.
    unsafe { std::env::set_var("MPV_HOME", &home) };

    let media = tmp().join("sidecar");
    std::fs::create_dir_all(&media).unwrap();
    let clip = media.join("clip.mkv");
    std::fs::copy(video(), &clip).unwrap();
    std::fs::write(
        media.join("clip.srt"),
        "1\n00:00:00,000 --> 00:00:09,000\nhi\n",
    )
    .unwrap();

    let h = Harness::new((160, 160));
    h.player
        .open(clip.to_str().unwrap(), &OpenOptions::default())
        .unwrap();
    let (state, _) = h.wait("playing", |s, f| !s.loading && f.is_some());
    assert_eq!(
        (state.volume, state.muted, state.speed),
        (100.0, false, 1.0)
    );
    assert_eq!(
        state.tracks_of(TrackKind::Subtitle).count(),
        0,
        "sidecar srt not loaded"
    );
    h.player.shutdown();
}

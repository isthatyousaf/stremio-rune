//! Exercise the Core playback clock without waiting for the decoder.
use super::{REQUESTS, platform, storage, wait};
use crate::{State, engine::Field};
use rune::Runtime;
use stremio_core::{
    constants::LIBRARY_RECENT_STORAGE_KEY,
    models::player::Selected,
    runtime::msg::{Action, ActionCtx, ActionPlayer},
    types::{
        addon::{ResourcePath, ResourceRequest},
        library::{LibraryBucket, LibraryItemState},
        resource::{Stream, StreamSource},
    },
};

fn selection(s: &State, kind: &str, id: &str, video: &str) -> Selected {
    let base = s.core.read().ctx.profile.addons[0].transport_url.clone();
    let request = |resource, id| {
        ResourceRequest::new(
            base.clone(),
            ResourcePath::without_extra(resource, kind, id),
        )
    };
    let stream = Stream {
        source: StreamSource::Url {
            url: "http://127.0.0.1:1/offline".parse().unwrap(),
        },
        ..Default::default()
    };
    crate::playback::selection(
        stream,
        Some(request("meta", id)),
        Some(request("stream", video)),
    )
}

fn tick(s: &State, time: u64) {
    report_time(s, time, 100_000);
}

fn report_time(s: &State, time: u64, duration: u64) {
    s.core.send(
        Field::Player,
        Action::Player(ActionPlayer::TimeChanged {
            time,
            duration,
            device: "Linux".into(),
        }),
    );
}

fn seek(s: &State, time: u64) {
    report_seek(s, time, 100_000);
}

fn report_seek(s: &State, time: u64, duration: u64) {
    s.core.send(
        Field::Player,
        Action::Player(ActionPlayer::Seek {
            time,
            duration,
            device: "Linux".into(),
        }),
    );
}

fn progress(s: &State) -> LibraryItemState {
    s.core
        .read()
        .player
        .library_item
        .as_ref()
        .unwrap()
        .state
        .clone()
}

fn recent() -> LibraryBucket {
    platform::drain();
    let bytes = storage::store()
        .read(LIBRARY_RECENT_STORAGE_KEY)
        .unwrap()
        .unwrap();
    serde_json::from_slice::<LibraryBucket>(&bytes).unwrap()
}

pub(super) fn early_skip(rt: &mut Runtime<State>) {
    rt.update(|s, _| {
        s.play(
            selection(s, "series", "sample:series", "sample:series:1:1"),
            "First".into(),
        );
    });
    wait(rt, |s| {
        let m = s.core.read();
        m.player.next_video.is_some() && m.player.library_item.is_some()
    });
    rt.update(|s, _| {
        tick(s, 0);
        tick(s, 40_000);
        assert_eq!(progress(s).time_watched, 40_000);
        s.core.send(
            Field::Player,
            Action::Player(ActionPlayer::PausedChanged { paused: true }),
        );
        seek(s, 80_000);
        let saved = recent();
        assert_eq!(saved.items["sample:series"].state.time_offset, 80_000);
        assert_eq!(saved.items["sample:series"].state.time_watched, 40_000);
        assert_eq!(
            s.core.read().ctx.library.items["sample:series"]
                .state
                .time_offset,
            40_000
        );
        // A catalog reply can arrive after playback starts.
        s.core.send(Field::Discover, Action::Unload);
        s.discover(None);
    });
    wait(rt, |s| {
        s.core
            .read()
            .discover
            .catalog
            .first()
            .and_then(|page| page.content.as_ref())
            .is_some_and(|c| c.ready().is_some())
    });
    rt.update(|s, _| {
        assert_eq!(
            progress(s).time_offset,
            80_000,
            "an add-on reply reset the playhead"
        );
        // A change to another title must not turn the 40 s skip into time watched.
        s.core.account(ActionCtx::LibraryItemMarkAsWatched {
            id: "sample:one".into(),
            is_watched: true,
        });
        assert_eq!(
            s.core.read().ctx.library.items["sample:one"]
                .state
                .times_watched,
            1
        );
        tick(s, 80_000);
        assert_eq!(
            progress(s).time_watched,
            40_000,
            "a library refresh counted the seek as playback"
        );
        assert_eq!(progress(s).times_watched, 0);
        let saved = recent();
        assert_eq!(saved.items["sample:one"].state.times_watched, 1);
        assert_eq!(
            saved.items["sample:series"].state.time_offset, 80_000,
            "unrelated activity rolled back a paused seek on disk"
        );
        assert!(!REQUESTS.lock().unwrap().iter().any(|(url, body)| {
            url.ends_with("/datastorePut")
                && body["changes"][0]["_id"] == "sample:series"
                && body["changes"][0]["state"]["timeOffset"] == 80_000
        }));
        let p = s.playing.as_mut().unwrap();
        p.state = rune_playback::PlaybackState {
            idle: false,
            position: Some(80.),
            duration: Some(100.),
            ..Default::default()
        };
        s.next_video();
        let model = s.core.read();
        let item = &model.ctx.library.items["sample:series"];
        assert_eq!(
            item.state.times_watched, 0,
            "Skipping at 40% marked an episode watched"
        );
        assert_eq!(item.state.overall_time_watched, 40_000);
        assert_eq!(recent().items["sample:series"].state, item.state);
    });
    episode_transitions(rt);
    // A genuine change to this movie takes effect immediately. Count only
    // the next second played, even if the new record cleared its offset.
    rt.update(|s, _| {
        let movie = selection(s, "movie", "sample:one", "sample:one");
        s.core.load_player(movie, 0);
        seek(s, 80_000);
        assert_eq!(progress(s).time_offset, 80_000);
        s.core.account(ActionCtx::LibraryItemMarkAsWatched {
            id: "sample:one".into(),
            is_watched: true,
        });
        let before = progress(s);
        assert_eq!(before.times_watched, 2);
        assert_eq!(before.time_offset, 0);
        tick(s, 81_000);
        assert_eq!(
            progress(s).time_watched,
            before.time_watched + 1_000,
            "a new revision counted the skipped interval"
        );
        assert_eq!(progress(s).times_watched, 2);
        s.core.send(Field::Player, Action::Unload);
    });
    resume_during_refresh(rt);
}

fn episode_transitions(rt: &mut Runtime<State>) {
    rt.update(|s, _| {
        s.close_player();
        let second = selection(s, "series", "sample:series", "sample:series:1:2");
        s.core.load_player(second, 0);
        assert_eq!(progress(s).duration, 100_000);
        report_time(s, 0, 0);
        report_time(s, 71_000, 0);
        let episode = progress(s);
        assert_eq!(episode.video_id.as_deref(), Some("sample:series:1:2"));
        assert_eq!(episode.time_watched, 71_000);
        assert_eq!(
            episode.times_watched, 0,
            "used the previous episode's threshold"
        );
        assert_eq!(episode.duration, 0);
        report_time(s, 72_000, 200_000);
        assert_eq!(progress(s).duration, 200_000);
        assert_eq!(progress(s).times_watched, 0);
        s.core.send(Field::Player, Action::Unload);
        let second = selection(s, "series", "sample:series", "sample:series:1:2");
        s.core.load_player(second, 72_000);
        report_time(s, 72_000, 0);
        assert_eq!(progress(s).duration, 200_000);
        s.core.send(Field::Player, Action::Unload);

        // Seeking during startup can make the first confirmed timestamp
        // a seek instead of a regular playback update.
        let first = selection(s, "series", "sample:series", "sample:series:1:1");
        s.core.load_player(first, 0);
        seek(s, 12_000);
        let episode = progress(s);
        assert_eq!(episode.video_id.as_deref(), Some("sample:series:1:1"));
        assert_eq!(episode.time_offset, 12_000);
        assert_eq!(episode.time_watched, 0);
        s.core.send(Field::Player, Action::Unload);
        let saved = recent();
        assert_eq!(saved.items["sample:series"].state.time_offset, 12_000);
        assert_eq!(
            saved.items["sample:series"].state.video_id,
            episode.video_id
        );
    });

    // Finishing the first episode switches the saved ID to the second,
    // retaining the previous duration and a one-millisecond marker.
    rt.update(|s, _| {
        let first = selection(s, "series", "sample:series", "sample:series:1:1");
        s.core.load_player(first, 12_000);
    });
    wait(rt, |s| s.core.read().player.next_video.is_some());
    rt.update(|s, _| {
        seek(s, 99_000);
        s.core.send(Field::Player, Action::Unload);
        let saved = recent();
        let episode = &saved.items["sample:series"].state;
        assert_eq!(episode.video_id.as_deref(), Some("sample:series:1:2"));
        assert_eq!(episode.time_offset, 1);
        assert_eq!(episode.duration, 100_000);
        let second = selection(s, "series", "sample:series", "sample:series:1:2");
        s.core.load_player(second, episode.time_offset);
        report_time(s, 1, 0);
        report_time(s, 71_000, 0);
        assert_eq!(progress(s).duration, 0);
        assert_eq!(progress(s).times_watched, 0);
        s.core.send(Field::Player, Action::Unload);
        let saved = recent();
        let episode = &saved.items["sample:series"].state;
        assert_eq!(episode.video_id.as_deref(), Some("sample:series:1:2"));
        assert_eq!(episode.time_offset, 71_000, "unknown duration is not EOF");
        assert_eq!(episode.duration, 0);
        assert_eq!(episode.times_watched, 0);

        let second = selection(s, "series", "sample:series", "sample:series:1:2");
        s.core.load_player(second, episode.time_offset);
        report_time(s, 72_000, 0);
        s.core
            .send(Field::Player, Action::Player(ActionPlayer::Ended));
        s.core.send(Field::Player, Action::Unload);
        assert_eq!(recent().items["sample:series"].state.time_offset, 0);
    });
    stop_before_duration(rt);
}

fn stop_before_duration(rt: &mut Runtime<State>) {
    for advance in [false, true] {
        rt.update(|s, _| {
            let first = selection(s, "series", "sample:series", "sample:series:1:1");
            s.core.load_player(first, if advance { 12_000 } else { 0 });
        });
        wait(rt, |s| s.core.read().player.next_video.is_some());
        rt.update(|s, _| {
            report_time(s, 12_000, 0);
            if advance {
                s.core
                    .send(Field::Player, Action::Player(ActionPlayer::NextVideo));
            }
            s.core.send(Field::Player, Action::Unload);
            let saved = recent();
            let episode = &saved.items["sample:series"].state;
            let (video, offset) = if advance {
                ("sample:series:1:2", 1)
            } else {
                ("sample:series:1:1", 12_000)
            };
            assert_eq!(episode.video_id.as_deref(), Some(video));
            assert_eq!(episode.time_offset, offset);
            assert_eq!(episode.duration, 0);
            assert_eq!(episode.times_watched, 0);
        });
    }

    // After Next, the new episode starts at Core's one-millisecond
    // marker. A failed open and a failed retry must both leave it there.
    for _ in 0..2 {
        rt.update(|s, _| {
            let second = selection(s, "series", "sample:series", "sample:series:1:2");
            s.core.load_player(second, 1);
            assert_eq!(progress(s).time_offset, 1);
            s.core.send(Field::Player, Action::Unload);
            let saved = recent();
            let episode = &saved.items["sample:series"].state;
            assert_eq!(episode.video_id.as_deref(), Some("sample:series:1:2"));
            assert_eq!(
                episode.time_offset, 1,
                "failed open erased Continue Watching"
            );
            assert_eq!(episode.times_watched, 0);
        });
    }
}

fn resume_during_refresh(rt: &mut Runtime<State>) {
    rt.update(|s, _| {
        // A new revision arrives while the decoder is opening at 81 s.
        let movie = selection(s, "movie", "sample:one", "sample:one");
        s.core.load_player(movie, 81_000);
        assert_eq!(progress(s).time_offset, 81_000);
        s.core
            .account(ActionCtx::RewindLibraryItem("sample:one".into()));
        let reset = progress(s);
        assert_eq!(reset.time_offset, 0);
        tick(s, 81_000);
        let first = progress(s);
        assert_eq!(first.time_offset, 81_000);
        assert_eq!(
            first.time_watched, reset.time_watched,
            "resume before the first frame counted as playback"
        );
        assert_eq!(first.times_watched, reset.times_watched);

        // Refresh to a revision ahead of the decoder while the person
        // watching here has already jumped back to 30 s.
        s.core.send(
            Field::Player,
            Action::Player(ActionPlayer::PausedChanged { paused: false }),
        );
        report_seek(s, 30_000, 0);
        assert_eq!(progress(s).duration, 100_000, "lost duration on seek");
        s.core.account(ActionCtx::ToggleLibraryItemNotifications(
            "sample:one".into(),
            true,
        ));
        let ahead = progress(s);
        assert_eq!(ahead.time_offset, 81_000);
        assert!(ahead.no_notif);
        assert_eq!(ahead.duration, 100_000);
        // A reopened decoder can deliver a timestamp before its duration.
        report_time(s, 30_000, 0);
        assert_eq!(progress(s).time_offset, 30_000);
        assert_eq!(progress(s).duration, 100_000, "lost duration on resume");
        report_time(s, 31_000, 0);
        let next = progress(s);
        assert_eq!(
            next.time_offset, 31_000,
            "a later library offset stopped the playhead"
        );
        assert_eq!(next.time_watched, ahead.time_watched + 1000);
        assert_eq!(next.duration, 100_000, "lost duration during playback");
        assert!(next.no_notif);
        s.core.send(
            Field::Player,
            Action::Player(ActionPlayer::PausedChanged { paused: true }),
        );
        assert_eq!(recent().items["sample:one"].state, next);
        s.core.send(Field::Player, Action::Unload);
        assert_eq!(recent().items["sample:one"].state.time_offset, 31_000);

        // A measured duration always supersedes the library value.
        let movie = selection(s, "movie", "sample:one", "sample:one");
        s.core.load_player(movie, 31_000);
        s.core.send(
            Field::Player,
            Action::Player(ActionPlayer::PausedChanged { paused: true }),
        );
        report_time(s, 31_000, 104_000);
        assert_eq!(progress(s).duration, 104_000);
        s.core.send(Field::Player, Action::Unload);
        let saved = recent();
        assert_eq!(saved.items["sample:one"].state.duration, 104_000);
        assert_eq!(saved.items["sample:one"].state.time_offset, 31_000);
    });
}

pub(super) fn save_paused_position(rt: &mut Runtime<State>) {
    rt.update(|s, _| {
        let movie = selection(s, "movie", "sample:one", "sample:one");
        s.core.load_player(movie, 16_000);
        tick(s, 16_000);
        s.core.send(
            Field::Player,
            Action::Player(ActionPlayer::PausedChanged { paused: true }),
        );
    });
    wait(rt, |_| {
        REQUESTS
            .lock()
            .unwrap()
            .iter()
            .any(|(url, _)| url.ends_with("/datastorePut"))
    });
    // Leave without sending Unload. A normal exit would save the latest
    // position to both the account and local storage.
    rt.update(|s, _| {
        seek(s, 80_000);
        assert_eq!(
            s.core.read().ctx.library.items["sample:one"]
                .state
                .time_offset,
            16_000
        );
        let saved = recent();
        assert_eq!(saved.items["sample:one"].state.time_offset, 80_000);
        assert_eq!(saved.items["sample:one"].state.time_watched, 16_000);
        assert!(
            REQUESTS
                .lock()
                .unwrap()
                .iter()
                .filter(|(url, _)| url.ends_with("/datastorePut"))
                .all(|(_, body)| body["changes"][0]["state"]["timeOffset"] == 16_000)
        );
    });
}

//! Playback can move between Core's periodic library updates. Keep the
//! decoder clock independent of the most recently synced position.
use std::time::{Duration, Instant};

use stremio_core::{
    constants::LIBRARY_RECENT_STORAGE_KEY,
    runtime::{
        Effect, EffectFuture, Env, EnvError, Model,
        msg::{Action, ActionPlayer, Event, Internal, Msg},
    },
    types::{
        library::{LibraryBucket, LibraryItem},
        profile::UID,
    },
};

use super::{Desktop, Field, Models};

const SAVE_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(super) struct Progress {
    position: Option<u64>,
    duration: u64,
    last_save: Option<Instant>,
    advancing: bool,
}

impl Progress {
    pub(super) fn starting_at(model: &Models, start_ms: u64) -> Self {
        // Core can advance the episode ID and leave the old duration with
        // a 1 ms offset. Only a real resume has a usable saved duration.
        let duration = current_item(model)
            .filter(|item| !item.is_live() && start_ms > 1 && item.state.time_offset == start_ms)
            .map_or(0, |item| item.state.duration);
        Self {
            position: Some(start_ms),
            duration,
            ..Self::default()
        }
    }

    // Called only for actions addressed to the player. A replacement can
    // start at the same URL, so never infer continuity from the URL.
    pub(super) fn before_player(&mut self, model: &mut Models, message: &mut Msg) -> bool {
        let (position, duration, seek) = match message {
            Msg::Action(Action::Load(_)) => {
                *self = Self::default();
                return false;
            }
            Msg::Action(Action::Player(ActionPlayer::NextVideo)) => {
                // A 1 ms offset can also come from a previous session.
                // Only an explicit Next should advance during unload.
                self.advancing = true;
                return false;
            }
            Msg::Action(Action::Player(ActionPlayer::TimeChanged { time, duration, .. })) => {
                (*time, duration, false)
            }
            Msg::Action(Action::Player(ActionPlayer::Seek { time, duration, .. })) => {
                (*time, duration, true)
            }
            _ => return false,
        };
        if *duration > 0 {
            self.duration = *duration;
        }
        if let Some(item) = &mut model.player.library_item
            && !item.is_live()
            && let Some(stream) = model
                .player
                .selected
                .as_ref()
                .and_then(|s| s.stream_request.as_ref())
        {
            // The decoder can send a timestamp first. Use only a duration
            // known for this load, including on the first frame at zero.
            *duration = self.duration;
            item.state.duration = self.duration;
            if item.state.video_id.as_ref() != Some(&stream.path.id) {
                // Core switches episodes on TimeChanged, but a seek can
                // be the first confirmed position. Keep it on this video.
                if seek {
                    item.advance_to_video(&stream.path.id);
                }
                item.state.time_offset = 0;
            } else if !seek
                && let Some(last) = self.position
                && item.state.time_offset != last
            {
                // A newer library revision can clear or move the resume
                // point. Only count playback after the last local frame.
                item.state.time_offset = last.min(position);
            }
        }
        self.position = Some(position);
        let paused_seek = seek && model.player.paused == Some(true);
        let now = Instant::now();
        let last = self.last_save.get_or_insert(now);
        if !paused_seek && now.duration_since(*last) < SAVE_INTERVAL {
            return false;
        }
        *last = now;
        true
    }

    // Core checks the credits threshold on unload. With no duration every
    // positive offset passes that check. Keep the original library update
    // for an interrupted video, preserving actual end and explicit actions.
    pub(super) fn unload(
        &mut self,
        model: &mut Models,
        message: &Msg,
    ) -> (Vec<Effect>, Vec<Field>) {
        let advancing = std::mem::take(self).advancing;
        let player = &model.player;
        let interrupted = current_item(model)
            .filter(|item| {
                !item.is_live()
                    && item.state.duration == 0
                    && item.state.time_offset > 0
                    && !advancing
                    && !player.ended
                    && !player.marked_video_as_watched
                    && player.marked_season_as_watched.is_none()
            })
            .cloned();
        let (mut effects, fields) = model.update_field(message, &Field::Player);
        if let Some(saved) = interrupted {
            for effect in &mut effects {
                if let Effect::Msg(msg) = effect
                    && let Msg::Internal(Internal::UpdateLibraryItem(item)) = msg.as_mut()
                    && item.id == saved.id
                {
                    *item = saved;
                    break;
                }
            }
        }
        (effects, fields)
    }
}

// Core rebuilds the active item on every resource reply and library
// change. Only overlay pending progress on the same revision. A profile
// reset or a newer revision must use the new library.
pub(super) fn update_all(model: &mut Models, message: &Msg) -> (Vec<Effect>, Vec<Field>) {
    if matches!(
        message,
        Msg::Internal(Internal::ResourceRequestResult(..) | Internal::LibraryChanged(true))
    ) && let Some(item) = pending(model)
    {
        let id = item.id.clone();
        let previous = model.ctx.library.items.insert(id.clone(), item.clone());
        let updated = model.update(message);
        // Restore the synced baseline before handling effects or Core
        // could skip the next real save as an unchanged item.
        let items = &mut model.ctx.library.items;
        match previous {
            Some(saved) => items.insert(id, saved),
            None => items.remove(&id),
        };
        updated
    } else {
        model.update(message)
    }
}

fn current_item(model: &Models) -> Option<&LibraryItem> {
    let item = model.player.library_item.as_ref()?;
    let stream = model.player.selected.as_ref()?.stream_request.as_ref()?;
    if item.state.video_id.as_ref() != Some(&stream.path.id)
        || model.ctx.library.uid != model.ctx.profile.uid()
    {
        return None;
    }
    Some(item)
}

fn pending(model: &Models) -> Option<&LibraryItem> {
    let item = current_item(model)?;
    let saved = model.ctx.library.items.get(&item.id);
    saved
        .is_none_or(|saved| saved.mtime == item.mtime && saved.state != item.state)
        .then_some(item)
}

// Use the same ordered storage queue as pause, logout and profile changes.
// Patch only the existing recent record on the worker. Repartitioning the
// library here could evict a title at the boundary between the two files.
pub(super) fn checkpoint(model: &Models) -> Option<EffectFuture> {
    let mut item = pending(model)?.clone();
    if item.is_live() || item.state.duration == 0 {
        return None;
    }
    item.mtime = item.state.last_watched?;
    let uid = model.ctx.library.uid.clone();
    Some(EffectFuture::Sequential(Box::pin(async move {
        let id = item.id.clone();
        let event = match save(uid, item).await {
            Ok(saved) => Event::LibraryItemsPushedToStorage {
                ids: if saved { vec![id] } else { vec![] },
            },
            Err(error) => Event::Error {
                error: error.into(),
                source: Box::new(Event::LibraryItemsPushedToStorage { ids: vec![id] }),
            },
        };
        Msg::Event(event)
    })))
}

async fn save(uid: UID, item: LibraryItem) -> Result<bool, EnvError> {
    let Some(mut recent) =
        Desktop::get_storage::<LibraryBucket>(LIBRARY_RECENT_STORAGE_KEY).await?
    else {
        return Ok(false);
    };
    if !replace_recent(&mut recent, uid, item) {
        return Ok(false);
    }
    Desktop::set_storage(LIBRARY_RECENT_STORAGE_KEY, Some(&recent)).await?;
    Ok(true)
}

fn replace_recent(recent: &mut LibraryBucket, uid: UID, item: LibraryItem) -> bool {
    if recent.uid == uid
        && let Some(old) = recent.items.get_mut(&item.id)
        && old.mtime < item.mtime
    {
        *old = item;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_only_replaces_an_older_record_for_the_current_profile_and_title() {
        let uid = Some("profile-one".parse().unwrap());
        let first: LibraryItem = serde_json::from_value(serde_json::json!({
            "_id":"first", "name":"First", "type":"movie", "removed":false, "temp":false,
            "_mtime":"2026-01-01T00:00:00.000Z",
            "state":stremio_core::types::library::LibraryItemState::default()
        }))
        .unwrap();
        let mut second = first.clone();
        second.id = "second".into();
        let mut recent = LibraryBucket::new(uid.clone(), vec![first.clone(), second.clone()]);
        let mut progress = first.clone();
        progress.state.time_offset = 30_000;
        assert!(!replace_recent(&mut recent, uid.clone(), progress.clone()));
        progress.mtime += chrono::Duration::seconds(15);
        for other in [None, Some("profile-two".parse().unwrap())] {
            assert!(!replace_recent(&mut recent, other, progress.clone()));
        }
        assert_eq!(recent.items["first"], first);
        assert!(replace_recent(&mut recent, uid.clone(), progress.clone()));
        assert!(!replace_recent(&mut recent, uid.clone(), first));
        let mut missing = progress.clone();
        missing.id = "third".into();
        assert!(!replace_recent(&mut recent, uid, missing));
        assert_eq!(recent.items.len(), 2);
        assert_eq!(recent.items["first"], progress);
        assert_eq!(recent.items["second"], second);
    }
}

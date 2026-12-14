//! Observable session state, updated from receiver and media status messages.

use crate::DEFAULT_MEDIA_RECEIVER;
use serde_json::Value;
use tokio::time::Instant;

#[derive(Clone, Debug, PartialEq)]
pub struct CastStatus {
    pub connection: Connection,
    /// Device volume (the receiver's master volume, not the stream volume).
    pub volume: Volume,
    /// The app running on the device, preferring the Default Media Receiver.
    pub app: Option<ReceiverApp>,
    /// The current media session, if any.
    pub media: Option<MediaStatus>,
    /// Last error reported by the device outside a request (for example a failed
    /// load started elsewhere). Cleared when a new media session starts.
    pub error: Option<String>,
}

impl Default for CastStatus {
    fn default() -> Self {
        Self {
            connection: Connection::Connected,
            volume: Volume::default(),
            app: None,
            media: None,
            error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connected,
    /// `error` is `None` when the sender closed the session itself.
    Disconnected {
        error: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Volume {
    /// 0.0 to 1.0.
    pub level: f32,
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReceiverApp {
    pub app_id: String,
    pub display_name: String,
    pub session_id: String,
    pub transport_id: String,
}

impl ReceiverApp {
    pub fn is_default_media_receiver(&self) -> bool {
        self.app_id == DEFAULT_MEDIA_RECEIVER
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerState {
    Idle,
    Loading,
    Buffering,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleReason {
    Cancelled,
    Interrupted,
    Finished,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaStatus {
    pub session_id: i64,
    pub player_state: PlayerState,
    /// Why the player is idle, when it is.
    pub idle_reason: Option<IdleReason>,
    pub content_id: Option<String>,
    pub title: Option<String>,
    /// Seconds; `None` until known, or for live streams.
    pub duration: Option<f64>,
    /// Position in seconds at `updated_at`; see [`MediaStatus::position`].
    pub current_time: f64,
    pub playback_rate: f64,
    /// Active track ids (subtitle tracks are numbered from 1 in load order).
    pub active_track_ids: Vec<u64>,
    pub updated_at: Instant,
}

impl MediaStatus {
    /// Estimated current position: devices only report it on state changes.
    pub fn position(&self) -> f64 {
        let mut t = self.current_time;
        if self.player_state == PlayerState::Playing {
            t += self.updated_at.elapsed().as_secs_f64() * self.playback_rate;
        }
        self.duration.map_or(t, |d| t.min(d))
    }
}

impl CastStatus {
    /// Applies the `status` object of a `RECEIVER_STATUS` message.
    pub(crate) fn apply_receiver(&mut self, status: &Value) {
        if let Some(volume) = status.get("volume") {
            if let Some(level) = volume["level"].as_f64() {
                self.volume.level = level as f32;
            }
            if let Some(muted) = volume["muted"].as_bool() {
                self.volume.muted = muted;
            }
        }
        let apps = status["applications"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let app = apps
            .iter()
            .find(|a| a["appId"] == DEFAULT_MEDIA_RECEIVER)
            .or(apps.first())
            .and_then(|a| {
                Some(ReceiverApp {
                    app_id: a["appId"].as_str()?.into(),
                    display_name: a["displayName"].as_str().unwrap_or_default().into(),
                    session_id: a["sessionId"].as_str()?.into(),
                    transport_id: a["transportId"].as_str()?.into(),
                })
            });
        if app.as_ref().map(|a| &a.session_id) != self.app.as_ref().map(|a| &a.session_id) {
            self.media = None;
        }
        self.app = app;
    }

    /// Applies a `MEDIA_STATUS` message. Devices omit unchanged `media` fields,
    /// so they are carried over from the previous status of the same session.
    pub(crate) fn apply_media(&mut self, payload: &Value) {
        let Some(entry) = payload["status"].as_array().and_then(|s| s.first()) else {
            if let Some(media) = &mut self.media {
                media.player_state = PlayerState::Idle;
            }
            return;
        };
        let Some(session_id) = entry["mediaSessionId"].as_i64() else {
            return;
        };
        let prev = self.media.take().filter(|m| m.session_id == session_id);
        if prev.is_none() {
            self.error = None;
        }
        let media = &entry["media"];
        let text = |v: &Value| v.as_str().map(String::from);
        self.media = Some(MediaStatus {
            session_id,
            player_state: match entry["playerState"].as_str() {
                Some("PLAYING") => PlayerState::Playing,
                Some("PAUSED") => PlayerState::Paused,
                Some("BUFFERING") => PlayerState::Buffering,
                Some("LOADING") => PlayerState::Loading,
                _ => PlayerState::Idle,
            },
            idle_reason: match entry["idleReason"].as_str() {
                Some("CANCELLED") => Some(IdleReason::Cancelled),
                Some("INTERRUPTED") => Some(IdleReason::Interrupted),
                Some("FINISHED") => Some(IdleReason::Finished),
                Some("ERROR") => Some(IdleReason::Error),
                _ => None,
            },
            content_id: text(&media["contentId"]).or_else(|| prev.as_ref()?.content_id.clone()),
            title: text(&media["metadata"]["title"]).or_else(|| prev.as_ref()?.title.clone()),
            duration: media["duration"]
                .as_f64()
                .or_else(|| prev.as_ref()?.duration),
            current_time: entry["currentTime"].as_f64().unwrap_or(0.0),
            playback_rate: entry["playbackRate"].as_f64().unwrap_or(1.0),
            active_track_ids: match entry["activeTrackIds"].as_array() {
                Some(ids) => ids.iter().filter_map(Value::as_u64).collect(),
                None => prev.map(|p| p.active_track_ids).unwrap_or_default(),
            },
            updated_at: Instant::now(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn dmr(session: &str) -> Value {
        json!({"appId": DEFAULT_MEDIA_RECEIVER, "displayName": "Default Media Receiver",
               "sessionId": session, "transportId": "web-1"})
    }

    #[test]
    fn receiver_status_prefers_default_media_receiver_and_resets_media_on_app_change() {
        let mut s = CastStatus::default();
        s.apply_receiver(&json!({"volume": {"level": 0.25, "muted": true},
            "applications": [{"appId": "E8C28D3C", "sessionId": "x", "transportId": "x"}, dmr("s1")]}));
        assert_eq!(
            s.volume,
            Volume {
                level: 0.25,
                muted: true
            }
        );
        assert_eq!(s.app.as_ref().unwrap().session_id, "s1");

        s.apply_media(&json!({"status": [{"mediaSessionId": 1, "playerState": "PLAYING"}]}));
        s.apply_receiver(&json!({"applications": [dmr("s1")]}));
        assert!(s.media.is_some(), "same app session keeps media");
        assert_eq!(s.volume.level, 0.25, "missing volume keeps the old one");
        s.apply_receiver(&json!({"volume": {"level": 1.0}}));
        assert_eq!(s.app, None);
        assert_eq!(s.media, None);
    }

    #[test]
    fn media_status_merges_partial_updates() {
        let mut s = CastStatus {
            error: Some("old".into()),
            ..Default::default()
        };
        s.apply_media(&json!({"status": [{"mediaSessionId": 3, "playerState": "BUFFERING",
            "currentTime": 1.5, "activeTrackIds": [1],
            "media": {"contentId": "http://h/v.mp4", "duration": 60.0, "metadata": {"title": "T"}}}]}));
        assert_eq!(s.error, None);
        s.apply_media(&json!({"status": [{"mediaSessionId": 3, "playerState": "PAUSED", "currentTime": 9.0}]}));
        let m = s.media.clone().unwrap();
        assert_eq!(
            (m.player_state, m.current_time, m.duration),
            (PlayerState::Paused, 9.0, Some(60.0))
        );
        assert_eq!(
            (m.title.as_deref(), m.active_track_ids),
            (Some("T"), vec![1])
        );

        s.apply_media(&json!({"status": [{"mediaSessionId": 4, "playerState": "IDLE", "idleReason": "ERROR"}]}));
        let m = s.media.clone().unwrap();
        assert_eq!(
            (m.title, m.duration, m.idle_reason),
            (None, None, Some(IdleReason::Error))
        );

        s.apply_media(&json!({"status": []}));
        assert_eq!(s.media.unwrap().player_state, PlayerState::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn position_advances_only_while_playing_and_stops_at_duration() {
        let mut s = CastStatus::default();
        s.apply_media(
            &json!({"status": [{"mediaSessionId": 1, "playerState": "PLAYING",
            "currentTime": 10.0, "media": {"duration": 12.0}}]}),
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(s.media.as_ref().unwrap().position(), 11.0);
        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(s.media.as_ref().unwrap().position(), 12.0);
        s.media.as_mut().unwrap().player_state = PlayerState::Paused;
        assert_eq!(s.media.unwrap().position(), 10.0);
    }
}

//! Native Google Cast sender for the Default Media Receiver.
//!
//! - [`Discovery`] / [`discover`] find Cast devices through mDNS (`_googlecast._tcp`).
//! - [`CastSession`] connects to one device, loads a [`Media`] URL and controls playback.
//!   Its state is published through a [`tokio::sync::watch`] channel of [`CastStatus`].
//!
//! All async methods must run inside a Tokio runtime; a session spawns one background task.
//!
//! ```no_run
//! use rune_cast::{CastSession, Media, discover};
//! use std::time::Duration;
//!
//! # async fn demo() -> rune_cast::Result<()> {
//! let devices = discover(Duration::from_secs(3)).await?;
//! let session = CastSession::connect(&devices[0]).await?;
//! let media = Media {
//!     title: Some("Big Buck Bunny".into()),
//!     image: Some("https://example.com/poster.jpg".into()),
//!     ..Media::new("https://example.com/video.mp4", "video/mp4")
//! };
//! session.load(&media).await?;
//! let mut status = session.status();
//! while status.changed().await.is_ok() {
//!     let s = status.borrow_and_update();
//!     println!("{:?} at {:?}", s.connection, s.media.as_ref().map(|m| m.position()));
//! }
//! session.disconnect(true).await;
//! # Ok(())
//! # }
//! ```

mod discovery;
mod proto;
mod session;
mod status;
mod tls;

pub use discovery::{Device, Discovery, DiscoveryEvent, discover};
pub use session::{CastSession, Media, SubtitleTrack};
pub use status::{
    CastStatus, Connection, IdleReason, MediaStatus, PlayerState, ReceiverApp, Volume,
};

/// App id of Google's Default Media Receiver.
pub const DEFAULT_MEDIA_RECEIVER: &str = "CC1AD845";

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("device discovery failed: {0}")]
    Discovery(String),
    #[error("could not connect to the device: {0}")]
    Connect(String),
    #[error("the device did not answer in time")]
    Timeout,
    #[error("disconnected from the device")]
    Disconnected,
    #[error("no media is loaded")]
    NoMedia,
    #[error("the device could not load the media: {0}")]
    LoadFailed(String),
    #[error("the device rejected {request}: {reason}")]
    Rejected { request: String, reason: String },
}

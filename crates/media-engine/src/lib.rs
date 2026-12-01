//! High-level unified media pipeline facade for **prisM. Engine**.
//!
//! `media-engine` connects [`media_io`], [`media_container`], [`media_codecs`],
//! [`media_video`], and [`media_audio`] into a reusable [`MediaSession`] with
//! frame-accurate seeking and cooperative cancellation.

pub mod cancel;
pub mod clock;
pub mod session;
pub mod sync;

pub use cancel::CancellationToken;
pub use clock::{ClockSource, MediaClock, PlaybackState};
pub use session::MediaSession;
pub use sync::{PlaybackController, SyncConfig, VideoStep};

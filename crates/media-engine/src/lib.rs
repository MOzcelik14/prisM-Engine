//! High-level unified media pipeline facade for **prisM. Engine**.
//!
//! `media-engine` connects [`media_io`], [`media_container`], [`media_codecs`],
//! [`media_video`], and [`media_audio`] into a reusable [`MediaSession`] with
//! frame-accurate seeking and cooperative cancellation.

pub mod cancel;
pub mod clock;
pub mod export;
pub mod remux;
pub mod session;
pub mod sync;

pub use cancel::CancellationToken;
pub use clock::{ClockSource, MediaClock, PlaybackState};
pub use export::{
    ExportConfig, ExportContainer, ExportSession, ExportStats, OggOpusExportSession,
    WavExportSession,
};
pub use remux::{
    RemuxStats, remux_path_to_mkv, remux_path_to_mp4, remux_path_to_wav, remux_to_mkv,
    remux_to_mp4, remux_to_wav,
};
pub use session::MediaSession;
pub use sync::{PlaybackController, SyncConfig, VideoStep};

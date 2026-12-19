//! High-level unified media pipeline facade for **prisM. Engine**.
//!
//! `media-engine` connects [`media_io`], [`media_container`], [`media_codecs`],
//! [`media_video`], and [`media_audio`] into a reusable [`MediaSession`] with
//! frame-accurate seeking and cooperative cancellation.

pub mod analysis;
pub mod cancel;
pub mod clock;
pub mod export;
pub mod remux;
pub mod session;
pub mod sync;

pub use analysis::{
    MAX_THUMBNAIL_DIM, SceneCut, SceneCutConfig, SilenceConfig, SilenceSegment, ThumbnailConfig,
    ThumbnailFrame, ThumbnailSeekMode, WaveformConfig, WaveformData, WaveformPeak,
};

pub use cancel::CancellationToken;
pub use clock::{ClockSource, MediaClock, PlaybackState};
pub use export::{
    ExportConfig, ExportContainer, ExportSession, ExportStats, FlacExportSession,
    OggOpusExportSession, WavExportSession,
};
pub use remux::{
    RemuxContainer, RemuxOptions, RemuxStats, remux_path_to_mkv, remux_path_to_mp4,
    remux_path_to_ogg, remux_path_to_wav, remux_path_to_webm, remux_path_with_options,
    remux_to_mkv, remux_to_mp4, remux_to_ogg, remux_to_wav, remux_to_webm, remux_with_options,
};
pub use session::MediaSession;
pub use sync::{PlaybackController, SyncConfig, VideoStep};

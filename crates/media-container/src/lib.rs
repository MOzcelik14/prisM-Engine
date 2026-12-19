//! Container demuxing, muxing, and format probing interfaces for **prisM. Engine**.
//!
//! Container implementations remain strictly separated from codecs so that
//! demuxers produce compressed [`media_core::Packet`] values without decoding.

pub mod demuxer;
pub mod flac;
pub mod mkv;
pub mod mp3;
pub mod mp4;
pub mod muxer;
pub mod ogg;
pub mod probe;
pub mod subtitle;
pub mod wav;

pub use demuxer::{Demuxer, SeekMode};
pub use flac::FlacDemuxer;
pub use mkv::{MkvDemuxer, MkvMuxer, WebmMuxer};
pub use mp3::Mp3Demuxer;
pub use mp4::{Mp4Demuxer, Mp4Muxer};
pub use muxer::Muxer;
pub use ogg::{OggDemuxer, OggMuxer};
pub use probe::{
    ProbeConfidence, ProbeResult, open_demuxer, probe_container, probe_flac, probe_mkv, probe_mp3,
    probe_mp4, probe_ogg, probe_wav,
};
pub use subtitle::{SubtitleCue, SubtitleTrack};
pub use wav::{WavDemuxer, WavMuxer};

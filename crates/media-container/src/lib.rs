//! Container demuxing, muxing, and format probing interfaces for **prisM. Engine**.
//!
//! Container implementations remain strictly separated from codecs so that
//! demuxers produce compressed [`media_core::Packet`] values without decoding.

pub mod demuxer;
pub mod mkv;
pub mod mp4;
pub mod muxer;
pub mod probe;

pub use demuxer::{Demuxer, SeekMode};
pub use mkv::MkvDemuxer;
pub use mp4::{Mp4Demuxer, Mp4Muxer};
pub use muxer::Muxer;
pub use probe::{
    ProbeConfidence, ProbeResult, open_demuxer, probe_container, probe_mkv, probe_mp4,
};

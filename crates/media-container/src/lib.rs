//! Container demuxing, muxing, and format probing interfaces for **prisM. Engine**.
//!
//! Container implementations remain strictly separated from codecs so that
//! demuxers produce compressed [`media_core::Packet`] values without decoding.

pub mod demuxer;
pub mod muxer;
pub mod probe;

pub use demuxer::{Demuxer, SeekMode};
pub use muxer::Muxer;
pub use probe::{ProbeConfidence, ProbeResult};

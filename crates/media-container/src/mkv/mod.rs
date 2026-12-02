//! Matroska / `WebM` EBML parsing and container demuxing.

pub mod demuxer;
pub(crate) mod ebml;
pub(crate) mod elements;

pub use demuxer::MkvDemuxer;

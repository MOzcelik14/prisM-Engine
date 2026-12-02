//! Demuxer trait and seeking semantics.

use media_core::{MediaInfo, Packet, Result, StreamId, Timestamp};

/// Strategy used when seeking within a container stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeekMode {
    /// Seek to the nearest random-access keyframe at or before the target timestamp.
    KeyframeBefore,
    /// Seek to the nearest keyframe at or after the target timestamp.
    KeyframeAfter,
}

/// Interface implemented by container demuxers (e.g., MP4/MOV).
pub trait Demuxer: Send {
    /// Returns the short canonical name of the container format.
    fn format_name(&self) -> &str;

    /// Returns discovered container metadata and stream descriptors.
    fn media_info(&self) -> &MediaInfo;

    /// Reads the next compressed packet in container order.
    ///
    /// Returns [`media_core::MediaError::EndOfStream`] when no more packets remain.
    fn next_packet(&mut self) -> Result<Packet>;

    /// Seeks the container to `timestamp` on `stream_id` according to `mode`.
    fn seek(&mut self, stream_id: StreamId, timestamp: Timestamp, mode: SeekMode) -> Result<()>;
}

impl Demuxer for Box<dyn Demuxer> {
    fn format_name(&self) -> &str {
        self.as_ref().format_name()
    }

    fn media_info(&self) -> &MediaInfo {
        self.as_ref().media_info()
    }

    fn next_packet(&mut self) -> Result<Packet> {
        self.as_mut().next_packet()
    }

    fn seek(&mut self, stream_id: StreamId, timestamp: Timestamp, mode: SeekMode) -> Result<()> {
        self.as_mut().seek(stream_id, timestamp, mode)
    }
}

//! Stream identifiers, stream descriptors, container metadata, and media info.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use crate::codec::{CodecParameters, MediaType};
use crate::time::TimeBase;

/// Unique identifier for a stream within a media container or pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamId(pub u32);

impl fmt::Display for StreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "stream#{}", self.0)
    }
}

/// Key-value metadata dictionary with deterministic ordering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    entries: BTreeMap<String, String>,
}

impl Metadata {
    /// Creates an empty metadata collection.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a metadata key-value pair.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.entries.insert(key.into(), value.into());
    }

    /// Retrieves a metadata value by key.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    /// Returns `true` if there are no metadata entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the number of metadata entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Iterates over all key-value pairs in sorted key order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// Description of an elementary stream inside a media source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// Stable stream identifier (e.g., MP4 track ID).
    pub id: StreamId,
    /// Zero-based stream index within the container.
    pub index: usize,
    /// High-level media category.
    pub media_type: MediaType,
    /// Codec parameters for this stream.
    pub codec: CodecParameters,
    /// Time base used by packet timestamps in this stream.
    pub time_base: TimeBase,
    /// Stream duration in `time_base` ticks, if known.
    pub duration: Option<i64>,
    /// Start timestamp in `time_base` ticks, if known.
    pub start_time: Option<i64>,
    /// Stream-level metadata tags.
    pub metadata: Metadata,
}

impl Stream {
    /// Returns the optional SMPTE start timecode tag (`"timecode"`) if present in metadata.
    pub fn start_timecode(&self) -> Option<&str> {
        self.metadata.get("timecode")
    }
}

/// Container-level summary of a media source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaInfo {
    /// Short format identifier (e.g., `"mp4"`, `"mov"`).
    pub format_name: String,
    /// Total media duration, if known.
    pub duration: Option<Duration>,
    /// Elementary streams discovered in the media source.
    pub streams: Vec<Stream>,
    /// Container-level metadata tags.
    pub metadata: Metadata,
}

impl MediaInfo {
    /// Looks up a stream by its [`StreamId`].
    pub fn stream(&self, id: StreamId) -> Option<&Stream> {
        self.streams.iter().find(|s| s.id == id)
    }

    /// Iterates over all video streams.
    pub fn video_streams(&self) -> impl Iterator<Item = &Stream> {
        self.streams
            .iter()
            .filter(|s| s.media_type == MediaType::Video)
    }

    /// Iterates over all audio streams.
    pub fn audio_streams(&self) -> impl Iterator<Item = &Stream> {
        self.streams
            .iter()
            .filter(|s| s.media_type == MediaType::Audio)
    }
}

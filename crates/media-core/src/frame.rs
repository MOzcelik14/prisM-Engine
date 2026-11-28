//! Decoded frame metadata and foundational frame representation.

use crate::time::TimeBase;

/// Timing and synchronization metadata shared by decoded video and audio frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// Presentation timestamp in `time_base` units.
    pub pts: Option<i64>,
    /// Decoding timestamp in `time_base` units, if applicable.
    pub dts: Option<i64>,
    /// Frame duration in `time_base` units.
    pub duration: Option<i64>,
    /// Time base for `pts`, `dts`, and `duration`.
    pub time_base: TimeBase,
    /// Whether this frame is an independent keyframe.
    pub is_keyframe: bool,
}

impl FrameInfo {
    /// Creates a new `FrameInfo` with the given `time_base` and no timestamps.
    pub const fn new(time_base: TimeBase) -> Self {
        Self {
            pts: None,
            dts: None,
            duration: None,
            time_base,
            is_keyframe: false,
        }
    }
}

/// Classification of a foundational [`Frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// Decoded video frame.
    Video,
    /// Decoded audio frame.
    Audio,
    /// Generic or raw data frame.
    Data,
}

/// Foundational decoded frame envelope.
///
/// Domain-specific crates (`media-video`, `media-audio`) provide structured
/// pixel-plane and audio-sample representations (`VideoFrame`, `AudioFrame`)
/// that share [`FrameInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Frame kind.
    pub kind: FrameKind,
    /// Timing and synchronization metadata.
    pub info: FrameInfo,
    /// Contiguous raw frame payload bytes.
    pub data: Vec<u8>,
}

impl Frame {
    /// Creates a new `Frame`.
    pub fn new(kind: FrameKind, info: FrameInfo, data: Vec<u8>) -> Self {
        Self { kind, info, data }
    }
}

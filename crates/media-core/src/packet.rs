//! Encoded media packet representation.

use crate::stream::StreamId;
use crate::time::TimeBase;

/// Bitmask flags attached to a [`Packet`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PacketFlags(u32);

impl PacketFlags {
    /// No flags set.
    pub const NONE: Self = Self(0);
    /// Packet contains a random-access keyframe (sync sample).
    pub const KEYFRAME: Self = Self(1 << 0);
    /// Packet payload may be corrupted or truncated.
    pub const CORRUPT: Self = Self(1 << 1);
    /// Packet should be decoded (for reference) but not presented.
    pub const DISCARD: Self = Self(1 << 2);

    /// Returns `true` if `other` flags are all set in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the union of two flag sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Compressed elementary stream packet produced by a demuxer or consumed by a decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// Identifier of the stream this packet belongs to.
    pub stream_id: StreamId,
    /// Presentation timestamp in `time_base` units.
    pub pts: Option<i64>,
    /// Decoding timestamp in `time_base` units.
    pub dts: Option<i64>,
    /// Packet duration in `time_base` units.
    pub duration: Option<i64>,
    /// Time base for `pts`, `dts`, and `duration`.
    pub time_base: TimeBase,
    /// Byte offset in the source container, if known.
    pub pos: Option<u64>,
    /// Packet flags (e.g., keyframe).
    pub flags: PacketFlags,
    /// Encoded payload bytes.
    pub data: Vec<u8>,
}

impl Packet {
    /// Creates a new packet with no timestamps or flags set.
    pub fn new(stream_id: StreamId, data: Vec<u8>, time_base: TimeBase) -> Self {
        Self {
            stream_id,
            pts: None,
            dts: None,
            duration: None,
            time_base,
            pos: None,
            flags: PacketFlags::NONE,
            data,
        }
    }

    /// Returns `true` if the packet is marked as a keyframe.
    pub const fn is_keyframe(&self) -> bool {
        self.flags.contains(PacketFlags::KEYFRAME)
    }

    /// Returns the payload size in bytes.
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Returns `true` if the packet payload is empty.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

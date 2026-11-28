//! Audio sample formats, memory layouts, and channel layouts.

/// PCM sample representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SampleFormat {
    /// Unsigned 8-bit integer PCM.
    U8,
    /// Signed 16-bit integer PCM (native endian).
    I16,
    /// Signed 32-bit integer PCM (native endian).
    I32,
    /// 32-bit IEEE 754 floating-point PCM.
    F32,
    /// 64-bit IEEE 754 floating-point PCM.
    F64,
}

impl SampleFormat {
    /// Returns the size of a single sample in bytes.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::I16 => 2,
            Self::I32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

/// Memory ordering of multi-channel audio samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SampleLayout {
    /// Channels are interleaved per sample frame (`L0, R0, L1, R1, ...`).
    Interleaved,
    /// Each channel is stored in its own contiguous plane (`L0, L1, ...`, `R0, R1, ...`).
    Planar,
}

/// Logical speaker/channel configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChannelLayout {
    /// Single channel (1.0).
    Mono,
    /// Left and right channels (2.0).
    Stereo,
    /// 5.1 surround (6 channels).
    Surround51,
    /// Custom channel count.
    Custom(u16),
}

impl ChannelLayout {
    /// Returns the number of channels in this layout.
    pub const fn channels(self) -> u16 {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
            Self::Surround51 => 6,
            Self::Custom(n) => n,
        }
    }
}

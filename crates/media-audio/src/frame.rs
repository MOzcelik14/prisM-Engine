//! Audio sample buffers and [`AudioFrame`].

use media_core::{FrameInfo, MediaError, Result};

use crate::format::{ChannelLayout, SampleFormat, SampleLayout};

/// Backing sample storage for an [`AudioFrame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioBuffer {
    planes: Vec<Vec<u8>>,
}

impl AudioBuffer {
    /// Creates an `AudioBuffer` from raw byte planes.
    pub fn from_planes(planes: Vec<Vec<u8>>) -> Self {
        Self { planes }
    }

    /// Returns all channel/interleaved planes.
    pub fn planes(&self) -> &[Vec<u8>] {
        &self.planes
    }

    /// Returns mutable access to all planes.
    pub fn planes_mut(&mut self) -> &mut [Vec<u8>] {
        &mut self.planes
    }

    /// Returns plane `index`, if present.
    pub fn plane(&self, index: usize) -> Option<&[u8]> {
        self.planes.get(index).map(Vec::as_slice)
    }
}

/// Decoded audio frame with sample rate, channel layout, format, and sample buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    /// Timing and synchronization metadata.
    pub info: FrameInfo,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel layout.
    pub channel_layout: ChannelLayout,
    /// Sample format.
    pub sample_format: SampleFormat,
    /// Memory layout (interleaved or planar).
    pub sample_layout: SampleLayout,
    /// Number of samples per channel.
    pub num_samples: usize,
    /// Backing sample storage.
    pub buffer: AudioBuffer,
}

impl AudioFrame {
    /// Allocates a zero-initialized `AudioFrame`.
    pub fn allocate(
        sample_rate: u32,
        channel_layout: ChannelLayout,
        sample_format: SampleFormat,
        sample_layout: SampleLayout,
        num_samples: usize,
        info: FrameInfo,
    ) -> Result<Self> {
        let channels = usize::from(channel_layout.channels());
        if sample_rate == 0 || channels == 0 {
            return Err(MediaError::InvalidData(format!(
                "invalid audio parameters: sample_rate={sample_rate}, channels={channels}"
            )));
        }

        let bps = sample_format.bytes_per_sample();
        let planes = match sample_layout {
            SampleLayout::Interleaved => {
                let total = num_samples
                    .checked_mul(channels)
                    .and_then(|n| n.checked_mul(bps))
                    .ok_or_else(|| {
                        MediaError::InvalidData("audio buffer size overflow".to_owned())
                    })?;
                vec![vec![0_u8; total]]
            }
            SampleLayout::Planar => {
                let per_plane = num_samples.checked_mul(bps).ok_or_else(|| {
                    MediaError::InvalidData("audio plane size overflow".to_owned())
                })?;
                vec![vec![0_u8; per_plane]; channels]
            }
        };

        Ok(Self {
            info,
            sample_rate,
            channel_layout,
            sample_format,
            sample_layout,
            num_samples,
            buffer: AudioBuffer::from_planes(planes),
        })
    }

    /// Returns the number of channels.
    pub const fn channels(&self) -> u16 {
        self.channel_layout.channels()
    }
}

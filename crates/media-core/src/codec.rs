//! Codec identifiers and stream parameter metadata.

use std::fmt;

use crate::time::Rational;

/// High-level media stream category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaType {
    /// Video stream.
    Video,
    /// Audio stream.
    Audio,
    /// Subtitle or timed text stream.
    Subtitle,
    /// Arbitrary data or timecode track.
    Data,
    /// Unrecognized stream kind.
    Unknown,
}

/// Codec identifier independent of any external library's enum layout.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CodecId {
    /// H.264 / MPEG-4 AVC.
    H264,
    /// H.265 / HEVC.
    H265,
    /// `AOMedia` Video 1.
    Av1,
    /// VP9.
    Vp9,
    /// Advanced Audio Coding.
    Aac,
    /// Opus interactive audio codec.
    Opus,
    /// Free Lossless Audio Codec.
    Flac,
    /// MPEG-1/2 Audio Layer III.
    Mp3,
    /// Xiph Vorbis audio codec.
    Vorbis,
    /// Apple Lossless Audio Codec.
    Alac,
    /// Uncompressed linear or floating-point PCM.
    Pcm,
    /// Unrecognized or custom codec identifier.
    Unknown(String),
}

impl CodecId {
    /// Returns the primary [`MediaType`] associated with this codec.
    pub const fn media_type(&self) -> MediaType {
        match self {
            Self::H264 | Self::H265 | Self::Av1 | Self::Vp9 => MediaType::Video,
            Self::Aac
            | Self::Opus
            | Self::Flac
            | Self::Mp3
            | Self::Vorbis
            | Self::Alac
            | Self::Pcm => MediaType::Audio,
            Self::Unknown(_) => MediaType::Unknown,
        }
    }

    /// Returns a canonical human-readable codec name.
    pub fn name(&self) -> &str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Av1 => "av1",
            Self::Vp9 => "vp9",
            Self::Aac => "aac",
            Self::Opus => "opus",
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
            Self::Vorbis => "vorbis",
            Self::Alac => "alac",
            Self::Pcm => "pcm",
            Self::Unknown(name) => name.as_str(),
        }
    }
}

impl fmt::Display for CodecId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Video-specific stream parameters known at container or codec level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoParameters {
    /// Coded or display width in pixels.
    pub width: u32,
    /// Coded or display height in pixels.
    pub height: u32,
    /// Nominal frame rate in frames per second, if known.
    pub frame_rate: Option<Rational>,
}

/// Audio-specific stream parameters known at container or codec level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioParameters {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Number of audio channels.
    pub channels: u16,
}

/// Container-provided or caller-provided codec configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecParameters {
    /// Codec identifier.
    pub codec_id: CodecId,
    /// Stream media type.
    pub media_type: MediaType,
    /// Nominal bitrate in bits per second, if known.
    pub bit_rate: Option<u64>,
    /// Out-of-band codec initialization bytes (e.g., `avcC` for H.264 in MP4).
    pub extra_data: Vec<u8>,
    /// Video parameters, present for video streams.
    pub video: Option<VideoParameters>,
    /// Audio parameters, present for audio streams.
    pub audio: Option<AudioParameters>,
}

impl CodecParameters {
    /// Creates minimal `CodecParameters` for a given `codec_id`.
    pub fn new(codec_id: CodecId) -> Self {
        let media_type = codec_id.media_type();
        Self {
            codec_id,
            media_type,
            bit_rate: None,
            extra_data: Vec::new(),
            video: None,
            audio: None,
        }
    }
}

//! Audio frame, sample format, channel layout, and sample buffer infrastructure
//! for **prisM. Engine**.

pub mod convert;
pub mod dsp;
pub mod format;
pub mod frame;

pub use convert::{
    ResampleQuality, convert_audio_frame, convert_audio_frame_with_quality,
    to_playback_s16le_48k_stereo,
};
pub use dsp::{
    AudioCompressor, EbuR128Meter, LoudnessStats, SoftLimiter, apply_fade_interleaved_f32,
};
pub use format::{ChannelLayout, SampleFormat, SampleLayout};
pub use frame::{AudioBuffer, AudioFrame};

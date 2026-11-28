//! Audio frame, sample format, channel layout, and sample buffer infrastructure
//! for **prisM. Engine**.

pub mod format;
pub mod frame;

pub use format::{ChannelLayout, SampleFormat, SampleLayout};
pub use frame::{AudioBuffer, AudioFrame};

//! Pure-Rust AAC-LC (`audio_object_type == 2`) audio decoder.

pub mod bitstream;
pub mod config;
pub mod decoder;
pub mod dsp;
pub mod encoder;
pub mod tables;

pub use config::AudioSpecificConfig;
pub use decoder::AacDecoder;
pub use encoder::{AacEncoder, AacEncoderConfig};

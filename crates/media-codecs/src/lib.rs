//! Codec abstractions, capability metadata, and codec registration for
//! **prisM. Engine**.
//!
//! Both native Rust codecs and future FFI-backed adapters implement the same
//! [`Decoder`] and [`Encoder`] traits, keeping foreign details isolated.

pub mod decoder;
pub mod encoder;
pub mod h264;
pub mod registry;

pub use decoder::{DecodedFrame, Decoder};
pub use encoder::Encoder;
pub use registry::{CodecCapabilities, CodecDescriptor, CodecRegistry, DecoderFactory};

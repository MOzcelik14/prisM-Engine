//! Codec capability metadata and dynamic codec registration.

use media_core::{CodecId, CodecParameters, MediaError, Result};

use crate::decoder::Decoder;
use crate::encoder::Encoder;

/// Factory function that constructs a [`Decoder`] from [`CodecParameters`].
pub type DecoderFactory = Box<dyn Fn(&CodecParameters) -> Result<Box<dyn Decoder>> + Send + Sync>;

/// Factory function that constructs an [`Encoder`] from [`CodecParameters`].
pub type EncoderFactory = Box<dyn Fn(&CodecParameters) -> Result<Box<dyn Encoder>> + Send + Sync>;

/// Capability flags for a registered codec implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CodecCapabilities {
    /// Implementation supports decoding.
    pub decode: bool,
    /// Implementation supports encoding.
    pub encode: bool,
    /// Implementation uses platform hardware acceleration.
    pub hardware_accelerated: bool,
}

/// Descriptive metadata for a registered codec backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecDescriptor {
    /// Codec identifier.
    pub codec_id: CodecId,
    /// Implementation name (e.g., `"prism-h264"`).
    pub implementation_name: &'static str,
    /// Supported capabilities.
    pub capabilities: CodecCapabilities,
}

struct RegisteredDecoder {
    descriptor: CodecDescriptor,
    factory: DecoderFactory,
}

struct RegisteredEncoder {
    descriptor: CodecDescriptor,
    factory: EncoderFactory,
}

/// Registry of available decoder and encoder backends.
#[derive(Default)]
pub struct CodecRegistry {
    decoders: Vec<RegisteredDecoder>,
    encoders: Vec<RegisteredEncoder>,
}

impl CodecRegistry {
    /// Creates an empty `CodecRegistry`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a decoder backend.
    pub fn register_decoder(&mut self, descriptor: CodecDescriptor, factory: DecoderFactory) {
        self.decoders.push(RegisteredDecoder {
            descriptor,
            factory,
        });
    }

    /// Registers an encoder backend.
    pub fn register_encoder(&mut self, descriptor: CodecDescriptor, factory: EncoderFactory) {
        self.encoders.push(RegisteredEncoder {
            descriptor,
            factory,
        });
    }

    /// Lists all registered decoder descriptors.
    pub fn decoders(&self) -> impl Iterator<Item = &CodecDescriptor> {
        self.decoders.iter().map(|entry| &entry.descriptor)
    }

    /// Lists all registered encoder descriptors.
    pub fn encoders(&self) -> impl Iterator<Item = &CodecDescriptor> {
        self.encoders.iter().map(|entry| &entry.descriptor)
    }

    /// Returns `true` if at least one registered decoder supports `codec_id`.
    pub fn supports_decoder(&self, codec_id: &CodecId) -> bool {
        self.decoders
            .iter()
            .any(|entry| &entry.descriptor.codec_id == codec_id)
    }

    /// Returns `true` if at least one registered encoder supports `codec_id`.
    pub fn supports_encoder(&self, codec_id: &CodecId) -> bool {
        self.encoders
            .iter()
            .any(|entry| &entry.descriptor.codec_id == codec_id)
    }

    /// Returns `true` if at least one hardware-accelerated decoder supports `codec_id`.
    pub fn supports_hardware_decoder(&self, codec_id: &CodecId) -> bool {
        self.decoders.iter().any(|entry| {
            &entry.descriptor.codec_id == codec_id
                && entry.descriptor.capabilities.hardware_accelerated
        })
    }

    /// Returns `true` if at least one hardware-accelerated encoder supports `codec_id`.
    pub fn supports_hardware_encoder(&self, codec_id: &CodecId) -> bool {
        self.encoders.iter().any(|entry| {
            &entry.descriptor.codec_id == codec_id
                && entry.descriptor.capabilities.hardware_accelerated
        })
    }

    /// Creates a decoder for `params` using the first matching registered backend.
    pub fn create_decoder(&self, params: &CodecParameters) -> Result<Box<dyn Decoder>> {
        self.create_decoder_with_preference(params, false)
    }

    /// Creates a decoder for `params`, preferring hardware-accelerated backends when
    /// `prefer_hardware` is `true` and falling back to software backends if unavailable or failing.
    pub fn create_decoder_with_preference(
        &self,
        params: &CodecParameters,
        prefer_hardware: bool,
    ) -> Result<Box<dyn Decoder>> {
        if prefer_hardware {
            for entry in &self.decoders {
                if entry.descriptor.codec_id == params.codec_id
                    && entry.descriptor.capabilities.hardware_accelerated
                    && let Ok(dec) = (entry.factory)(params)
                {
                    return Ok(dec);
                }
            }
        }
        for entry in &self.decoders {
            if entry.descriptor.codec_id == params.codec_id {
                return (entry.factory)(params);
            }
        }
        Err(MediaError::UnsupportedCodec(params.codec_id.clone()))
    }

    /// Creates an encoder for `params` using the first matching registered backend.
    pub fn create_encoder(&self, params: &CodecParameters) -> Result<Box<dyn Encoder>> {
        self.create_encoder_with_preference(params, false)
    }

    /// Creates an encoder for `params`, preferring hardware-accelerated backends when
    /// `prefer_hardware` is `true` and falling back to software backends if unavailable or failing.
    pub fn create_encoder_with_preference(
        &self,
        params: &CodecParameters,
        prefer_hardware: bool,
    ) -> Result<Box<dyn Encoder>> {
        if prefer_hardware {
            for entry in &self.encoders {
                if entry.descriptor.codec_id == params.codec_id
                    && entry.descriptor.capabilities.hardware_accelerated
                    && let Ok(enc) = (entry.factory)(params)
                {
                    return Ok(enc);
                }
            }
        }
        for entry in &self.encoders {
            if entry.descriptor.codec_id == params.codec_id {
                return (entry.factory)(params);
            }
        }
        Err(MediaError::UnsupportedCodec(params.codec_id.clone()))
    }
}

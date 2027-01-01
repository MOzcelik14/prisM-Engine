//! Codec abstractions, capability metadata, and codec registration for
//! **prisM. Engine**.
//!
//! Both native Rust codecs and future FFI-backed adapters implement the same
//! [`Decoder`] and [`Encoder`] traits, keeping foreign details isolated.

pub mod aac;
pub mod av1;
pub mod av1_enc;
pub mod bitwriter;
pub mod decoder;
pub mod encoder;
pub mod flac;
pub mod flac_enc;
pub mod h264;
pub mod hw;
pub mod mp3;
pub mod opus;
pub mod opus_enc;
pub mod pcm;
pub mod registry;
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub mod vaapi;
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub mod vaapi_h264;
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub mod vaapi_h264_enc;
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub mod vaapi_hevc;
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub mod vaapi_vp9;
pub mod vorbis_alac;

pub use aac::{AacDecoder, AacEncoder, AacEncoderConfig};
pub use av1::Av1Decoder;
pub use av1_enc::{Av1Encoder, Av1EncoderConfig};
pub use decoder::{DecodedFrame, Decoder};
pub use encoder::Encoder;
pub use flac::FlacDecoder;
pub use flac_enc::{FlacEncoder, FlacEncoderConfig};
pub use h264::{H264Encoder, H264EncoderConfig, register_builtin_decoders};
pub use hw::{
    HardwareAccelKind, HardwareBackendInfo, VaApiDeviceInfo, parse_vainfo_output,
    probe_hardware_backends, probe_vaapi_devices,
};
pub use mp3::Mp3Decoder;
pub use opus::OpusDecoder;
pub use opus_enc::{OpusEncoder, OpusEncoderConfig};
pub use pcm::{PcmDecoder, PcmEncoder};
pub use registry::{
    CodecCapabilities, CodecDescriptor, CodecRegistry, DecoderFactory, EncoderFactory,
};
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub use vaapi::{DmaBufExport, DmaBufLayer, DmaBufObject, DmaBufPlane};
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub use vaapi_h264::{VaApiH264Decoder, register_vaapi_decoders};
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub use vaapi_h264_enc::{VaApiH264Encoder, VaApiH264EncoderConfig};
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub use vaapi_hevc::VaApiHevcDecoder;
#[cfg(all(feature = "vaapi", target_os = "linux"))]
pub use vaapi_vp9::VaApiVp9Decoder;
pub use vorbis_alac::{AlacDecoder, VorbisDecoder};

/// Registers built-in native encoders (`prism-h264-enc`, `prism-aac-enc`, `prism-pcm-enc`) into `registry`.
pub fn register_builtin_encoders(registry: &mut CodecRegistry) {
    registry.register_encoder(
        CodecDescriptor {
            codec_id: media_core::CodecId::H264,
            implementation_name: "prism-h264-enc",
            capabilities: CodecCapabilities {
                decode: false,
                encode: true,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(H264Encoder::from_codec_parameters(params)?))),
    );
    registry.register_encoder(
        CodecDescriptor {
            codec_id: media_core::CodecId::Aac,
            implementation_name: "prism-aac-enc",
            capabilities: CodecCapabilities {
                decode: false,
                encode: true,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(AacEncoder::from_codec_parameters(params)?))),
    );
    registry.register_encoder(
        CodecDescriptor {
            codec_id: media_core::CodecId::Pcm,
            implementation_name: "prism-pcm-enc",
            capabilities: CodecCapabilities {
                decode: false,
                encode: true,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(PcmEncoder::new(params)?))),
    );
    registry.register_encoder(
        CodecDescriptor {
            codec_id: media_core::CodecId::Av1,
            implementation_name: "prism-av1-enc",
            capabilities: CodecCapabilities {
                decode: false,
                encode: true,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(Av1Encoder::from_codec_parameters(params)?))),
    );
    registry.register_encoder(
        CodecDescriptor {
            codec_id: media_core::CodecId::Opus,
            implementation_name: "prism-opus-enc",
            capabilities: CodecCapabilities {
                decode: false,
                encode: true,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(OpusEncoder::from_codec_parameters(params)?))),
    );
    registry.register_encoder(
        CodecDescriptor {
            codec_id: media_core::CodecId::Flac,
            implementation_name: "prism-flac-enc",
            capabilities: CodecCapabilities {
                decode: false,
                encode: true,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(FlacEncoder::from_codec_parameters(params)?))),
    );
}

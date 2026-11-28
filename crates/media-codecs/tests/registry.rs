//! Integration tests for `media-codecs`.

use media_codecs::{CodecCapabilities, CodecDescriptor, CodecRegistry, DecodedFrame, Decoder};
use media_core::{CodecId, CodecParameters, MediaError, Packet, Result};

struct TestStubDecoder;

impl Decoder for TestStubDecoder {
    fn codec_id(&self) -> CodecId {
        CodecId::H264
    }

    fn send_packet(&mut self, _packet: &Packet) -> Result<()> {
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        Err(MediaError::NeedMoreData)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn reset(&mut self) {}
}

#[test]
fn registry_resolves_registered_decoder_and_rejects_unknown() {
    let mut registry = CodecRegistry::new();
    let h264_params = CodecParameters::new(CodecId::H264);

    assert!(matches!(
        registry.create_decoder(&h264_params),
        Err(MediaError::UnsupportedCodec(CodecId::H264))
    ));

    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::H264,
            implementation_name: "test-h264",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|_params| Ok(Box::new(TestStubDecoder))),
    );

    assert_eq!(registry.decoders().count(), 1);
    assert!(registry.supports_decoder(&CodecId::H264));
    assert!(!registry.supports_decoder(&CodecId::H265));
    let mut decoder = registry.create_decoder(&h264_params).unwrap();
    assert_eq!(decoder.codec_id(), CodecId::H264);
    assert!(matches!(
        decoder.receive_frame(),
        Err(MediaError::NeedMoreData)
    ));
}

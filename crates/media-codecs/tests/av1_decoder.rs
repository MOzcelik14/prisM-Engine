//! Pure-Rust AV1 decoder integration tests.

use media_codecs::{CodecRegistry, register_builtin_decoders};
use media_core::{CodecId, CodecParameters, MediaError, MediaType, VideoParameters};

#[test]
fn av1_decoder_is_registered_and_handles_flush_and_reset() {
    let mut reg = CodecRegistry::new();
    register_builtin_decoders(&mut reg);
    assert!(reg.supports_decoder(&CodecId::Av1));

    let params = CodecParameters {
        media_type: MediaType::Video,
        codec_id: CodecId::Av1,
        extra_data: Vec::new(),
        bit_rate: None,
        video: Some(VideoParameters {
            width: 64,
            height: 64,
            frame_rate: None,
        }),
        audio: None,
    };

    let mut dec = reg.create_decoder(&params).expect("create av1 decoder");
    assert_eq!(dec.codec_id(), CodecId::Av1);
    assert!(matches!(dec.receive_frame(), Err(MediaError::NeedMoreData)));

    dec.flush().expect("flush");
    assert!(matches!(dec.receive_frame(), Err(MediaError::EndOfStream)));

    dec.reset();
    assert!(matches!(dec.receive_frame(), Err(MediaError::NeedMoreData)));
}

//! MP3 decoder integration tests.

use media_codecs::{CodecRegistry, register_builtin_decoders};
use media_core::{AudioParameters, CodecId, CodecParameters, MediaType};

#[test]
fn mp3_decoder_is_registered_in_builtin_registry() {
    let mut reg = CodecRegistry::new();
    register_builtin_decoders(&mut reg);

    let params = CodecParameters {
        media_type: MediaType::Audio,
        codec_id: CodecId::Mp3,
        extra_data: Vec::new(),
        bit_rate: None,
        video: None,
        audio: Some(AudioParameters {
            sample_rate: 48_000,
            channels: 2,
        }),
    };

    let dec = reg.create_decoder(&params).expect("create mp3 decoder");
    assert_eq!(dec.codec_id(), CodecId::Mp3);
}

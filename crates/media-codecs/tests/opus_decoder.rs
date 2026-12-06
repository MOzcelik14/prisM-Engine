//! Pure-Rust Opus decoder integration tests.

use media_codecs::{CodecRegistry, DecodedFrame, register_builtin_decoders};
use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaType, Packet, StreamId, TimeBase,
};

#[test]
fn opus_decoder_is_registered_and_decodes_celt_silence_frame() {
    let mut reg = CodecRegistry::new();
    register_builtin_decoders(&mut reg);
    assert!(reg.supports_decoder(&CodecId::Opus));

    let mut head = Vec::from(&b"OpusHead"[..]);
    head.extend_from_slice(&[1, 2, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0]); // 48kHz stereo

    let params = CodecParameters {
        media_type: MediaType::Audio,
        codec_id: CodecId::Opus,
        extra_data: head,
        bit_rate: None,
        video: None,
        audio: Some(AudioParameters {
            sample_rate: 48_000,
            channels: 2,
        }),
    };

    let mut dec = reg.create_decoder(&params).expect("create opus decoder");
    assert_eq!(dec.codec_id(), CodecId::Opus);

    // Standard 20 ms 48 kHz stereo CELT silence frame (RFC 6716 TOC 0xFC, 2-byte zero payload).
    let pkt = Packet::new(
        StreamId(1),
        vec![0xFC, 0xFF, 0xFE],
        TimeBase::new(1, 48_000).unwrap(),
    );
    dec.send_packet(&pkt).expect("send opus packet");
    let DecodedFrame::Audio(af) = dec.receive_frame().expect("receive decoded opus frame") else {
        panic!("expected audio frame");
    };
    assert_eq!(af.sample_rate, 48_000);
    assert_eq!(af.num_samples, 960);

    dec.flush().expect("flush");
    assert!(matches!(dec.receive_frame(), Err(MediaError::EndOfStream)));
}

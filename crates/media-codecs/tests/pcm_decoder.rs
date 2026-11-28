//! Integration tests for `PcmDecoder` and audio playback conversion.

use media_audio::{SampleFormat, to_playback_s16le_48k_stereo};
use media_codecs::{CodecRegistry, DecodedFrame, register_builtin_decoders};
use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, Packet, StreamId, TimeBase,
};

#[test]
fn pcm_decoder_via_registry_and_playback_conversion() {
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);
    assert!(registry.supports_decoder(&CodecId::Pcm));

    let mut params = CodecParameters::new(CodecId::Pcm);
    params.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });

    let mut decoder = registry.create_decoder(&params).unwrap();
    let mut data = Vec::new();
    for s in [1000_i16, -1000, 2000, -2000] {
        data.extend_from_slice(&s.to_ne_bytes());
    }

    let mut pkt = Packet::new(StreamId(2), data, TimeBase::new(1, 48_000).unwrap());
    pkt.pts = Some(48_000);
    decoder.send_packet(&pkt).unwrap();

    let DecodedFrame::Audio(frame) = decoder.receive_frame().unwrap() else {
        panic!("expected audio frame");
    };
    assert_eq!(frame.sample_rate, 48_000);
    assert_eq!(frame.num_samples, 2);
    assert_eq!(frame.sample_format, SampleFormat::I16);
    assert_eq!(frame.info.pts, Some(48_000));

    let playback = to_playback_s16le_48k_stereo(&frame).unwrap();
    assert_eq!(playback.num_samples, 2);

    decoder.flush().unwrap();
    assert!(matches!(
        decoder.receive_frame(),
        Err(MediaError::EndOfStream)
    ));
}

#[test]
fn pcm_decoder_rejects_misaligned_packet() {
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);

    let mut params = CodecParameters::new(CodecId::Pcm);
    params.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });
    let mut decoder = registry.create_decoder(&params).unwrap();
    let bad_pkt = Packet::new(StreamId(2), vec![0_u8; 3], TimeBase::MILLIS);
    assert!(matches!(
        decoder.send_packet(&bad_pkt),
        Err(MediaError::InvalidData(_))
    ));
}

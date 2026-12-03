//! Vorbis and ALAC decoder integration tests.

use media_codecs::{CodecRegistry, register_builtin_decoders};
use media_core::{AudioParameters, CodecId, CodecParameters, MediaError, MediaType};

fn build_alac_magic_cookie(sample_rate: u32, channels: u8, bit_depth: u8) -> Vec<u8> {
    let mut cookie = Vec::with_capacity(24);
    cookie.extend_from_slice(&4096_u32.to_be_bytes()); // frame_length
    cookie.push(0); // compatible_version
    cookie.push(bit_depth);
    cookie.push(40); // pb
    cookie.push(10); // mb
    cookie.push(14); // kb
    cookie.push(channels);
    cookie.extend_from_slice(&255_u16.to_be_bytes()); // max_run
    cookie.extend_from_slice(&0_u32.to_be_bytes()); // max_frame_bytes
    cookie.extend_from_slice(&0_u32.to_be_bytes()); // avg_bit_rate
    cookie.extend_from_slice(&sample_rate.to_be_bytes());
    cookie
}

#[test]
fn alac_decoder_is_registered_and_accepts_raw_and_mp4_cookies() {
    let mut reg = CodecRegistry::new();
    register_builtin_decoders(&mut reg);

    assert!(reg.supports_decoder(&CodecId::Alac));
    assert!(reg.supports_decoder(&CodecId::Vorbis));

    let cookie = build_alac_magic_cookie(44_100, 2, 16);
    let params = CodecParameters {
        media_type: MediaType::Audio,
        codec_id: CodecId::Alac,
        extra_data: cookie.clone(),
        bit_rate: None,
        video: None,
        audio: Some(AudioParameters {
            sample_rate: 44_100,
            channels: 2,
        }),
    };
    let dec = reg.create_decoder(&params).expect("create alac decoder");
    assert_eq!(dec.codec_id(), CodecId::Alac);

    // MP4 `alac` child box prefixes a 4-byte FullBox header before the 24-byte cookie.
    let mut mp4_cookie = vec![0, 0, 0, 0];
    mp4_cookie.extend_from_slice(&cookie);
    let mp4_params = CodecParameters {
        extra_data: mp4_cookie,
        ..params
    };
    let mp4_dec = reg
        .create_decoder(&mp4_params)
        .expect("create alac decoder from mp4 cookie");
    assert_eq!(mp4_dec.codec_id(), CodecId::Alac);
}

#[test]
fn vorbis_decoder_rejects_missing_headers_cleanly() {
    let mut reg = CodecRegistry::new();
    register_builtin_decoders(&mut reg);

    let params = CodecParameters {
        media_type: MediaType::Audio,
        codec_id: CodecId::Vorbis,
        extra_data: Vec::new(),
        bit_rate: None,
        video: None,
        audio: Some(AudioParameters {
            sample_rate: 48_000,
            channels: 2,
        }),
    };
    let err = reg.create_decoder(&params).err().expect("must fail");
    assert!(matches!(err, MediaError::InvalidData(_)));
}

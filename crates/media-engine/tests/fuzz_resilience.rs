//! Deterministic adversarial / fuzz-style resilience tests for demuxers and decoders.
//!
//! Ensures malformed, truncated, bit-flipped, and oversized-length-prefixed inputs never
//! panic or hang across container probing/demuxing and built-in codec decoding.

use media_codecs::{CodecRegistry, register_builtin_decoders};
use media_core::{
    AudioParameters, CodecId, CodecParameters, Packet, Rational, TimeBase, VideoParameters,
};
use media_engine::MediaSession;
use media_io::MemorySource;

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn mutate_bytes(seed: &[u8], rng: &mut u64) -> Vec<u8> {
    let mut buf = seed.to_vec();
    let mode = xorshift64(rng) % 5;
    match mode {
        0 => {
            // Bit flips
            if !buf.is_empty() {
                let flips = 1 + (xorshift64(rng) % 4);
                for _ in 0..flips {
                    let idx = usize::try_from(xorshift64(rng) % (buf.len() as u64)).unwrap_or(0);
                    let bit = u8::try_from(xorshift64(rng) % 8).unwrap_or(0);
                    buf[idx] ^= 1u8 << bit;
                }
            }
        }
        1 => {
            // Random byte overwrites
            if !buf.is_empty() {
                let count = 1 + (xorshift64(rng) % 6);
                for _ in 0..count {
                    let idx = usize::try_from(xorshift64(rng) % (buf.len() as u64)).unwrap_or(0);
                    buf[idx] = u8::try_from(xorshift64(rng) & 0xFF).unwrap_or(0);
                }
            }
        }
        2 => {
            // Truncation
            if !buf.is_empty() {
                let new_len = usize::try_from(xorshift64(rng) % (buf.len() as u64)).unwrap_or(0);
                buf.truncate(new_len);
            }
        }
        3 => {
            // Inject oversized 32-bit length marker (0xFFFF_FFFF / 0x7FFF_FFFF)
            if buf.len() >= 4 {
                let max_pos = (buf.len() - 3) as u64;
                let idx = usize::try_from(xorshift64(rng) % max_pos).unwrap_or(0);
                let val = if (xorshift64(rng) & 1) == 0 {
                    0xFFFF_FFFF_u32
                } else {
                    0x7FFF_FFFF_u32
                };
                buf[idx..idx + 4].copy_from_slice(&val.to_be_bytes());
            }
        }
        _ => {
            // Extend with adversarial tail bytes
            let extra = usize::try_from(xorshift64(rng) % 16).unwrap_or(0);
            for _ in 0..extra {
                buf.push(u8::try_from(xorshift64(rng) & 0xFF).unwrap_or(0));
            }
        }
    }
    buf
}

fn container_seeds() -> Vec<Vec<u8>> {
    // Minimal MP4 (ftyp + moov + mvhd + trak)
    let mp4 = vec![
        0, 0, 0, 20, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm', 0, 0, 2, 0, b'i', b's', b'o',
        b'm', 0, 0, 0, 32, b'm', b'o', b'o', b'v', 0, 0, 0, 16, b'm', b'v', b'h', b'd', 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 8, b't', b'r', b'a', b'k',
    ];
    // Minimal MKV/WebM EBML header + Segment
    let mkv = vec![
        0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0x42, 0xF7, 0x81, 0x01, 0x42, 0xF2,
        0x81, 0x04, 0x42, 0xF3, 0x81, 0x08, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm', 0x42, 0x87,
        0x81, 0x04, 0x42, 0x85, 0x81, 0x02, 0x18, 0x53, 0x80, 0x67, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x10,
    ];
    // Minimal FLAC header (fLaC + STREAMINFO)
    let flac = vec![
        b'f', b'L', b'a', b'C', 0x80, 0x00, 0x00, 0x22, 0x10, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x0B, 0xB8, 0x00, 0xF0, 0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
    ];
    // Minimal Ogg page header (OggS)
    let ogg = vec![
        b'O', b'g', b'g', b'S', 0x00, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0,
        0, 0, 0x01, 0x13, b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 0x01, 0x02, 0x38, 0x01,
        0x80, 0xBB, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    // Minimal WAV header (RIFF WAVE fmt + data)
    let wav = vec![
        b'R', b'I', b'F', b'F', 36, 0, 0, 0, b'W', b'A', b'V', b'E', b'f', b'm', b't', b' ', 16, 0,
        0, 0, 1, 0, 2, 0, 0x80, 0xBB, 0, 0, 0x00, 0xEE, 0x02, 0, 4, 0, 16, 0, b'd', b'a', b't',
        b'a', 0, 0, 0, 0,
    ];
    vec![mp4, mkv, flac, ogg, wav]
}

#[test]
fn container_demuxers_and_session_survive_mutated_inputs() {
    let seeds = container_seeds();
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);
    let mut rng = 0x5EED_2027_0101_CAFE_u64;

    for iter in 0..200_usize {
        let data = if iter < seeds.len() {
            seeds[iter].clone()
        } else if iter == seeds.len() {
            Vec::new()
        } else if iter == seeds.len() + 1 {
            vec![0xFF]
        } else {
            let seed = &seeds[iter % seeds.len()];
            mutate_bytes(seed, &mut rng)
        };

        if let Ok(mut session) = MediaSession::open_auto(MemorySource::from_vec(data), &registry) {
            for _ in 0..16 {
                if session.next_frame().is_err() {
                    break;
                }
            }
        }
    }
}

#[test]
fn decoders_survive_mutated_bitstream_packets() {
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);
    let mut rng = 0xC0DE_2027_BEEF_1234_u64;

    let mut h264_params = CodecParameters::new(CodecId::H264);
    h264_params.video = Some(VideoParameters {
        width: 64,
        height: 64,
        frame_rate: Some(Rational::new(25, 1).expect("fps")),
    });
    let mut aac_params = CodecParameters::new(CodecId::Aac);
    aac_params.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });
    aac_params.extra_data = vec![0x11, 0x90];
    let mut av1_params = CodecParameters::new(CodecId::Av1);
    av1_params.video = Some(VideoParameters {
        width: 64,
        height: 64,
        frame_rate: Some(Rational::new(25, 1).expect("fps")),
    });

    let h264_seed = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x0A, 0xF8, 0x41, 0xA2, 0x00, 0x00, 0x00, 0x01,
        0x68, 0xCE, 0x38, 0x80, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00, 0x33, 0xFF,
    ];
    let aac_seed = vec![
        0xFF, 0xF1, 0x4C, 0x80, 0x02, 0xBF, 0xFC, 0x01, 0x18, 0x20, 0x07,
    ];
    let av1_seed = vec![0x12, 0x00, 0x0A, 0x0A, 0x00, 0x00, 0x00, 0x04, 0xAA, 0xBB];

    let mut h264 = registry
        .create_decoder(&h264_params)
        .expect("create H264Decoder");
    let mut aac = registry
        .create_decoder(&aac_params)
        .expect("create AacDecoder");
    let mut av1 = registry
        .create_decoder(&av1_params)
        .expect("create Av1Decoder");

    let tb_v = TimeBase::MPEG_TS;
    let tb_a = TimeBase::new(1, 48_000).expect("audio tb");

    let cases: [(&mut Box<dyn media_codecs::Decoder>, &[u8], TimeBase); 3] = [
        (&mut h264, &h264_seed, tb_v),
        (&mut aac, &aac_seed, tb_a),
        (&mut av1, &av1_seed, tb_v),
    ];

    for (decoder, seed, tb) in cases {
        for iter in 0..200_usize {
            let payload = match iter {
                0 => Vec::new(),
                1 => vec![0x00],
                2 => vec![0xFF, 0xFF, 0xFF, 0xFF],
                _ => mutate_bytes(seed, &mut rng),
            };
            let mut pkt = Packet::new(media_core::StreamId(0), payload, tb);
            pkt.pts = Some(i64::try_from(iter).unwrap_or(0) * 1000);
            let _ = decoder.send_packet(&pkt);
            for _ in 0..4 {
                if decoder.receive_frame().is_err() {
                    break;
                }
            }
            if iter % 50 == 49 {
                let _ = decoder.flush();
                decoder.reset();
            }
        }
    }
}

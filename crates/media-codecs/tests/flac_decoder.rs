//! FLAC decoder integration tests.

use media_audio::{ChannelLayout, SampleFormat, SampleLayout};
use media_codecs::bitwriter::BitWriter;
use media_codecs::{CodecRegistry, DecodedFrame, register_builtin_decoders};
use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaType, Packet, PacketFlags, StreamId, TimeBase,
};

#[test]
fn flac_decoder_via_registry_decodes_constant_stereo_frame() {
    let mut reg = CodecRegistry::new();
    register_builtin_decoders(&mut reg);

    let params = CodecParameters {
        media_type: MediaType::Audio,
        codec_id: CodecId::Flac,
        extra_data: Vec::new(),
        bit_rate: None,
        video: None,
        audio: Some(AudioParameters {
            sample_rate: 48_000,
            channels: 2,
        }),
    };

    let mut dec = reg.create_decoder(&params).expect("create flac decoder");

    // Build a valid 192-sample 48kHz stereo 16-bit CONSTANT FLAC frame.
    let mut bw = BitWriter::new();
    bw.write_bits(0x3FFE, 14); // sync
    bw.write_bits(0, 1); // reserved
    bw.write_bits(0, 1); // fixed-blocksize
    bw.write_bits(1, 4); // block size code 1 = 192 samples
    bw.write_bits(10, 4); // sample rate code 10 = 48000 Hz
    bw.write_bits(1, 4); // channel assignment 1 = 2 independent channels
    bw.write_bits(4, 3); // sample size code 4 = 16-bit
    bw.write_bits(0, 1); // reserved
    bw.write_bits(0, 8); // UTF-8 frame number 0
    bw.write_bits(0, 8); // header CRC-8 (not enforced)

    // Subframe 0: CONSTANT = 1000
    bw.write_bits(0, 1);
    bw.write_bits(0, 6);
    bw.write_bits(0, 1);
    bw.write_bits(u32::from(1000_u16), 16);

    // Subframe 1: CONSTANT = -1000
    bw.write_bits(0, 1);
    bw.write_bits(0, 6);
    bw.write_bits(0, 1);
    bw.write_bits(u32::from(u16::from_le_bytes((-1000_i16).to_le_bytes())), 16);

    bw.align_to_byte();
    bw.write_bits(0, 16); // footer CRC-16

    let pkt = Packet {
        stream_id: StreamId(1),
        data: bw.into_bytes(),
        pts: Some(0),
        dts: Some(0),
        duration: Some(192),
        time_base: TimeBase::new(1, 48_000).expect("tb"),
        flags: PacketFlags::KEYFRAME,
        pos: None,
    };

    dec.send_packet(&pkt).expect("send flac packet");
    let DecodedFrame::Audio(af) = dec.receive_frame().expect("receive flac frame") else {
        panic!("expected audio frame");
    };

    assert_eq!(af.sample_rate, 48_000);
    assert_eq!(af.channel_layout, ChannelLayout::Stereo);
    assert_eq!(af.sample_format, SampleFormat::I16);
    assert_eq!(af.sample_layout, SampleLayout::Interleaved);
    assert_eq!(af.num_samples, 192);

    let plane = &af.buffer.planes()[0];
    assert_eq!(i16::from_le_bytes([plane[0], plane[1]]), 1000);
    assert_eq!(i16::from_le_bytes([plane[2], plane[3]]), -1000);
}

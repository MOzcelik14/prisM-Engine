//! Integration tests for `media-container` MKV/`WebM` EBML probing, demuxing, lacing, and seeking.

#![allow(clippy::similar_names)]

use std::io::Cursor;
use std::time::Duration;

use media_container::{Demuxer, MkvDemuxer, ProbeConfidence, SeekMode, probe_container, probe_mkv};
use media_core::{CodecId, MediaError, MediaType, StreamId, TimeBase, Timestamp};
use media_io::{MemorySource, StreamSource};

fn encode_vint_size(val: u64) -> Vec<u8> {
    if val < 0x7F {
        vec![0x80 | u8::try_from(val).unwrap()]
    } else if val < 0x3FFF {
        let v = u16::try_from(val).unwrap();
        let bytes = v.to_be_bytes();
        vec![0x40 | bytes[0], bytes[1]]
    } else {
        let v = u32::try_from(val).unwrap();
        let bytes = v.to_be_bytes();
        vec![0x10 | bytes[0], bytes[1], bytes[2], bytes[3]]
    }
}

fn id_bytes(id: u32) -> Vec<u8> {
    let raw = id.to_be_bytes();
    let first_nz = raw.iter().position(|&b| b != 0).unwrap_or(3);
    raw[first_nz..].to_vec()
}

fn make_ebml(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend_from_slice(&encode_vint_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn make_ebml_unknown(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    out.extend_from_slice(payload);
    out
}

fn make_block_payload(track_num: u64, rel_ts: i16, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut out = encode_vint_size(track_num);
    out.extend_from_slice(&rel_ts.to_be_bytes());
    out.push(flags);
    out.extend_from_slice(body);
    out
}

fn build_synthetic_mkv() -> Vec<u8> {
    let doc_type = make_ebml(0x4282, b"matroska");
    let ebml_hdr = make_ebml(0x1A45_DFA3, &doc_type);

    // Info: TimestampScale = 1_000_000 (1ms), Duration = 400.0 (400ms)
    let mut info_p = Vec::new();
    info_p.extend_from_slice(&make_ebml(0x002A_D7B1, &1_000_000_u32.to_be_bytes()));
    info_p.extend_from_slice(&make_ebml(0x4489, &400.0_f64.to_be_bytes()));
    let info = make_ebml(0x1549_A966, &info_p);

    // Track 1: Video H.264 64x64, DefaultDuration = 100ms
    let mut v_set = Vec::new();
    v_set.extend_from_slice(&make_ebml(0xB0, &64_u16.to_be_bytes()));
    v_set.extend_from_slice(&make_ebml(0xBA, &64_u16.to_be_bytes()));
    let mut t1_p = Vec::new();
    t1_p.extend_from_slice(&make_ebml(0xD7, &[1]));
    t1_p.extend_from_slice(&make_ebml(0x83, &[1]));
    t1_p.extend_from_slice(&make_ebml(0x0023_E383, &100_000_000_u32.to_be_bytes()));
    t1_p.extend_from_slice(&make_ebml(0x86, b"V_MPEG4/ISO/AVC"));
    t1_p.extend_from_slice(&make_ebml(0x63A2, &[0x01, 0x64, 0x00, 0x1E]));
    t1_p.extend_from_slice(&make_ebml(0xE0, &v_set));
    let t1 = make_ebml(0xAE, &t1_p);

    // Track 2: Audio AAC 48kHz stereo, DefaultDuration = 20ms
    let mut a_set = Vec::new();
    a_set.extend_from_slice(&make_ebml(0xB5, &48_000.0_f64.to_be_bytes()));
    a_set.extend_from_slice(&make_ebml(0x9F, &[2]));
    let mut t2_p = Vec::new();
    t2_p.extend_from_slice(&make_ebml(0xD7, &[2]));
    t2_p.extend_from_slice(&make_ebml(0x83, &[2]));
    t2_p.extend_from_slice(&make_ebml(0x0023_E383, &20_000_000_u32.to_be_bytes()));
    t2_p.extend_from_slice(&make_ebml(0x86, b"A_AAC"));
    t2_p.extend_from_slice(&make_ebml(0x63A2, &[0x11, 0x90]));
    t2_p.extend_from_slice(&make_ebml(0xE1, &a_set));
    let t2 = make_ebml(0xAE, &t2_p);

    let mut tracks_p = Vec::new();
    tracks_p.extend_from_slice(&t1);
    tracks_p.extend_from_slice(&t2);
    let tracks = make_ebml(0x1654_AE6B, &tracks_p);

    // Cluster 1 (unknown size!): ts = 0
    // - V keyframe SimpleBlock (pts = 0)
    // - A Xiph-laced SimpleBlock: 3 frames ("A0", "A11", "A222"), rel_ts = 0 -> pts = 0, 20, 40
    // - V non-keyframe BlockGroup: Block (rel_ts = 100) + BlockDuration(80) + ReferenceBlock(0) -> pts = 100
    let mut c1_p = Vec::new();
    c1_p.extend_from_slice(&make_ebml(0xE7, &[0]));
    c1_p.extend_from_slice(&make_ebml(0xA3, &make_block_payload(1, 0, 0x80, b"VKF0")));
    let mut xiph_body = vec![2, 2, 3]; // 3 frames, sizes [2, 3, tail=4]
    xiph_body.extend_from_slice(b"A0A11A222");
    c1_p.extend_from_slice(&make_ebml(
        0xA3,
        &make_block_payload(2, 0, 0x82, &xiph_body), // flags 0x82 -> keyframe + Xiph lacing (01 << 1)
    ));
    let mut bg_p = Vec::new();
    bg_p.extend_from_slice(&make_ebml(0xA1, &make_block_payload(1, 100, 0x00, b"VP1")));
    bg_p.extend_from_slice(&make_ebml(0x9B, &[80]));
    bg_p.extend_from_slice(&make_ebml(0xFB, &[0x9C]));
    c1_p.extend_from_slice(&make_ebml(0xA0, &bg_p));
    let cluster1 = make_ebml_unknown(0x1F43_B675, &c1_p);

    // Cluster 2 (known size): ts = 200
    // - V keyframe SimpleBlock (pts = 200)
    // - A EBML-laced SimpleBlock: 3 frames ("B0", "B111", "B2"), sizes [2, 4, 2]
    //   first_size = 2 (0x82), delta = +2 (63 + 2 = 65 -> 0xC1)
    // - A Fixed-laced SimpleBlock: 2 frames ("C0", "C1"), rel_ts = 60 -> pts = 260, 280
    let mut c2_p = Vec::new();
    c2_p.extend_from_slice(&make_ebml(0xE7, &200_u16.to_be_bytes()));
    c2_p.extend_from_slice(&make_ebml(0xA3, &make_block_payload(1, 0, 0x80, b"VKF2")));
    let mut ebml_body = vec![2, 0x82, 0xC1]; // 3 frames, sizes [2, 2+(+2)=4, tail=2]
    ebml_body.extend_from_slice(b"B0B111B2");
    c2_p.extend_from_slice(&make_ebml(
        0xA3,
        &make_block_payload(2, 0, 0x86, &ebml_body), // flags 0x86 -> keyframe + EBML lacing (11 << 1)
    ));
    let mut fixed_body = vec![1]; // 2 frames
    fixed_body.extend_from_slice(b"C0C1");
    c2_p.extend_from_slice(&make_ebml(
        0xA3,
        &make_block_payload(2, 60, 0x84, &fixed_body), // flags 0x84 -> keyframe + Fixed lacing (10 << 1)
    ));
    let cluster2 = make_ebml(0x1F43_B675, &c2_p);

    let mut seg_p = Vec::new();
    seg_p.extend_from_slice(&info);
    seg_p.extend_from_slice(&tracks);
    seg_p.extend_from_slice(&cluster1);
    seg_p.extend_from_slice(&cluster2);
    let segment = make_ebml(0x1853_8067, &seg_p);

    let mut file = Vec::new();
    file.extend_from_slice(&ebml_hdr);
    file.extend_from_slice(&segment);
    file
}

#[test]
fn probe_mkv_and_container_detects_mkv_webm_mp4() {
    let mkv_bytes = build_synthetic_mkv();
    let p_mkv = probe_mkv(&mkv_bytes);
    assert_eq!(p_mkv.format_name, "matroska");
    assert_eq!(p_mkv.confidence, ProbeConfidence::High);

    let webm_hdr = make_ebml(0x1A45_DFA3, &make_ebml(0x4282, b"webm"));
    let p_webm = probe_container(&webm_hdr);
    assert_eq!(p_webm.format_name, "webm");
    assert_eq!(p_webm.confidence, ProbeConfidence::High);

    let mp4_hdr = b"\x00\x00\x00\x18ftypisom";
    let p_mp4 = probe_container(mp4_hdr);
    assert_eq!(p_mp4.format_name, "mp4");
    assert_eq!(p_mp4.confidence, ProbeConfidence::High);
    assert_eq!(probe_mkv(mp4_hdr).confidence, ProbeConfidence::None);
}

#[test]
fn mkv_demuxer_reads_synthetic_tracks_lacing_and_seeks() {
    let bytes = build_synthetic_mkv();
    let mut demuxer = MkvDemuxer::open(MemorySource::from_vec(bytes)).unwrap();

    assert_eq!(demuxer.format_name(), "matroska");
    let info = demuxer.media_info();
    assert_eq!(info.duration, Some(Duration::from_millis(400)));
    assert_eq!(info.streams.len(), 2);

    let v = &info.streams[0];
    assert_eq!(v.id, StreamId(1));
    assert_eq!(v.media_type, MediaType::Video);
    assert_eq!(v.codec.codec_id, CodecId::H264);
    assert_eq!(v.codec.extra_data, vec![0x01, 0x64, 0x00, 0x1E]);
    assert_eq!(v.codec.video.as_ref().unwrap().width, 64);
    assert_eq!(v.codec.video.as_ref().unwrap().height, 64);

    let a = &info.streams[1];
    assert_eq!(a.id, StreamId(2));
    assert_eq!(a.media_type, MediaType::Audio);
    assert_eq!(a.codec.codec_id, CodecId::Aac);
    assert_eq!(a.codec.extra_data, vec![0x11, 0x90]);
    assert_eq!(a.codec.audio.as_ref().unwrap().sample_rate, 48_000);
    assert_eq!(a.codec.audio.as_ref().unwrap().channels, 2);

    let mut pkts = Vec::new();
    loop {
        match demuxer.next_packet() {
            Ok(pkt) => pkts.push(pkt),
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected MKV demux error: {e}"),
        }
    }

    assert_eq!(pkts.len(), 11);
    assert_eq!(pkts[0].data, b"VKF0");
    assert!(pkts[0].is_keyframe());
    assert_eq!(pkts[0].pts, Some(0));

    // Xiph lace audio
    assert_eq!(pkts[1].data, b"A0");
    assert_eq!(pkts[1].pts, Some(0));
    assert_eq!(pkts[2].data, b"A11");
    assert_eq!(pkts[2].pts, Some(20));
    assert_eq!(pkts[3].data, b"A222");
    assert_eq!(pkts[3].pts, Some(40));

    // BlockGroup video P-frame
    assert_eq!(pkts[4].data, b"VP1");
    assert!(!pkts[4].is_keyframe());
    assert_eq!(pkts[4].pts, Some(100));
    assert_eq!(pkts[4].duration, Some(80));

    // Cluster 2 video keyframe + EBML lace + Fixed lace
    assert_eq!(pkts[5].data, b"VKF2");
    assert!(pkts[5].is_keyframe());
    assert_eq!(pkts[5].pts, Some(200));

    assert_eq!(pkts[6].data, b"B0");
    assert_eq!(pkts[7].data, b"B111");
    assert_eq!(pkts[8].data, b"B2");
    assert_eq!(pkts[9].data, b"C0");
    assert_eq!(pkts[9].pts, Some(260));
    assert_eq!(pkts[10].data, b"C1");
    assert_eq!(pkts[10].pts, Some(280));

    // Seek KeyframeBefore at 250ms -> lands on Cluster 2 video keyframe ("VKF2" @ 200ms)
    demuxer
        .seek(
            StreamId(1),
            Timestamp::new(250, TimeBase::MILLIS),
            SeekMode::KeyframeBefore,
        )
        .unwrap();
    let after = demuxer.next_packet().unwrap();
    assert_eq!(after.data, b"VKF2");

    // Seek KeyframeAfter at 50ms -> also lands on "VKF2" @ 200ms
    demuxer
        .seek(
            StreamId(1),
            Timestamp::new(50, TimeBase::MILLIS),
            SeekMode::KeyframeAfter,
        )
        .unwrap();
    let after2 = demuxer.next_packet().unwrap();
    assert_eq!(after2.data, b"VKF2");
}

#[test]
fn mkv_demuxer_rejects_malformed_and_non_seekable_inputs() {
    assert!(matches!(
        MkvDemuxer::open(MemorySource::from_slice(b"not-an-ebml-file")),
        Err(MediaError::InvalidData(_))
    ));

    let stream = StreamSource::new(Cursor::new(vec![0_u8; 32]));
    assert!(matches!(
        MkvDemuxer::open(stream),
        Err(MediaError::UnsupportedFormat(_))
    ));
}

#[test]
fn mkv_muxer_roundtrips_video_and_audio_with_mkv_demuxer() {
    use media_container::{MkvMuxer, Muxer, probe_container};
    use media_core::{
        AudioParameters, CodecId, CodecParameters, MediaType, Metadata, Packet, PacketFlags,
        Rational, Stream, StreamId, TimeBase, VideoParameters,
    };

    let ms_tb = TimeBase::new(1, 1_000).unwrap();
    let mut v_codec = CodecParameters::new(CodecId::H264);
    v_codec.extra_data = vec![0x01, 0x42, 0xE0, 0x1E];
    v_codec.video = Some(VideoParameters {
        width: 1280,
        height: 720,
        frame_rate: Some(Rational::new(30, 1).unwrap()),
    });
    let v_stream = Stream {
        id: StreamId(1),
        index: 0,
        media_type: MediaType::Video,
        codec: v_codec,
        time_base: ms_tb,
        duration: None,
        start_time: Some(0),
        metadata: Metadata::default(),
    };

    let mut a_codec = CodecParameters::new(CodecId::Aac);
    a_codec.extra_data = vec![0x11, 0x90];
    a_codec.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });
    let a_stream = Stream {
        id: StreamId(2),
        index: 1,
        media_type: MediaType::Audio,
        codec: a_codec,
        time_base: ms_tb,
        duration: None,
        start_time: Some(0),
        metadata: Metadata::default(),
    };

    let mut cursor = Cursor::new(Vec::new());
    let mut muxer = MkvMuxer::new(&mut cursor);
    let v_sid = muxer.add_stream(&v_stream).expect("add video");
    let a_sid = muxer.add_stream(&a_stream).expect("add audio");
    muxer.write_header().expect("write header");

    let mut p0 = Packet::new(v_sid, b"IDR0".to_vec(), ms_tb);
    p0.pts = Some(0);
    p0.flags = PacketFlags::KEYFRAME;
    muxer.write_packet(&p0).unwrap();

    let mut p1 = Packet::new(a_sid, b"AAC0".to_vec(), ms_tb);
    p1.pts = Some(0);
    p1.flags = PacketFlags::KEYFRAME;
    muxer.write_packet(&p1).unwrap();

    let mut p2 = Packet::new(v_sid, b"P1".to_vec(), ms_tb);
    p2.pts = Some(33);
    muxer.write_packet(&p2).unwrap();

    let mut p3 = Packet::new(v_sid, b"IDR2".to_vec(), ms_tb);
    p3.pts = Some(1000);
    p3.duration = Some(33);
    p3.flags = PacketFlags::KEYFRAME;
    muxer.write_packet(&p3).unwrap();

    muxer.finalize().expect("finalize mkv");
    let bytes = cursor.into_inner();
    assert_eq!(probe_container(&bytes[..16]).format_name, "matroska");

    let mut demux = MkvDemuxer::open(MemorySource::from_vec(bytes)).expect("open muxed mkv");
    let info = demux.media_info();
    assert_eq!(info.streams.len(), 2);
    assert_eq!(info.streams[0].codec.codec_id, CodecId::H264);
    assert_eq!(info.streams[1].codec.codec_id, CodecId::Aac);

    let r0 = demux.next_packet().unwrap();
    assert_eq!(r0.data, b"IDR0");
    assert!(r0.is_keyframe());
    let r1 = demux.next_packet().unwrap();
    assert_eq!(r1.data, b"AAC0");
    let r2 = demux.next_packet().unwrap();
    assert_eq!(r2.data, b"P1");
    assert!(!r2.is_keyframe());
    let r3 = demux.next_packet().unwrap();
    assert_eq!(r3.data, b"IDR2");
    assert!(r3.is_keyframe());
    assert_eq!(r3.pts, Some(1000));
}

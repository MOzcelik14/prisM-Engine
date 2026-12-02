//! Unit and roundtrip tests for `Mp4Muxer`.

#![allow(clippy::similar_names)]

use std::io::Cursor;
use std::time::Duration;

use media_container::{Demuxer, Mp4Demuxer, Mp4Muxer, Muxer, ProbeConfidence, SeekMode, probe_mp4};
use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaType, Metadata, Packet,
    PacketFlags, Stream, StreamId, TimeBase, Timestamp, VideoParameters,
};
use media_io::MemorySource;

fn dummy_video_stream() -> Stream {
    let mut codec = CodecParameters::new(CodecId::H264);
    codec.extra_data = vec![0x01, 0x64, 0x00, 0x1E];
    codec.video = Some(VideoParameters {
        width: 320,
        height: 180,
        frame_rate: None,
    });
    Stream {
        id: StreamId(1),
        index: 0,
        media_type: MediaType::Video,
        codec,
        time_base: TimeBase::MPEG_TS,
        duration: None,
        start_time: None,
        metadata: Metadata::new(),
    }
}

fn dummy_audio_stream() -> Stream {
    let mut codec = CodecParameters::new(CodecId::Aac);
    codec.extra_data = vec![0x11, 0x90];
    codec.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });
    Stream {
        id: StreamId(2),
        index: 1,
        media_type: MediaType::Audio,
        codec,
        time_base: TimeBase::new(1, 48_000).unwrap(),
        duration: None,
        start_time: None,
        metadata: Metadata::new(),
    }
}

#[test]
fn mp4_muxer_writes_video_audio_bframes_and_roundtrips() {
    let mut muxer = Mp4Muxer::new(Cursor::new(Vec::new()));
    assert_eq!(muxer.format_name(), "mp4");

    let vid_id = muxer.add_stream(&dummy_video_stream()).unwrap();
    let aud_id = muxer.add_stream(&dummy_audio_stream()).unwrap();
    assert_eq!(vid_id, StreamId(1));
    assert_eq!(aud_id, StreamId(2));

    muxer.write_header().unwrap();

    // 4 video frames @ 30fps (3000 ticks @ 90kHz), including B-frame reorder + second IDR.
    let v_specs: &[(&[u8], i64, i64, bool)] = &[
        (b"IDR0", 0, 3_000, true),
        (b"PRE1", 3_000, 9_000, false),
        (b"BFR2", 6_000, 6_000, false),
        (b"IDR3", 9_000, 12_000, true),
    ];
    for &(payload, dts, pts, kf) in v_specs {
        let mut pkt = Packet::new(vid_id, payload.to_vec(), TimeBase::MPEG_TS);
        pkt.dts = Some(dts);
        pkt.pts = Some(pts);
        pkt.duration = Some(3_000);
        if kf {
            pkt.flags = PacketFlags::KEYFRAME;
        }
        muxer.write_packet(&pkt).unwrap();
    }

    // 2 AAC audio packets @ 48kHz (6000 samples each = 125ms each).
    for (idx, payload) in [b"AAC0".as_slice(), b"AAC1".as_slice()].iter().enumerate() {
        let mut pkt = Packet::new(aud_id, payload.to_vec(), TimeBase::new(1, 48_000).unwrap());
        let ticks = i64::try_from(idx).unwrap() * 6_000;
        pkt.dts = Some(ticks);
        pkt.pts = Some(ticks);
        pkt.duration = Some(6_000);
        pkt.flags = PacketFlags::KEYFRAME;
        muxer.write_packet(&pkt).unwrap();
    }

    muxer.finalize().unwrap();
    let bytes = muxer.into_inner().into_inner();

    let probed = probe_mp4(&bytes);
    assert_eq!(probed.format_name, "mp4");
    assert_eq!(probed.confidence, ProbeConfidence::High);

    let mut demuxer = Mp4Demuxer::open(MemorySource::from_vec(bytes)).unwrap();
    assert_eq!(demuxer.format_name(), "mp4");
    let info = demuxer.media_info();
    assert_eq!(info.streams.len(), 2);
    // 12000 ticks @ 90kHz = 133.33ms, audio 12000 @ 48kHz = 250ms
    assert_eq!(info.duration, Some(Duration::from_millis(250)));

    let vs = &info.streams[0];
    assert_eq!(vs.codec.codec_id, CodecId::H264);
    assert_eq!(vs.codec.extra_data, vec![0x01, 0x64, 0x00, 0x1E]);
    assert_eq!(vs.codec.video.as_ref().unwrap().width, 320);
    assert_eq!(vs.codec.video.as_ref().unwrap().height, 180);

    let as_ = &info.streams[1];
    assert_eq!(as_.codec.codec_id, CodecId::Aac);
    assert_eq!(as_.codec.extra_data, vec![0x11, 0x90]);
    assert_eq!(as_.codec.audio.as_ref().unwrap().sample_rate, 48_000);
    assert_eq!(as_.codec.audio.as_ref().unwrap().channels, 2);

    let mut packets = Vec::new();
    loop {
        match demuxer.next_packet() {
            Ok(pkt) => packets.push(pkt),
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected demux error: {e}"),
        }
    }
    assert_eq!(packets.len(), 6);

    let v_pkts: Vec<_> = packets
        .iter()
        .filter(|p| p.stream_id == StreamId(1))
        .collect();
    assert_eq!(v_pkts.len(), 4);
    assert_eq!(v_pkts[0].data, b"IDR0");
    assert!(v_pkts[0].is_keyframe());
    assert_eq!(v_pkts[0].pts, Some(3_000));
    assert_eq!(v_pkts[1].data, b"PRE1");
    assert!(!v_pkts[1].is_keyframe());
    assert_eq!(v_pkts[1].dts, Some(3_000));
    assert_eq!(v_pkts[1].pts, Some(9_000));
    assert_eq!(v_pkts[2].data, b"BFR2");
    assert!(!v_pkts[2].is_keyframe());
    assert_eq!(v_pkts[2].dts, Some(6_000));
    assert_eq!(v_pkts[2].pts, Some(6_000));
    assert_eq!(v_pkts[3].data, b"IDR3");
    assert!(v_pkts[3].is_keyframe());
    assert_eq!(v_pkts[3].pts, Some(12_000));

    // Seek to 140ms (~12600 ticks @ 90kHz) -> KeyframeBefore hits IDR3 (pts=12000).
    demuxer
        .seek(
            StreamId(1),
            Timestamp::new(140, TimeBase::MILLIS),
            SeekMode::KeyframeBefore,
        )
        .unwrap();
    let after = demuxer.next_packet().unwrap();
    assert_eq!(after.data, b"IDR3");
}

#[test]
fn mp4_muxer_enforces_lifecycle_and_errors() {
    let mut empty = Mp4Muxer::new(Cursor::new(Vec::new()));
    assert!(empty.write_header().is_err());

    let vs = dummy_video_stream();
    let sid = empty.add_stream(&vs).unwrap();

    // Packet/finalize before write_header rejected.
    let pkt = Packet::new(sid, vec![1, 2, 3], TimeBase::MPEG_TS);
    assert!(empty.write_packet(&pkt).is_err());
    assert!(empty.finalize().is_err());

    empty.write_header().unwrap();
    // Adding stream after write_header rejected.
    assert!(empty.add_stream(&dummy_audio_stream()).is_err());
    // Unknown stream ID rejected cleanly.
    let bad_pkt = Packet::new(StreamId(99), vec![1], TimeBase::MPEG_TS);
    assert!(matches!(
        empty.write_packet(&bad_pkt),
        Err(MediaError::StreamNotFound(StreamId(99)))
    ));

    empty.finalize().unwrap();
    // Double finalize rejected.
    assert!(empty.finalize().is_err());
}

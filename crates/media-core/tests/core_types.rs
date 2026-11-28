//! Integration tests for `media-core`.

use std::io;
use std::time::Duration;

use media_core::{
    CodecId, CodecParameters, MediaError, MediaInfo, MediaType, Metadata, Packet, PacketFlags,
    Rational, Stream, StreamId, TimeBase, Timestamp, VideoParameters,
};

#[test]
fn time_base_validation_and_rescale() {
    assert!(TimeBase::new(0, 90_000).is_err());
    assert!(TimeBase::new(1, 0).is_err());
    assert!(Rational::new(30, 0).is_err());

    let ts = Timestamp::new(90_000, TimeBase::MPEG_TS);
    let in_ms = ts
        .rescale_to(TimeBase::MILLIS)
        .expect("rescale should succeed");
    assert_eq!(in_ms.value, 1_000);
    assert_eq!(ts.as_duration(), Some(Duration::from_secs(1)));

    let negative = Timestamp::new(-10, TimeBase::MILLIS);
    assert_eq!(negative.as_duration(), None);
}

#[test]
fn time_base_rescale_prevents_overflow() {
    let huge = Timestamp::new(i64::MAX, TimeBase::SECONDS);
    assert_eq!(huge.rescale_to(TimeBase::NANOS), None);
}

#[test]
fn packet_flags_and_stream_lookup() {
    let id = StreamId(1);
    let mut pkt = Packet::new(id, vec![0x00, 0x00, 0x00, 0x01], TimeBase::MPEG_TS);
    assert!(!pkt.is_keyframe());
    pkt.flags = pkt.flags.union(PacketFlags::KEYFRAME);
    assert!(pkt.is_keyframe());
    assert_eq!(pkt.len(), 4);

    let mut codec = CodecParameters::new(CodecId::H264);
    codec.video = Some(VideoParameters {
        width: 1920,
        height: 1080,
        frame_rate: Some(Rational::new(30, 1).unwrap()),
    });

    let stream = Stream {
        id,
        index: 0,
        media_type: MediaType::Video,
        codec,
        time_base: TimeBase::MPEG_TS,
        duration: Some(90_000),
        start_time: Some(0),
        metadata: Metadata::new(),
    };

    let info = MediaInfo {
        format_name: "mp4".to_owned(),
        duration: Some(Duration::from_secs(1)),
        streams: vec![stream],
        metadata: Metadata::new(),
    };

    assert!(info.stream(StreamId(1)).is_some());
    assert!(info.stream(StreamId(2)).is_none());
    assert_eq!(info.video_streams().count(), 1);
    assert_eq!(info.audio_streams().count(), 0);
}

#[test]
fn io_unexpected_eof_maps_cleanly() {
    let err: MediaError = io::Error::new(io::ErrorKind::UnexpectedEof, "eof").into();
    assert!(matches!(err, MediaError::UnexpectedEof));
    assert!(!err.is_recoverable());
    assert!(MediaError::NeedMoreData.is_recoverable());
    assert!(MediaError::EndOfStream.is_recoverable());
    assert!(MediaError::UnsupportedCodec(CodecId::H265).is_unsupported_codec());
    assert!(MediaError::UnsupportedFormat("mkv".to_owned()).is_unsupported());
}

#[test]
fn rational_timebase_and_checked_timestamp_math() {
    let ntsc = Rational::new(30_000, 1001).unwrap();
    let tb = TimeBase::from_rational(ntsc).unwrap();
    assert_eq!(tb.as_rational(), ntsc);

    let ts = Timestamp::new(100, tb);
    assert_eq!(ts.checked_add(50).unwrap().value, 150);
    assert_eq!(ts.checked_sub(40).unwrap().value, 60);
    assert_eq!(Timestamp::new(i64::MAX, tb).checked_add(1), None);

    let mut meta = Metadata::new();
    meta.insert("timecode", "01:00:05:12");
    let stream = Stream {
        id: StreamId(1),
        index: 0,
        media_type: MediaType::Video,
        codec: CodecParameters::new(CodecId::H264),
        time_base: tb,
        duration: None,
        start_time: None,
        metadata: meta,
    };
    assert_eq!(stream.start_timecode(), Some("01:00:05:12"));
}

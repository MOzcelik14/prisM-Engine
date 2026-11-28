//! Integration tests for `media-audio`.

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout};
use media_core::{FrameInfo, MediaError, TimeBase};

#[test]
fn allocate_interleaved_and_planar_audio_frames() {
    let info = FrameInfo::new(TimeBase::MILLIS);
    let interleaved = AudioFrame::allocate(
        48_000,
        ChannelLayout::Stereo,
        SampleFormat::F32,
        SampleLayout::Interleaved,
        1024,
        info,
    )
    .unwrap();
    assert_eq!(interleaved.channels(), 2);
    assert_eq!(interleaved.buffer.planes().len(), 1);
    assert_eq!(interleaved.buffer.plane(0).unwrap().len(), 1024 * 2 * 4);

    let planar = AudioFrame::allocate(
        48_000,
        ChannelLayout::Surround51,
        SampleFormat::I16,
        SampleLayout::Planar,
        512,
        info,
    )
    .unwrap();
    assert_eq!(planar.channels(), 6);
    assert_eq!(planar.buffer.planes().len(), 6);
    assert_eq!(planar.buffer.plane(5).unwrap().len(), 512 * 2);
}

#[test]
fn zero_sample_rate_or_channels_rejected() {
    let info = FrameInfo::new(TimeBase::MILLIS);
    let err = AudioFrame::allocate(
        0,
        ChannelLayout::Mono,
        SampleFormat::I16,
        SampleLayout::Interleaved,
        256,
        info,
    )
    .unwrap_err();
    assert!(matches!(err, MediaError::InvalidData(_)));

    let err2 = AudioFrame::allocate(
        44_100,
        ChannelLayout::Custom(0),
        SampleFormat::I16,
        SampleLayout::Interleaved,
        256,
        info,
    )
    .unwrap_err();
    assert!(matches!(err2, MediaError::InvalidData(_)));
}

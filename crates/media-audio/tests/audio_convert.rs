//! Integration tests for `media-audio` sample format conversion and resampling.

use media_audio::{
    AudioFrame, ChannelLayout, SampleFormat, SampleLayout, convert_audio_frame,
    to_playback_s16le_48k_stereo,
};
use media_core::{FrameInfo, MediaError, TimeBase};

#[test]
fn f32_planar_mono_to_playback_s16le_48k_stereo() {
    let info = FrameInfo::new(TimeBase::MILLIS);
    let mut src = AudioFrame::allocate(
        24_000,
        ChannelLayout::Mono,
        SampleFormat::F32,
        SampleLayout::Planar,
        4,
        info,
    )
    .unwrap();

    // Write 4 samples: [0.0, 0.5, -0.5, 1.0]
    let samples = [0.0_f32, 0.5, -0.5, 1.0];
    let plane = &mut src.buffer.planes_mut()[0];
    for (i, &v) in samples.iter().enumerate() {
        plane[i * 4..(i + 1) * 4].copy_from_slice(&v.to_ne_bytes());
    }

    let out = to_playback_s16le_48k_stereo(&src).unwrap();
    assert_eq!(out.sample_rate, 48_000);
    assert_eq!(out.channels(), 2);
    assert_eq!(out.sample_format, SampleFormat::I16);
    assert_eq!(out.sample_layout, SampleLayout::Interleaved);
    assert_eq!(out.num_samples, 8); // 24kHz -> 48kHz doubles sample count

    // Check first stereo frame (0.0 -> L=0, R=0) and third stereo frame (0.5 -> ~16384)
    let raw = out.buffer.plane(0).unwrap();
    let l0 = i16::from_ne_bytes([raw[0], raw[1]]);
    let r0 = i16::from_ne_bytes([raw[2], raw[3]]);
    assert_eq!((l0, r0), (0, 0));

    let l2 = i16::from_ne_bytes([raw[8], raw[9]]);
    let r2 = i16::from_ne_bytes([raw[10], raw[11]]);
    assert!((l2 - 16_384).abs() <= 1);
    assert_eq!(l2, r2);
}

#[test]
fn i16_roundtrip_and_zero_rate_rejected() {
    let info = FrameInfo::new(TimeBase::MILLIS);
    let mut src = AudioFrame::allocate(
        48_000,
        ChannelLayout::Stereo,
        SampleFormat::I16,
        SampleLayout::Interleaved,
        2,
        info,
    )
    .unwrap();
    let vals = [12_345_i16, -23_456, 0, 32_767];
    let plane = &mut src.buffer.planes_mut()[0];
    for (i, &v) in vals.iter().enumerate() {
        plane[i * 2..(i + 1) * 2].copy_from_slice(&v.to_ne_bytes());
    }

    let f32_planar = convert_audio_frame(
        &src,
        48_000,
        ChannelLayout::Stereo,
        SampleFormat::F32,
        SampleLayout::Planar,
    )
    .unwrap();
    let back = to_playback_s16le_48k_stereo(&f32_planar).unwrap();
    let raw = back.buffer.plane(0).unwrap();
    for (i, &orig) in vals.iter().enumerate() {
        let got = i16::from_ne_bytes([raw[i * 2], raw[i * 2 + 1]]);
        assert!((i32::from(got) - i32::from(orig)).abs() <= 1);
    }

    assert!(matches!(
        convert_audio_frame(
            &src,
            0,
            ChannelLayout::Stereo,
            SampleFormat::I16,
            SampleLayout::Interleaved
        ),
        Err(MediaError::InvalidData(_))
    ));
}

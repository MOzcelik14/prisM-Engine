//! Integration tests for `media-audio` sample format conversion and resampling.

use media_audio::{
    AudioFrame, ChannelLayout, ResampleQuality, SampleFormat, SampleLayout, convert_audio_frame,
    convert_audio_frame_with_quality, to_playback_s16le_48k_stereo,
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

#[test]
#[allow(clippy::cast_precision_loss)]
fn windowed_sinc_resamples_44100_to_48000_sine_accurately() {
    let info = FrameInfo::new(TimeBase::MILLIS);
    let in_rate = 44_100_u32;
    let out_rate = 48_000_u32;
    let in_samples = 4_410_usize; // 100 ms
    let freq_hz = 1_000.0_f64;

    let mut src = AudioFrame::allocate(
        in_rate,
        ChannelLayout::Mono,
        SampleFormat::F32,
        SampleLayout::Planar,
        in_samples,
        info,
    )
    .unwrap();
    let plane = &mut src.buffer.planes_mut()[0];
    for i in 0..in_samples {
        let s = (2.0 * std::f64::consts::PI * freq_hz * (i as f64) / f64::from(in_rate)).sin();
        #[allow(clippy::cast_possible_truncation)]
        let val = s as f32;
        plane[i * 4..(i + 1) * 4].copy_from_slice(&val.to_ne_bytes());
    }

    let out_sinc = convert_audio_frame_with_quality(
        &src,
        out_rate,
        ChannelLayout::Mono,
        SampleFormat::F32,
        SampleLayout::Planar,
        ResampleQuality::WindowedSinc,
    )
    .unwrap();
    let out_linear = convert_audio_frame_with_quality(
        &src,
        out_rate,
        ChannelLayout::Mono,
        SampleFormat::F32,
        SampleLayout::Planar,
        ResampleQuality::FastLinear,
    )
    .unwrap();

    assert_eq!(out_sinc.num_samples, 4_800);
    assert_eq!(out_linear.num_samples, 4_800);

    let compute_snr = |frame: &AudioFrame| -> f64 {
        let raw = frame.buffer.plane(0).unwrap();
        let mut sig = 0.0_f64;
        let mut err = 0.0_f64;
        for i in 16..(frame.num_samples - 16) {
            let got = f64::from(f32::from_ne_bytes([
                raw[i * 4],
                raw[i * 4 + 1],
                raw[i * 4 + 2],
                raw[i * 4 + 3],
            ]));
            let expected =
                (2.0 * std::f64::consts::PI * freq_hz * (i as f64) / f64::from(out_rate)).sin();
            sig += expected * expected;
            err += (got - expected) * (got - expected);
        }
        10.0 * (sig / err).log10()
    };

    let snr_sinc = compute_snr(&out_sinc);
    let snr_linear = compute_snr(&out_linear);
    assert!(
        snr_sinc > 45.0,
        "WindowedSinc 44.1k->48k SNR too low: {snr_sinc:.2} dB"
    );
    assert!(
        snr_sinc > snr_linear,
        "expected WindowedSinc ({snr_sinc:.2} dB) > FastLinear ({snr_linear:.2} dB)"
    );
}

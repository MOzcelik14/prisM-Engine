//! Audio sample format conversion, channel remapping, and resampling.

use media_core::{MediaError, Result};

use crate::format::{ChannelLayout, SampleFormat, SampleLayout};
use crate::frame::AudioFrame;

/// Resampling algorithm quality used during sample-rate conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ResampleQuality {
    /// Fast 2-tap linear interpolation.
    FastLinear,
    /// 16-tap Hann-windowed sinc interpolation with anti-aliasing low-pass scaling (default).
    #[default]
    WindowedSinc,
}

/// Converts an [`AudioFrame`] to the requested sample rate, channel layout,
/// sample format, and memory layout using default high-quality [`ResampleQuality::WindowedSinc`].
pub fn convert_audio_frame(
    frame: &AudioFrame,
    target_rate: u32,
    target_channels: ChannelLayout,
    target_format: SampleFormat,
    target_layout: SampleLayout,
) -> Result<AudioFrame> {
    convert_audio_frame_with_quality(
        frame,
        target_rate,
        target_channels,
        target_format,
        target_layout,
        ResampleQuality::WindowedSinc,
    )
}

/// Converts an [`AudioFrame`] using the specified [`ResampleQuality`].
pub fn convert_audio_frame_with_quality(
    frame: &AudioFrame,
    target_rate: u32,
    target_channels: ChannelLayout,
    target_format: SampleFormat,
    target_layout: SampleLayout,
    quality: ResampleQuality,
) -> Result<AudioFrame> {
    let src_ch = usize::from(frame.channels());
    let dst_ch = usize::from(target_channels.channels());
    if frame.sample_rate == 0 || target_rate == 0 || src_ch == 0 || dst_ch == 0 {
        return Err(MediaError::InvalidData(
            "audio conversion requires non-zero sample rate and channels".to_owned(),
        ));
    }

    if frame.num_samples == 0 {
        return AudioFrame::allocate(
            target_rate,
            target_channels,
            target_format,
            target_layout,
            0,
            frame.info,
        );
    }

    // 1. Decode source samples into normalized planar f32 (`[-1.0, 1.0]`).
    let src_planar = decode_to_f32_planar(frame, src_ch)?;

    // 2. Remap channels to `dst_ch`.
    let remapped = remap_channels(&src_planar, src_ch, dst_ch, frame.num_samples);

    // 3. Resample if sample rates differ.
    let resampled = if frame.sample_rate == target_rate {
        remapped
    } else {
        match quality {
            ResampleQuality::FastLinear => {
                resample_linear(&remapped, frame.num_samples, frame.sample_rate, target_rate)
            }
            ResampleQuality::WindowedSinc => {
                resample_windowed_sinc(&remapped, frame.num_samples, frame.sample_rate, target_rate)
            }
        }
    };
    let out_samples = resampled[0].len();

    // 4. Encode into target SampleFormat + SampleLayout.
    let mut out = AudioFrame::allocate(
        target_rate,
        target_channels,
        target_format,
        target_layout,
        out_samples,
        frame.info,
    )?;
    encode_from_f32_planar(&resampled, &mut out, dst_ch, out_samples)?;
    Ok(out)
}

/// Convenience converter producing **48 kHz, 16-bit signed (`I16`), stereo, interleaved PCM**
/// ready for desktop audio playback sinks.
pub fn to_playback_s16le_48k_stereo(frame: &AudioFrame) -> Result<AudioFrame> {
    convert_audio_frame(
        frame,
        48_000,
        ChannelLayout::Stereo,
        SampleFormat::I16,
        SampleLayout::Interleaved,
    )
}

fn decode_to_f32_planar(frame: &AudioFrame, channels: usize) -> Result<Vec<Vec<f32>>> {
    let n = frame.num_samples;
    let bps = frame.sample_format.bytes_per_sample();
    let mut out = vec![vec![0.0_f32; n]; channels];

    match frame.sample_layout {
        SampleLayout::Interleaved => {
            let raw = frame.buffer.plane(0).ok_or_else(|| {
                MediaError::InvalidData("missing interleaved audio plane".to_owned())
            })?;
            let expected = n * channels * bps;
            if raw.len() < expected {
                return Err(MediaError::BufferTooSmall {
                    expected,
                    actual: raw.len(),
                });
            }
            for s in 0..n {
                for (ch, ch_buf) in out.iter_mut().enumerate() {
                    let off = (s * channels + ch) * bps;
                    ch_buf[s] = read_sample_f32(&raw[off..off + bps], frame.sample_format);
                }
            }
        }
        SampleLayout::Planar => {
            let expected = n * bps;
            for (ch, ch_buf) in out.iter_mut().enumerate() {
                let raw = frame
                    .buffer
                    .plane(ch)
                    .ok_or_else(|| MediaError::InvalidData(format!("missing audio plane {ch}")))?;
                if raw.len() < expected {
                    return Err(MediaError::BufferTooSmall {
                        expected,
                        actual: raw.len(),
                    });
                }
                for (s, dst) in ch_buf.iter_mut().enumerate() {
                    let off = s * bps;
                    *dst = read_sample_f32(&raw[off..off + bps], frame.sample_format);
                }
            }
        }
    }

    Ok(out)
}

fn encode_from_f32_planar(
    src: &[Vec<f32>],
    out: &mut AudioFrame,
    channels: usize,
    samples: usize,
) -> Result<()> {
    let bps = out.sample_format.bytes_per_sample();
    let fmt = out.sample_format;
    match out.sample_layout {
        SampleLayout::Interleaved => {
            let dst = out.buffer.planes_mut().get_mut(0).ok_or_else(|| {
                MediaError::InvalidData("missing destination audio plane".to_owned())
            })?;
            for s in 0..samples {
                for (ch, ch_buf) in src.iter().enumerate().take(channels) {
                    let off = (s * channels + ch) * bps;
                    write_sample_f32(ch_buf[s], &mut dst[off..off + bps], fmt);
                }
            }
        }
        SampleLayout::Planar => {
            for (ch, ch_buf) in src.iter().enumerate().take(channels) {
                let dst = out.buffer.planes_mut().get_mut(ch).ok_or_else(|| {
                    MediaError::InvalidData(format!("missing destination plane {ch}"))
                })?;
                for (s, &val) in ch_buf.iter().enumerate() {
                    let off = s * bps;
                    write_sample_f32(val, &mut dst[off..off + bps], fmt);
                }
            }
        }
    }
    Ok(())
}

fn remap_channels(src: &[Vec<f32>], src_ch: usize, dst_ch: usize, samples: usize) -> Vec<Vec<f32>> {
    if src_ch == dst_ch {
        return src.to_vec();
    }
    if src_ch == 1 && dst_ch == 2 {
        return vec![src[0].clone(), src[0].clone()];
    }
    if dst_ch == 1 && src_ch >= 2 {
        let mut mono = Vec::with_capacity(samples);
        for s in 0..samples {
            let sum: f32 = src.iter().map(|c| c[s]).sum();
            #[allow(clippy::cast_precision_loss)]
            mono.push(sum / (src_ch as f32));
        }
        return vec![mono];
    }

    let mut out = vec![vec![0.0_f32; samples]; dst_ch];
    for (ch, dst) in out.iter_mut().enumerate() {
        let src_idx = ch.min(src_ch - 1);
        dst.copy_from_slice(&src[src_idx]);
    }
    out
}

fn resample_linear(src: &[Vec<f32>], in_len: usize, in_rate: u32, out_rate: u32) -> Vec<Vec<f32>> {
    let out_len_u64 = (u64::try_from(in_len).unwrap_or(0) * u64::from(out_rate))
        .div_ceil(u64::from(in_rate))
        .max(1);
    let out_len = usize::try_from(out_len_u64).unwrap_or(in_len);

    let mut out = vec![vec![0.0_f32; out_len]; src.len()];
    #[allow(clippy::cast_precision_loss)]
    let ratio = f64::from(in_rate) / f64::from(out_rate);

    for (ch, dst) in out.iter_mut().enumerate() {
        let s_ch = &src[ch];
        for (i, slot) in dst.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let pos = (i as f64) * ratio;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let idx0 = (pos.floor() as usize).min(in_len - 1);
            let idx1 = (idx0 + 1).min(in_len - 1);
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let frac = (pos - (idx0 as f64)) as f32;
            *slot = s_ch[idx0] + (s_ch[idx1] - s_ch[idx0]) * frac;
        }
    }
    out
}

fn resample_windowed_sinc(
    src: &[Vec<f32>],
    in_len: usize,
    in_rate: u32,
    out_rate: u32,
) -> Vec<Vec<f32>> {
    const HALF_TAPS: isize = 8;
    const HALF_TAPS_F: f64 = 8.0;

    let out_len_u64 = (u64::try_from(in_len).unwrap_or(0) * u64::from(out_rate))
        .div_ceil(u64::from(in_rate))
        .max(1);
    let out_len = usize::try_from(out_len_u64).unwrap_or(in_len);

    let mut out = vec![vec![0.0_f32; out_len]; src.len()];
    let ratio = f64::from(in_rate) / f64::from(out_rate);
    let cutoff = if out_rate < in_rate {
        f64::from(out_rate) / f64::from(in_rate)
    } else {
        1.0
    };
    #[allow(clippy::cast_possible_wrap)]
    let max_idx = (in_len - 1) as isize;

    for (ch, dst) in out.iter_mut().enumerate() {
        let s_ch = &src[ch];
        for (i, slot) in dst.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let center = (i as f64) * ratio;
            #[allow(clippy::cast_possible_truncation)]
            let base = center.floor() as isize;
            let mut sum = 0.0_f64;
            let mut w_sum = 0.0_f64;

            for k in (base - (HALF_TAPS - 1))..=(base + HALF_TAPS) {
                #[allow(clippy::cast_precision_loss)]
                let d = (k as f64) - center;
                if d.abs() >= HALF_TAPS_F {
                    continue;
                }
                let hann = 0.5 + 0.5 * (std::f64::consts::PI * d / HALF_TAPS_F).cos();
                let sinc = if d.abs() < 1e-12 {
                    1.0
                } else {
                    let x = std::f64::consts::PI * d * cutoff;
                    x.sin() / x
                };
                let w = hann * sinc * cutoff;
                #[allow(clippy::cast_sign_loss)]
                let idx = k.clamp(0, max_idx) as usize;
                sum += w * f64::from(s_ch[idx]);
                w_sum += w;
            }

            if w_sum.abs() < 1e-12 {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let nearest = (center.round().max(0.0) as usize).min(in_len - 1);
                *slot = s_ch[nearest];
            } else {
                #[allow(clippy::cast_possible_truncation)]
                {
                    *slot = (sum / w_sum) as f32;
                }
            }
        }
    }

    out
}

fn read_sample_f32(bytes: &[u8], fmt: SampleFormat) -> f32 {
    match fmt {
        SampleFormat::U8 => (f32::from(bytes[0]) - 128.0) / 128.0,
        SampleFormat::I16 => {
            let v = i16::from_ne_bytes([bytes[0], bytes[1]]);
            f32::from(v) / 32_768.0
        }
        SampleFormat::I32 => {
            let v = i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            #[allow(clippy::cast_precision_loss)]
            {
                (v as f32) / 2_147_483_648.0
            }
        }
        SampleFormat::F32 => f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        SampleFormat::F64 => {
            let v = f64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            #[allow(clippy::cast_possible_truncation)]
            {
                v as f32
            }
        }
    }
}

fn write_sample_f32(val: f32, dst: &mut [u8], fmt: SampleFormat) {
    let clamped = val.clamp(-1.0, 1.0);
    match fmt {
        SampleFormat::U8 => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let u = ((clamped * 127.0) + 128.0).round().clamp(0.0, 255.0) as u8;
            dst[0] = u;
        }
        SampleFormat::I16 => {
            #[allow(clippy::cast_possible_truncation)]
            let s = (clamped * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
            dst.copy_from_slice(&s.to_ne_bytes());
        }
        SampleFormat::I32 => {
            #[allow(clippy::cast_possible_truncation)]
            let s = (f64::from(clamped) * 2_147_483_647.0)
                .round()
                .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
            dst.copy_from_slice(&s.to_ne_bytes());
        }
        SampleFormat::F32 => {
            dst.copy_from_slice(&val.to_ne_bytes());
        }
        SampleFormat::F64 => {
            dst.copy_from_slice(&f64::from(val).to_ne_bytes());
        }
    }
}

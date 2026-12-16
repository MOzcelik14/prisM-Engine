//! Audio DSP primitives: ITU-R BS.1770-4 / EBU R128 loudness metering,
//! peak/soft limiting, dynamics compression, and smooth fades.

use std::f64::consts::PI;

use crate::format::{SampleFormat, SampleLayout};
use crate::frame::AudioFrame;

/// Summary measurements produced by [`EbuR128Meter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessStats {
    /// Integrated gated loudness in LUFS (`f64::NEG_INFINITY` for digital silence).
    pub integrated_lufs: f64,
    /// Maximum 400 ms momentary loudness in LUFS.
    pub momentary_max_lufs: f64,
    /// Maximum sample peak across all channels in dBFS (`f64::NEG_INFINITY` for digital silence).
    pub sample_peak_dbfs: f64,
}

impl LoudnessStats {
    /// Computes a linear gain multiplier to reach `target_lufs`, clamped by `[-max_gain_db, max_gain_db]`.
    ///
    /// Returns `1.0` if `integrated_lufs` is non-finite (e.g. silence).
    pub fn linear_gain_for_target(self, target_lufs: f64, max_gain_db: f64) -> f32 {
        if !self.integrated_lufs.is_finite() || !target_lufs.is_finite() {
            return 1.0;
        }
        let max_db = max_gain_db.abs();
        let delta_db = (target_lufs - self.integrated_lufs).clamp(-max_db, max_db);
        #[allow(clippy::cast_possible_truncation)]
        let gain = 10.0_f64.powf(delta_db / 20.0) as f32;
        gain
    }
}

#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn new(b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Stage 1 K-weighting high-shelf (+4 dB above ~1.5 kHz) for `sample_rate`.
    fn k_weight_stage1(sample_rate: u32) -> Self {
        if sample_rate == 48_000 {
            return Self::new(
                1.535_124_859_586_97,
                -2.691_696_189_406_38,
                1.198_392_810_852_85,
                -1.690_659_293_182_41,
                0.732_480_774_215_85,
            );
        }
        let fs = f64::from(sample_rate.max(8_000));
        let f0 = 1_681.974_450_955_533;
        let g = 3.999_843_853_973_347;
        let q = 0.707_175_236_955_419_6;
        let k = (PI * f0 / fs).tan();
        let vh = 10.0_f64.powf(g / 20.0);
        let vb = vh.powf(0.499_666_774_154_541_6);
        let a0 = 1.0 + k / q + k * k;
        let b0 = (vh + vb * k / q + k * k) / a0;
        let b1 = 2.0 * (k * k - vh) / a0;
        let b2 = (vh - vb * k / q + k * k) / a0;
        let a1 = 2.0 * (k * k - 1.0) / a0;
        let a2 = (1.0 - k / q + k * k) / a0;
        Self::new(b0, b1, b2, a1, a2)
    }

    /// Stage 2 RLB high-pass (~38 Hz) for `sample_rate`.
    fn k_weight_stage2(sample_rate: u32) -> Self {
        if sample_rate == 48_000 {
            return Self::new(1.0, -2.0, 1.0, -1.990_047_454_833_98, 0.990_072_250_366_21);
        }
        let fs = f64::from(sample_rate.max(8_000));
        let f0 = 38.135_470_876_024_44;
        let q = 0.500_327_037_323_877_3;
        let k = (PI * f0 / fs).tan();
        let a0 = 1.0 + k / q + k * k;
        let b0 = 1.0 / a0;
        let b1 = -2.0 / a0;
        let b2 = 1.0 / a0;
        let a1 = 2.0 * (k * k - 1.0) / a0;
        let a2 = (1.0 - k / q + k * k) / a0;
        Self::new(b0, b1, b2, a1, a2)
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// ITU-R BS.1770-4 / EBU R128 integrated & momentary loudness meter.
#[derive(Debug, Clone)]
pub struct EbuR128Meter {
    sample_rate: u32,
    channels: usize,
    filters: Vec<[Biquad; 2]>,
    step_samples: usize,
    step_accum: Vec<f64>,
    step_count: usize,
    ring_steps: [f64; 4],
    ring_idx: usize,
    ring_filled: usize,
    block_energies: Vec<f64>,
    momentary_max_lufs: f64,
    sample_peak: f64,
}

impl EbuR128Meter {
    /// Creates a new loudness meter for `sample_rate` Hz and `channels` audio channels.
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let sr = sample_rate.max(8_000);
        let ch = channels.max(1);
        let filters = (0..ch)
            .map(|_| [Biquad::k_weight_stage1(sr), Biquad::k_weight_stage2(sr)])
            .collect();
        let step_samples = (sr as usize / 10).max(1); // 100 ms step (400 ms = 4 steps)
        Self {
            sample_rate: sr,
            channels: ch,
            filters,
            step_samples,
            step_accum: vec![0.0; ch],
            step_count: 0,
            ring_steps: [0.0; 4],
            ring_idx: 0,
            ring_filled: 0,
            block_energies: Vec::new(),
            momentary_max_lufs: f64::NEG_INFINITY,
            sample_peak: 0.0,
        }
    }

    /// Resets filter states and accumulated loudness blocks.
    pub fn reset(&mut self) {
        for pair in &mut self.filters {
            pair[0].reset();
            pair[1].reset();
        }
        self.step_accum.fill(0.0);
        self.step_count = 0;
        self.ring_steps = [0.0; 4];
        self.ring_idx = 0;
        self.ring_filled = 0;
        self.block_energies.clear();
        self.momentary_max_lufs = f64::NEG_INFINITY;
        self.sample_peak = 0.0;
    }

    /// Feeds interleaved `f32` samples (`L0, R0, L1, R1, ...`) into the meter.
    pub fn push_interleaved_f32(&mut self, samples: &[f32]) {
        for frame in samples.chunks_exact(self.channels) {
            self.push_sample_frame(frame);
        }
    }

    /// Feeds stereo `[L, R]` sample pairs into the meter.
    pub fn push_stereo_f32(&mut self, samples: &[[f32; 2]]) {
        if self.channels == 2 {
            for frame in samples {
                self.push_sample_frame(frame);
            }
        } else {
            for &[l, r] in samples {
                let mono = [f32::midpoint(l, r)];
                self.push_sample_frame(&mono);
            }
        }
    }

    /// Feeds a decoded [`AudioFrame`] directly into the meter.
    pub fn push_frame(&mut self, af: &AudioFrame) {
        let ch = usize::from(af.channel_layout.channels()).min(self.channels);
        if ch == 0 || af.num_samples == 0 {
            return;
        }
        let bps = af.sample_format.bytes_per_sample();
        let mut frame_buf = vec![0.0_f32; self.channels];

        for s_idx in 0..af.num_samples {
            frame_buf.fill(0.0);
            for (c_idx, dst) in frame_buf.iter_mut().take(ch).enumerate() {
                let val = match af.sample_layout {
                    SampleLayout::Interleaved => af.buffer.plane(0).and_then(|p| {
                        let off = s_idx
                            .checked_mul(ch)?
                            .checked_add(c_idx)?
                            .checked_mul(bps)?;
                        read_sample_f32(p, off, af.sample_format)
                    }),
                    SampleLayout::Planar => af.buffer.plane(c_idx).and_then(|p| {
                        let off = s_idx.checked_mul(bps)?;
                        read_sample_f32(p, off, af.sample_format)
                    }),
                };
                *dst = val.unwrap_or(0.0);
            }
            self.push_sample_frame(&frame_buf);
        }
    }

    #[inline]
    fn push_sample_frame(&mut self, frame: &[f32]) {
        for (ch, &raw) in frame.iter().take(self.channels).enumerate() {
            let x = if raw.is_finite() { f64::from(raw) } else { 0.0 };
            let abs_x = x.abs();
            if abs_x > self.sample_peak {
                self.sample_peak = abs_x;
            }
            let s1 = self.filters[ch][0].process(x);
            let s2 = self.filters[ch][1].process(s1);
            self.step_accum[ch] += s2 * s2;
        }

        self.step_count += 1;
        if self.step_count >= self.step_samples {
            self.commit_step(self.step_count);
        }
    }

    fn commit_step(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let mut step_energy = 0.0_f64;
        #[allow(clippy::cast_precision_loss)]
        let denom = count as f64;
        for (ch, accum) in self.step_accum.iter_mut().enumerate() {
            let weight = channel_weight(self.channels, ch);
            step_energy += weight * (*accum / denom);
            *accum = 0.0;
        }
        self.step_count = 0;

        self.ring_steps[self.ring_idx] = step_energy;
        self.ring_idx = (self.ring_idx + 1) % 4;
        if self.ring_filled < 4 {
            self.ring_filled += 1;
        }

        if self.ring_filled == 4 {
            let block_z = 0.25 * self.ring_steps.iter().sum::<f64>();
            if block_z > 0.0 {
                let block_lufs = -0.691 + 10.0 * block_z.log10();
                if block_lufs > self.momentary_max_lufs {
                    self.momentary_max_lufs = block_lufs;
                }
            }
            self.block_energies.push(block_z);
        }
    }

    /// Finalizes and returns [`LoudnessStats`] using ITU-R BS.1770-4 absolute (-70 LKFS)
    /// and relative (-10 LU) gating.
    pub fn finalize(&mut self) -> LoudnessStats {
        // Flush partial trailing window if no full 400ms block was emitted yet (short clips).
        if self.block_energies.is_empty() && self.step_count > 0 {
            let mut partial = 0.0_f64;
            #[allow(clippy::cast_precision_loss)]
            let denom = self.step_count as f64;
            for (ch, &accum) in self.step_accum.iter().enumerate() {
                partial += channel_weight(self.channels, ch) * (accum / denom);
            }
            if partial > 0.0 {
                self.block_energies.push(partial);
                let lufs = -0.691 + 10.0 * partial.log10();
                if lufs > self.momentary_max_lufs {
                    self.momentary_max_lufs = lufs;
                }
            }
        }

        let sample_peak_dbfs = if self.sample_peak > 0.0 {
            20.0 * self.sample_peak.log10()
        } else {
            f64::NEG_INFINITY
        };

        // 1. Absolute gate: -70.0 LKFS => z >= 10^((-70 + 0.691)/10)
        let abs_thresh = 10.0_f64.powf((-70.0 + 0.691) / 10.0);
        let mut abs_sum = 0.0_f64;
        let mut abs_count = 0_usize;
        for &z in &self.block_energies {
            if z >= abs_thresh {
                abs_sum += z;
                abs_count += 1;
            }
        }

        if abs_count == 0 {
            return LoudnessStats {
                integrated_lufs: f64::NEG_INFINITY,
                momentary_max_lufs: self.momentary_max_lufs,
                sample_peak_dbfs,
            };
        }

        #[allow(clippy::cast_precision_loss)]
        let mean_abs = abs_sum / abs_count as f64;
        let gamma_r = (-0.691 + 10.0 * mean_abs.log10()) - 10.0;
        let rel_thresh = 10.0_f64.powf((gamma_r + 0.691) / 10.0);

        let mut rel_sum = 0.0_f64;
        let mut rel_count = 0_usize;
        for &z in &self.block_energies {
            if z >= rel_thresh {
                rel_sum += z;
                rel_count += 1;
            }
        }

        let integrated_lufs = if rel_count > 0 {
            #[allow(clippy::cast_precision_loss)]
            let mean_rel = rel_sum / rel_count as f64;
            -0.691 + 10.0 * mean_rel.log10()
        } else {
            f64::NEG_INFINITY
        };

        LoudnessStats {
            integrated_lufs,
            momentary_max_lufs: self.momentary_max_lufs,
            sample_peak_dbfs,
        }
    }

    /// Returns the configured sample rate in Hz.
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
}

fn channel_weight(total_channels: usize, ch_idx: usize) -> f64 {
    if total_channels >= 5 {
        match ch_idx {
            3 => 0.0,               // LFE excluded per BS.1770-4
            4 | 5 => 1.412_537_545, // Surround (+1.5 dB)
            _ => 1.0,
        }
    } else {
        1.0
    }
}

fn read_sample_f32(plane: &[u8], offset: usize, fmt: SampleFormat) -> Option<f32> {
    match fmt {
        SampleFormat::U8 => Some((f32::from(*plane.get(offset)?) - 128.0) / 128.0),
        SampleFormat::I16 => {
            let bytes: [u8; 2] = plane.get(offset..offset + 2)?.try_into().ok()?;
            Some(f32::from(i16::from_ne_bytes(bytes)) / 32768.0)
        }
        SampleFormat::I32 => {
            let bytes: [u8; 4] = plane.get(offset..offset + 4)?.try_into().ok()?;
            #[allow(clippy::cast_possible_truncation)]
            Some((f64::from(i32::from_ne_bytes(bytes)) / 2_147_483_648.0) as f32)
        }
        SampleFormat::F32 => {
            let bytes: [u8; 4] = plane.get(offset..offset + 4)?.try_into().ok()?;
            let v = f32::from_ne_bytes(bytes);
            Some(if v.is_finite() { v } else { 0.0 })
        }
        SampleFormat::F64 => {
            let bytes: [u8; 8] = plane.get(offset..offset + 8)?.try_into().ok()?;
            let v = f64::from_ne_bytes(bytes);
            #[allow(clippy::cast_possible_truncation)]
            Some(if v.is_finite() { v as f32 } else { 0.0 })
        }
    }
}

/// Smooth peak limiter with fast attack and exponential release to prevent hard clipping
/// when applying makeup or loudness normalization gain.
#[derive(Debug, Clone, Copy)]
pub struct SoftLimiter {
    ceiling: f32,
    release_coeff: f32,
    envelope: f32,
}

impl SoftLimiter {
    /// Creates a limiter with linear `ceiling` (e.g. `0.89125` for `-1.0 dBFS`) and `release_ms`.
    #[allow(clippy::cast_precision_loss)]
    pub fn new(sample_rate: u32, ceiling_dbfs: f32, release_ms: f32) -> Self {
        let ceiling = 10.0_f32.powf(ceiling_dbfs.min(0.0) / 20.0).clamp(0.01, 1.0);
        let sr = sample_rate.max(8_000) as f32;
        let rel_samples = (release_ms.max(1.0) * 0.001 * sr).max(1.0);
        let release_coeff = (-1.0 / rel_samples).exp();
        Self {
            ceiling,
            release_coeff,
            envelope: ceiling,
        }
    }

    /// Processes a stereo `[L, R]` sample pair in-place and returns the limited pair.
    #[inline]
    pub fn process_stereo(&mut self, l: f32, r: f32) -> [f32; 2] {
        let peak = l.abs().max(r.abs());
        if peak > self.envelope {
            self.envelope = peak;
        } else {
            self.envelope = (self.envelope * self.release_coeff).max(self.ceiling);
        }
        let gain = if self.envelope > self.ceiling {
            self.ceiling / self.envelope
        } else {
            1.0
        };
        [
            (l * gain).clamp(-self.ceiling, self.ceiling),
            (r * gain).clamp(-self.ceiling, self.ceiling),
        ]
    }
}

/// Feed-forward dynamics compressor for interleaved `f32` audio.
#[derive(Debug, Clone, Copy)]
pub struct AudioCompressor {
    threshold_db: f32,
    ratio: f32,
    makeup_gain: f32,
    attack_coeff: f32,
    release_coeff: f32,
    envelope_db: f32,
}

impl AudioCompressor {
    /// Creates a new dynamics compressor.
    #[allow(clippy::cast_precision_loss)]
    pub fn new(
        sample_rate: u32,
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
        makeup_db: f32,
    ) -> Self {
        let sr = sample_rate.max(8_000) as f32;
        let attack_coeff = (-1.0 / (attack_ms.max(0.1) * 0.001 * sr)).exp();
        let release_coeff = (-1.0 / (release_ms.max(1.0) * 0.001 * sr)).exp();
        Self {
            threshold_db,
            ratio: ratio.max(1.0),
            makeup_gain: 10.0_f32.powf(makeup_db / 20.0),
            attack_coeff,
            release_coeff,
            envelope_db: -96.0,
        }
    }

    /// Processes an interleaved `f32` buffer in-place.
    pub fn process_interleaved_f32(&mut self, samples: &mut [f32], channels: usize) {
        if channels == 0 {
            return;
        }
        for frame in samples.chunks_exact_mut(channels) {
            let mut peak = 0.0_f32;
            for &s in frame.iter() {
                peak = peak.max(s.abs());
            }
            let level_db = if peak > 1e-6 {
                20.0 * peak.log10()
            } else {
                -96.0
            };
            let coeff = if level_db > self.envelope_db {
                self.attack_coeff
            } else {
                self.release_coeff
            };
            self.envelope_db = coeff * self.envelope_db + (1.0 - coeff) * level_db;

            let gr_db = if self.envelope_db > self.threshold_db {
                (self.threshold_db - self.envelope_db) * (1.0 - 1.0 / self.ratio)
            } else {
                0.0
            };
            let gain = 10.0_f32.powf(gr_db / 20.0) * self.makeup_gain;
            for s in frame.iter_mut() {
                *s = (*s * gain).clamp(-1.0, 1.0);
            }
        }
    }
}

/// Applies a smooth linear fade-in (`fade_in_samples`) and fade-out (`fade_out_samples`)
/// to an interleaved `f32` buffer.
#[allow(clippy::cast_precision_loss)]
pub fn apply_fade_interleaved_f32(
    samples: &mut [f32],
    channels: usize,
    fade_in_samples: usize,
    fade_out_samples: usize,
) {
    if channels == 0 || samples.is_empty() {
        return;
    }
    let total_frames = samples.len() / channels;
    for (idx, frame) in samples.chunks_exact_mut(channels).enumerate() {
        let mut factor = 1.0_f32;
        if fade_in_samples > 0 && idx < fade_in_samples {
            factor *= idx as f32 / fade_in_samples as f32;
        }
        if fade_out_samples > 0 {
            let rem = total_frames.saturating_sub(idx + 1);
            if rem < fade_out_samples {
                factor *= rem as f32 / fade_out_samples as f32;
            }
        }
        if factor < 1.0 {
            for s in frame.iter_mut() {
                *s *= factor;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI as F32_PI;

    use super::*;

    #[test]
    fn ebu_r128_meter_measures_1khz_sine_near_expected_lufs() {
        // A 1 kHz stereo sine at -20 dBFS peak (amp = 0.1) has RMS = -23.01 dBFS
        // and K-weighting gain at 1 kHz is ~+0.6 dB, so integrated LUFS is ~-22.4 LUFS.
        let sr = 48_000_u32;
        let mut meter = EbuR128Meter::new(sr, 2);
        let mut buf = Vec::with_capacity(sr as usize * 2);
        for i in 0..sr as usize {
            #[allow(clippy::cast_precision_loss)]
            let s = (2.0 * F32_PI * 1000.0 * (i as f32) / sr as f32).sin() * 0.1;
            buf.push(s);
            buf.push(s);
        }
        meter.push_interleaved_f32(&buf);
        let stats = meter.finalize();
        assert!(
            (stats.integrated_lufs - (-20.0)).abs() < 4.0,
            "expected ~ -20..-23 LUFS, got {}",
            stats.integrated_lufs
        );
        assert!(
            (stats.sample_peak_dbfs - (-20.0)).abs() < 0.1,
            "expected -20 dBFS peak, got {}",
            stats.sample_peak_dbfs
        );

        let gain = stats.linear_gain_for_target(-14.0, 24.0);
        assert!(gain > 1.5 && gain < 3.0, "unexpected target gain: {gain}");
    }

    #[test]
    fn soft_limiter_and_compressor_bound_peaks() {
        let mut limiter = SoftLimiter::new(48_000, -1.0, 50.0);
        let ceiling = 10.0_f32.powf(-1.0 / 20.0);
        for _ in 0..1000 {
            let [l, r] = limiter.process_stereo(2.5, -2.5);
            assert!(l.abs() <= ceiling + 1e-5);
            assert!(r.abs() <= ceiling + 1e-5);
        }

        let mut comp = AudioCompressor::new(48_000, -12.0, 4.0, 2.0, 50.0, 0.0);
        let mut audio = vec![0.9_f32; 4800 * 2];
        comp.process_interleaved_f32(&mut audio, 2);
        assert!(
            audio[4000] < 0.55,
            "expected compression attenuation, got {}",
            audio[4000]
        );
    }

    #[test]
    fn apply_fade_ramps_start_and_end_smoothly() {
        let mut buf = vec![1.0_f32; 200];
        apply_fade_interleaved_f32(&mut buf, 2, 10, 10);
        assert_eq!(buf[0], 0.0);
        assert_eq!(buf[198], 0.0);
        assert!((buf[100] - 1.0).abs() < 1e-6);
    }
}

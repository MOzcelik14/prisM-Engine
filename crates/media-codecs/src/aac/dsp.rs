//! AAC-LC signal processing pipeline: inverse quantization, PNS, stereo tools,
//! TNS filtering, `N/4`-point radix-2 FFT IMDCT, and window overlap-add.
#![allow(clippy::cast_precision_loss)]

use std::f64::consts::PI;

use crate::aac::bitstream::{
    INTENSITY_HCB, INTENSITY_HCB2, IndividualChannelStream, MsMask, NOISE_HCB, WindowSequence,
    ZERO_HCB,
};
use crate::aac::tables::{
    SWB_OFFSET_LONG_1024, SWB_OFFSET_SHORT_128, TNS_MAX_BANDS_128, TNS_MAX_BANDS_1024,
    generate_kbd_window, generate_sine_window,
};

/// Scale converting ISO/IEC 14496-3 16-bit integer-domain PCM to `[-1.0, 1.0]`.
const PCM_NORM_SCALE: f64 = 1.0 / 32_768.0;

/// Per-channel synthesis state (overlap-add buffer, window shape history, PNS seed).
#[derive(Debug, Clone)]
pub struct ChannelState {
    overlap: [f64; 1024],
    prev_window_shape: bool,
    rng_state: u32,
}

impl Default for ChannelState {
    fn default() -> Self {
        Self::new(0x1357_9BDF)
    }
}

impl ChannelState {
    /// Creates fresh channel state with a deterministic PNS seed.
    pub fn new(seed: u32) -> Self {
        Self {
            overlap: [0.0; 1024],
            prev_window_shape: false,
            rng_state: seed,
        }
    }

    /// Resets overlap-add buffer and window shape history.
    pub fn reset(&mut self) {
        self.overlap.fill(0.0);
        self.prev_window_shape = false;
    }

    fn next_noise(&mut self) -> f64 {
        self.rng_state = self
            .rng_state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let signed = i32::from_ne_bytes(self.rng_state.to_ne_bytes());
        f64::from(signed)
    }
}

/// Precomputed MDCT windows (`Sine` and `KBD` for `2048` and `256`).
#[derive(Debug, Clone)]
pub struct FilterbankWindows {
    sine_long: Vec<f32>,
    kbd_long: Vec<f32>,
    sine_short: Vec<f32>,
    kbd_short: Vec<f32>,
}

impl Default for FilterbankWindows {
    fn default() -> Self {
        Self::new()
    }
}

impl FilterbankWindows {
    /// Builds all four AAC-LC window shapes.
    pub fn new() -> Self {
        Self {
            sine_long: generate_sine_window(2048),
            kbd_long: generate_kbd_window(2048, 4.0),
            sine_short: generate_sine_window(256),
            kbd_short: generate_kbd_window(256, 6.0),
        }
    }

    fn long(&self, shape_kbd: bool) -> &[f32] {
        if shape_kbd {
            &self.kbd_long
        } else {
            &self.sine_long
        }
    }

    fn short(&self, shape_kbd: bool) -> &[f32] {
        if shape_kbd {
            &self.kbd_short
        } else {
            &self.sine_short
        }
    }
}

/// Decodes and reconstructs one mono channel (`ID_SCE` / `ID_LFE`) into 1024 float PCM samples.
pub fn decode_single_channel(
    ics: &IndividualChannelStream,
    sfi: u8,
    state: &mut ChannelState,
    windows: &FilterbankWindows,
    out: &mut [f32; 1024],
) {
    let mut spec = [0.0_f64; 1024];
    dequantize_and_pns(ics, sfi, state, &mut spec);
    apply_tns(ics, sfi, &mut spec);
    filterbank_synth(
        &spec,
        ics.info.window_sequence,
        ics.info.window_shape,
        state,
        windows,
        out,
    );
}

/// Decodes and reconstructs one stereo pair (`ID_CPE`) into 1024 left + 1024 right samples.
#[allow(clippy::too_many_arguments)]
pub fn decode_channel_pair(
    ms_mask: &MsMask,
    left: &IndividualChannelStream,
    right: &IndividualChannelStream,
    sfi: u8,
    left_state: &mut ChannelState,
    right_state: &mut ChannelState,
    windows: &FilterbankWindows,
    out_left: &mut [f32; 1024],
    out_right: &mut [f32; 1024],
) {
    let mut spec_l = [0.0_f64; 1024];
    let mut spec_r = [0.0_f64; 1024];
    dequantize_and_pns(left, sfi, left_state, &mut spec_l);
    dequantize_and_pns(right, sfi, right_state, &mut spec_r);

    apply_stereo_tools(ms_mask, left, right, sfi, &mut spec_l, &mut spec_r);

    apply_tns(left, sfi, &mut spec_l);
    apply_tns(right, sfi, &mut spec_r);

    filterbank_synth(
        &spec_l,
        left.info.window_sequence,
        left.info.window_shape,
        left_state,
        windows,
        out_left,
    );
    filterbank_synth(
        &spec_r,
        right.info.window_sequence,
        right.info.window_shape,
        right_state,
        windows,
        out_right,
    );
}

fn swb_table(is_short: bool, sfi: u8) -> &'static [u16] {
    if is_short {
        SWB_OFFSET_SHORT_128[usize::from(sfi)]
    } else {
        SWB_OFFSET_LONG_1024[usize::from(sfi)]
    }
}

fn dequantize_and_pns(
    ics: &IndividualChannelStream,
    sfi: u8,
    state: &mut ChannelState,
    out: &mut [f64; 1024],
) {
    let is_short = ics.info.window_sequence.is_short();
    let swb = swb_table(is_short, sfi);
    let win_len = if is_short { 128 } else { 1024 };
    let mut w_start = 0_usize;

    let num_groups = ics.info.num_window_groups.min(ics.sfb_cb.len());
    for g in 0..num_groups {
        let group_len = ics.info.window_group_length[g];
        let max_sfb = ics
            .info
            .max_sfb
            .min(swb.len().saturating_sub(1))
            .min(ics.sfb_cb[g].len())
            .min(ics.scale_factors[g].len());
        for sfb in 0..max_sfb {
            let cb = ics.sfb_cb[g][sfb];
            let start = usize::from(swb[sfb]).min(win_len);
            let end = usize::from(swb[sfb + 1]).min(win_len);
            if start >= end {
                continue;
            }
            if cb == ZERO_HCB || cb == INTENSITY_HCB || cb == INTENSITY_HCB2 {
                continue;
            }
            if cb == NOISE_HCB {
                let target =
                    2.0_f64.powf(0.25 * f64::from(ics.scale_factors[g][sfb])) * PCM_NORM_SCALE;
                for w in 0..group_len {
                    let base = (w_start + w) * 128;
                    let mut energy = 0.0_f64;
                    for k in start..end {
                        let n = state.next_noise();
                        out[base + k] = n;
                        energy += n * n;
                    }
                    let scale = if energy > 0.0 {
                        target / energy.sqrt()
                    } else {
                        0.0
                    };
                    for k in start..end {
                        out[base + k] *= scale;
                    }
                }
            } else {
                let gain = 2.0_f64.powf(0.25 * f64::from(ics.scale_factors[g][sfb] - 100))
                    * PCM_NORM_SCALE;
                for w in 0..group_len {
                    let base = (w_start + w) * 128;
                    for k in start..end {
                        let q = ics.spec[base + k];
                        if q != 0 {
                            let mag = f64::from(q.unsigned_abs()).powf(4.0 / 3.0);
                            out[base + k] = if q < 0 { -mag * gain } else { mag * gain };
                        }
                    }
                }
            }
        }
        w_start += group_len;
    }
}

fn apply_stereo_tools(
    ms_mask: &MsMask,
    left: &IndividualChannelStream,
    right: &IndividualChannelStream,
    sfi: u8,
    spec_l: &mut [f64; 1024],
    spec_r: &mut [f64; 1024],
) {
    // M/S and Intensity Stereo operate on shared grouping/window layout.
    let is_short = right.info.window_sequence.is_short();
    let swb = swb_table(is_short, sfi);
    let win_len = if is_short { 128 } else { 1024 };
    let mut w_start = 0_usize;

    let num_groups = right
        .info
        .num_window_groups
        .min(left.info.num_window_groups)
        .min(left.sfb_cb.len())
        .min(right.sfb_cb.len())
        .min(ms_mask.used.len());
    for g in 0..num_groups {
        let group_len = right.info.window_group_length[g];
        let max_sfb = left
            .info
            .max_sfb
            .max(right.info.max_sfb)
            .min(swb.len().saturating_sub(1))
            .min(left.sfb_cb[g].len())
            .min(right.sfb_cb[g].len())
            .min(right.scale_factors[g].len())
            .min(ms_mask.used[g].len());
        for sfb in 0..max_sfb {
            let l_cb = left.sfb_cb[g][sfb];
            let r_cb = right.sfb_cb[g][sfb];
            let ms_used = match ms_mask.mode {
                2 => true,
                1 => ms_mask.used[g][sfb],
                _ => false,
            };
            let start = usize::from(swb[sfb]).min(win_len);
            let end = usize::from(swb[sfb + 1]).min(win_len);
            if start >= end {
                continue;
            }

            if r_cb == INTENSITY_HCB || r_cb == INTENSITY_HCB2 {
                let dir = if r_cb == INTENSITY_HCB { 1.0 } else { -1.0 };
                let invert = if ms_mask.mode == 1 && ms_used {
                    -1.0
                } else {
                    1.0
                };
                let scale =
                    dir * invert * 0.5_f64.powf(0.25 * f64::from(right.scale_factors[g][sfb]));
                for w in 0..group_len {
                    let base = (w_start + w) * 128;
                    for k in start..end {
                        spec_r[base + k] = spec_l[base + k] * scale;
                    }
                }
            } else if ms_used && l_cb < NOISE_HCB && r_cb < NOISE_HCB {
                for w in 0..group_len {
                    let base = (w_start + w) * 128;
                    for k in start..end {
                        let m = spec_l[base + k];
                        let s = spec_r[base + k];
                        spec_l[base + k] = m + s;
                        spec_r[base + k] = m - s;
                    }
                }
            }
        }
        w_start += group_len;
    }
}

fn apply_tns(ics: &IndividualChannelStream, sfi: u8, spec: &mut [f64; 1024]) {
    if ics.tns.is_empty() {
        return;
    }
    let is_short = ics.info.window_sequence.is_short();
    let swb = swb_table(is_short, sfi);
    let max_bands = if is_short {
        TNS_MAX_BANDS_128[usize::from(sfi)]
    } else {
        TNS_MAX_BANDS_1024[usize::from(sfi)]
    };

    for (w, tns_win) in ics.tns.iter().enumerate() {
        let base = w * 128;
        let mut bottom = ics.info.max_sfb.min(max_bands).min(swb.len() - 1);
        for filter in &tns_win.filters {
            let top = bottom;
            bottom = top.saturating_sub(filter.length);
            if filter.order == 0 || bottom >= top {
                continue;
            }
            let start = usize::from(swb[bottom]);
            let end = usize::from(swb[top]);
            if start >= end {
                continue;
            }
            let ar = reflection_to_lpc(&filter.coef[..filter.order]);
            let win_slice = &mut spec[base..base + 128 * (if is_short { 1 } else { 8 })];
            tns_ar_filter(win_slice, start, end, &ar[..filter.order], filter.direction);
        }
    }
}

fn reflection_to_lpc(k: &[f64]) -> [f64; 20] {
    let mut a = [0.0_f64; 20];
    let mut b = [0.0_f64; 20];
    for (m_idx, &km) in k.iter().enumerate() {
        let m = m_idx + 1;
        b[m - 1] = km;
        for i in 0..(m - 1) {
            b[i] = a[i] + km * a[(m - 2) - i];
        }
        a[..m].copy_from_slice(&b[..m]);
    }
    a
}

fn tns_ar_filter(spec: &mut [f64], start: usize, end: usize, lpc: &[f64], direction: bool) {
    let order = lpc.len();
    let mut state = [0.0_f64; 20];
    let count = end - start;
    for step in 0..count {
        let idx = if direction {
            end - 1 - step
        } else {
            start + step
        };
        let mut y = spec[idx];
        for (i, &c) in lpc.iter().enumerate().take(order) {
            y -= c * state[i];
        }
        spec[idx] = y;
        for i in (1..order).rev() {
            state[i] = state[i - 1];
        }
        if order > 0 {
            state[0] = y;
        }
    }
}

/// Computes ISO/IEC 14496-3 §4.6.11.3 IMDCT for `M = spec.len()` (`1024` or `128`),
/// producing `N = 2 * M` (`2048` or `256`) time-domain samples via an `N/4`-point radix-2 FFT.
pub fn imdct_fast(spec: &[f64], out: &mut [f64]) {
    let half_len = spec.len();
    let full_len = 2 * half_len;
    let quad_len = full_len / 4;
    debug_assert_eq!(out.len(), full_len);
    debug_assert!(quad_len.is_power_of_two());

    let sign_flip = if quad_len % 2 == 0 { 1.0 } else { -1.0 };
    let two_pi_over_n = (2.0 * PI) / (full_len as f64);
    let n0_shift = (quad_len as f64) + 0.5;

    let mut re = vec![0.0_f64; quad_len];
    let mut im = vec![0.0_f64; quad_len];
    for k in 0..quad_len {
        let ang = -two_pi_over_n * n0_shift * (2.0 * (k as f64) + 0.5);
        let (sin_v, cos_v) = ang.sin_cos();
        let even_val = spec[2 * k];
        let odd_val = sign_flip * spec[half_len - 1 - 2 * k];
        re[k] = even_val * cos_v - odd_val * sin_v;
        im[k] = even_val * sin_v + odd_val * cos_v;
    }

    fft_radix2(&mut re, &mut im);

    let scale = 2.0 / (full_len as f64);
    for r in 0..quad_len {
        let ang = -two_pi_over_n * (r as f64);
        let (sin_v, cos_v) = ang.sin_cos();
        let val_re = (re[r] * cos_v - im[r] * sin_v) * scale;
        let val_im = (re[r] * sin_v + im[r] * cos_v) * scale;
        out[2 * r] = val_re;
        out[2 * quad_len - 1 - 2 * r] = -val_re;
        out[2 * quad_len + 2 * r] = val_im;
        out[full_len - 1 - 2 * r] = val_im;
    }
}

/// Computes ISO/IEC 14496-3 forward MDCT for `N = samples.len()` (`2048` or `256`)
/// windowed time-domain samples, producing `M = N / 2` (`1024` or `128`) spectral coefficients.
#[allow(clippy::cast_precision_loss)]
pub fn mdct_fast(samples: &[f64], out: &mut [f64]) {
    let full_len = samples.len();
    let half_len = full_len / 2;
    let quad_len = full_len / 4;
    debug_assert_eq!(out.len(), half_len);
    debug_assert!(quad_len.is_power_of_two());

    let sign_flip = if quad_len % 2 == 0 { 1.0 } else { -1.0 };
    let two_pi_over_n = (2.0 * PI) / (full_len as f64);
    let n0_shift = (quad_len as f64) + 0.5;

    let mut re = vec![0.0_f64; quad_len];
    let mut im = vec![0.0_f64; quad_len];
    for r in 0..quad_len {
        let y_re = samples[2 * r] - samples[2 * quad_len - 1 - 2 * r];
        let y_im = samples[2 * quad_len + 2 * r] + samples[full_len - 1 - 2 * r];
        let ang = -two_pi_over_n * (r as f64);
        let (sin_v, cos_v) = ang.sin_cos();
        // Transpose of (re*cos - im*sin, re*sin + im*cos) -> conjugate rotation, then conjugate for IFFT
        re[r] = y_re * cos_v + y_im * sin_v;
        im[r] = -(-y_re * sin_v + y_im * cos_v);
    }

    fft_radix2(&mut re, &mut im);

    for k in 0..quad_len {
        let ang = -two_pi_over_n * n0_shift * (2.0 * (k as f64) + 0.5);
        let (sin_v, cos_v) = ang.sin_cos();
        let fft_re = re[k];
        let fft_im = -im[k];
        let even_val = fft_re * cos_v + fft_im * sin_v;
        let odd_val = sign_flip * (-fft_re * sin_v + fft_im * cos_v);
        out[2 * k] = 2.0 * even_val;
        out[half_len - 1 - 2 * k] = 2.0 * odd_val;
    }
}

fn fft_radix2(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0_usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2_usize;
    while len <= n {
        let half = len / 2;
        let ang_step = -(2.0 * PI) / (len as f64);
        let (step_sin, step_cos) = ang_step.sin_cos();
        for i in (0..n).step_by(len) {
            let mut tw_cos = 1.0_f64;
            let mut tw_sin = 0.0_f64;
            for k in i..(i + half) {
                let tr = re[k + half] * tw_cos - im[k + half] * tw_sin;
                let ti = re[k + half] * tw_sin + im[k + half] * tw_cos;
                re[k + half] = re[k] - tr;
                im[k + half] = im[k] - ti;
                re[k] += tr;
                im[k] += ti;
                let next_cos = tw_cos * step_cos - tw_sin * step_sin;
                let next_sin = tw_cos * step_sin + tw_sin * step_cos;
                tw_cos = next_cos;
                tw_sin = next_sin;
            }
        }
        len <<= 1;
    }
}

fn filterbank_synth(
    spec: &[f64; 1024],
    seq: WindowSequence,
    cur_shape: bool,
    state: &mut ChannelState,
    windows: &FilterbankWindows,
    out: &mut [f32; 1024],
) {
    let prev_shape = state.prev_window_shape;
    let mut work = [0.0_f64; 2048];

    if seq == WindowSequence::EightShort {
        let prev_short = windows.short(prev_shape);
        let cur_short = windows.short(cur_shape);
        let mut short_td = [0.0_f64; 256];
        for w in 0..8 {
            imdct_fast(&spec[w * 128..(w + 1) * 128], &mut short_td);
            let dst = 448 + w * 128;
            let left_win = if w == 0 { prev_short } else { cur_short };
            for i in 0..128 {
                work[dst + i] += short_td[i] * f64::from(left_win[i]);
                work[dst + 128 + i] += short_td[128 + i] * f64::from(cur_short[128 + i]);
            }
        }
    } else {
        imdct_fast(spec, &mut work);
        let prev_long = windows.long(prev_shape);
        let cur_long = windows.long(cur_shape);
        let prev_short = windows.short(prev_shape);
        let cur_short = windows.short(cur_shape);

        match seq {
            WindowSequence::OnlyLong => {
                for i in 0..1024 {
                    work[i] *= f64::from(prev_long[i]);
                    work[1024 + i] *= f64::from(cur_long[1024 + i]);
                }
            }
            WindowSequence::LongStart => {
                for i in 0..1024 {
                    work[i] *= f64::from(prev_long[i]);
                }
                // 1024..1472: flat 1.0; 1472..1600: short right slope; 1600..2048: 0.0
                for i in 0..128 {
                    work[1472 + i] *= f64::from(cur_short[128 + i]);
                }
                work[1600..2048].fill(0.0);
            }
            WindowSequence::LongStop => {
                // 0..448: 0.0; 448..576: short left slope; 576..1024: flat 1.0
                work[0..448].fill(0.0);
                for i in 0..128 {
                    work[448 + i] *= f64::from(prev_short[i]);
                }
                for i in 0..1024 {
                    work[1024 + i] *= f64::from(cur_long[1024 + i]);
                }
            }
            WindowSequence::EightShort => unreachable!(),
        }
    }

    for i in 0..1024 {
        let sample = (state.overlap[i] + work[i]).clamp(-1.0, 1.0);
        #[allow(clippy::cast_possible_truncation)]
        {
            out[i] = sample as f32;
        }
    }
    state.overlap.copy_from_slice(&work[1024..2048]);
    state.prev_window_shape = cur_shape;
}

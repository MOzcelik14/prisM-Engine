//! Pure-Rust 2D translation video stabilization (deshake) for RGBA8 frames.
//!
//! Estimates frame-to-frame global translation on a downsampled luma image
//! using bounded SAD block matching, smooths the cumulative camera trajectory
//! with an exponential moving average scaled by `strength`, and applies a
//! border-clamped bilinear warp with a slight auto-zoom to avoid black edges.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use media_core::{MediaError, Result};

use crate::format::PixelFormat;
use crate::frame::VideoFrame;

const ANALYSIS_WIDTH: usize = 160;
const ANALYSIS_MIN_HEIGHT: usize = 24;
const ANALYSIS_MAX_HEIGHT: usize = 160;

/// Stateful online 2D translation video stabilizer.
#[derive(Debug, Clone)]
pub struct VideoStabilizer {
    strength: f32,
    alpha: f32,
    max_shift_ratio: f32,
    analysis_w: usize,
    analysis_h: usize,
    prev_luma: Vec<u8>,
    curr_luma: Vec<u8>,
    cum_x: f32,
    cum_y: f32,
    smooth_x: f32,
    smooth_y: f32,
    has_prev: bool,
}

impl VideoStabilizer {
    /// Creates a new stabilizer with `strength` clamped to `0.0..=1.0`.
    ///
    /// - `0.0` disables warping (pass-through).
    /// - `1.0` applies strong trajectory smoothing and a wider search radius.
    #[must_use]
    pub fn new(strength: f32) -> Self {
        let s = if strength.is_finite() {
            strength.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // Higher strength -> slower EMA tracking of the camera path (stronger stabilization).
        let alpha = (0.35 - 0.27 * s).clamp(0.05, 0.4);
        // Maximum allowed shift as a fraction of frame width/height.
        let max_shift_ratio = 0.015 + 0.045 * s;
        Self {
            strength: s,
            alpha,
            max_shift_ratio,
            analysis_w: 0,
            analysis_h: 0,
            prev_luma: Vec::new(),
            curr_luma: Vec::new(),
            cum_x: 0.0,
            cum_y: 0.0,
            smooth_x: 0.0,
            smooth_y: 0.0,
            has_prev: false,
        }
    }

    /// Returns the clamped stabilization strength in `0.0..=1.0`.
    #[must_use]
    pub const fn strength(&self) -> f32 {
        self.strength
    }

    /// Clears motion history so the next frame starts a fresh trajectory.
    pub fn reset(&mut self) {
        self.cum_x = 0.0;
        self.cum_y = 0.0;
        self.smooth_x = 0.0;
        self.smooth_y = 0.0;
        self.has_prev = false;
    }

    /// Returns the current correction offset `(dx, dy)` applied by the last call.
    #[must_use]
    pub const fn current_offset(&self) -> (f32, f32) {
        (self.smooth_x - self.cum_x, self.smooth_y - self.cum_y)
    }

    /// Stabilizes an `Rgba8` [`VideoFrame`] and returns the warped output frame.
    ///
    /// # Errors
    /// Returns [`MediaError::UnsupportedFormat`] if `frame` is not `Rgba8`, or
    /// [`MediaError::InvalidData`] if dimensions/plane layout are invalid.
    pub fn stabilize_rgba8(&mut self, frame: &VideoFrame) -> Result<VideoFrame> {
        if frame.format != PixelFormat::Rgba8 {
            return Err(MediaError::UnsupportedFormat(format!(
                "VideoStabilizer expects Rgba8, got {:?}",
                frame.format
            )));
        }
        let plane = frame.buffer.plane(0).ok_or_else(|| {
            MediaError::InvalidData("missing Rgba8 plane 0 in VideoFrame".to_string())
        })?;
        let width = frame.width;
        let height = frame.height;
        let row_bytes = (width as usize)
            .checked_mul(4)
            .ok_or_else(|| MediaError::InvalidData("frame width overflow".to_string()))?;
        let total_bytes = row_bytes
            .checked_mul(height as usize)
            .ok_or_else(|| MediaError::InvalidData("frame size overflow".to_string()))?;

        // Pack tightly if source stride differs from width * 4.
        let src_packed: Vec<u8>;
        let src_slice = if plane.stride() == row_bytes && plane.data().len() >= total_bytes {
            &plane.data()[..total_bytes]
        } else {
            let mut buf = Vec::new();
            buf.try_reserve_exact(total_bytes)
                .map_err(|_| MediaError::InvalidData("stabilizer source buffer OOM".into()))?;
            for y in 0..height as usize {
                let start = y
                    .checked_mul(plane.stride())
                    .ok_or_else(|| MediaError::InvalidData("stride overflow".to_string()))?;
                let end = start
                    .checked_add(row_bytes)
                    .ok_or_else(|| MediaError::InvalidData("row end overflow".to_string()))?;
                if end > plane.data().len() {
                    return Err(MediaError::InvalidData(
                        "Rgba8 plane data shorter than expected".to_string(),
                    ));
                }
                buf.extend_from_slice(&plane.data()[start..end]);
            }
            src_packed = buf;
            &src_packed
        };

        let mut out_frame = VideoFrame::allocate(width, height, PixelFormat::Rgba8, frame.info)?;
        let out_plane = out_frame
            .buffer
            .planes_mut()
            .get_mut(0)
            .ok_or_else(|| MediaError::InvalidData("missing allocated Rgba8 plane 0".into()))?;
        self.stabilize_rgba8_slice(
            src_slice,
            width,
            height,
            &mut out_plane.data_mut()[..total_bytes],
        )?;
        out_frame.color_space = frame.color_space;
        out_frame.color_range = frame.color_range;
        Ok(out_frame)
    }

    /// Stabilizes a tightly packed RGBA8 buffer of size `width * height * 4`.
    ///
    /// # Errors
    /// Returns [`MediaError::InvalidData`] if dimensions are zero or buffer lengths
    /// do not match `width * height * 4`.
    pub fn stabilize_rgba8_slice(
        &mut self,
        src: &[u8],
        width: u32,
        height: u32,
        dst: &mut [u8],
    ) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(MediaError::InvalidData(
                "frame dimensions must be non-zero".to_string(),
            ));
        }
        let w = width as usize;
        let h = height as usize;
        let expected = w
            .checked_mul(h)
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| MediaError::InvalidData("frame byte count overflow".to_string()))?;
        if src.len() < expected || dst.len() < expected {
            return Err(MediaError::InvalidData(format!(
                "buffer too small for {width}x{height} RGBA8: need {expected} bytes"
            )));
        }

        if self.strength <= 1e-4 || w < 8 || h < 8 {
            dst[..expected].copy_from_slice(&src[..expected]);
            return Ok(());
        }

        // Compute analysis resolution preserving aspect ratio.
        let aw = w.clamp(16, ANALYSIS_WIDTH);
        let ah =
            ((h * aw) / w.max(1)).clamp(ANALYSIS_MIN_HEIGHT.min(h), ANALYSIS_MAX_HEIGHT.min(h));
        let a_len = aw
            .checked_mul(ah)
            .ok_or_else(|| MediaError::InvalidData("analysis buffer overflow".to_string()))?;

        if self.analysis_w != aw || self.analysis_h != ah {
            self.analysis_w = aw;
            self.analysis_h = ah;
            self.prev_luma.resize(a_len, 0);
            self.curr_luma.resize(a_len, 0);
            self.reset();
        }

        downsample_luma_rgba8(src, w, h, &mut self.curr_luma, aw, ah);

        if !self.has_prev {
            std::mem::swap(&mut self.prev_luma, &mut self.curr_luma);
            self.has_prev = true;
            dst[..expected].copy_from_slice(&src[..expected]);
            return Ok(());
        }

        let search_x = ((aw as f32 * self.max_shift_ratio).round() as i32).clamp(2, 16);
        let search_y = ((ah as f32 * self.max_shift_ratio).round() as i32).clamp(2, 16);

        let (motion_x, motion_y) =
            estimate_translation_sad(&self.prev_luma, &self.curr_luma, aw, ah, search_x, search_y);

        // Scale estimated motion from analysis space back to full frame coordinates.
        let scale_x = w as f32 / aw as f32;
        let scale_y = h as f32 / ah as f32;
        let dx = motion_x as f32 * scale_x;
        let dy = motion_y as f32 * scale_y;

        self.cum_x += dx;
        self.cum_y += dy;

        self.smooth_x += self.alpha * (self.cum_x - self.smooth_x);
        self.smooth_y += self.alpha * (self.cum_y - self.smooth_y);

        let max_corr_x = w as f32 * self.max_shift_ratio;
        let max_corr_y = h as f32 * self.max_shift_ratio;

        // Keep cumulative drift bounded inside the max correction window so a long pan
        // never gets permanently stuck against the clamp.
        let mut corr_x = (self.smooth_x - self.cum_x).clamp(-max_corr_x, max_corr_x);
        let mut corr_y = (self.smooth_y - self.cum_y).clamp(-max_corr_y, max_corr_y);
        if !corr_x.is_finite() {
            corr_x = 0.0;
        }
        if !corr_y.is_finite() {
            corr_y = 0.0;
        }

        // Mild auto-zoom so shifted frames fill the viewport without exposed borders.
        let zoom = 1.0 + (self.max_shift_ratio * 1.1).min(0.08);
        warp_rgba8_bilinear(src, w, h, dst, corr_x, corr_y, zoom);

        std::mem::swap(&mut self.prev_luma, &mut self.curr_luma);
        Ok(())
    }
}

#[allow(clippy::many_single_char_names)]
fn downsample_luma_rgba8(src: &[u8], w: usize, h: usize, dst: &mut [u8], aw: usize, ah: usize) {
    for ay in 0..ah {
        let sy = (ay * h) / ah;
        let row_base = sy * w * 4;
        let dst_row = ay * aw;
        for ax in 0..aw {
            let sx = (ax * w) / aw;
            let idx = row_base + sx * 4;
            let r = u16::from(src[idx]);
            let g = u16::from(src[idx + 1]);
            let b = u16::from(src[idx + 2]);
            // Fast BT.601 integer approximation: (77R + 150G + 29B) >> 8
            dst[dst_row + ax] = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        }
    }
}

#[allow(clippy::similar_names)]
fn estimate_translation_sad(
    prev: &[u8],
    curr: &[u8],
    w: usize,
    h: usize,
    search_x: i32,
    search_y: i32,
) -> (i32, i32) {
    let margin_x = search_x.max(0) as usize;
    let margin_y = search_y.max(0) as usize;
    if w <= margin_x * 2 + 2 || h <= margin_y * 2 + 2 {
        return (0, 0);
    }

    let x_start = margin_x;
    let x_end = w - margin_x;
    let y_start = margin_y;
    let y_end = h - margin_y;

    // Step by 2 pixels for fast estimation while preserving global motion accuracy.
    let mut best_dx = 0i32;
    let mut best_dy = 0i32;
    let mut best_sad = u64::MAX;

    // Coarse search (step 2)
    let mut dy = -search_y;
    while dy <= search_y {
        let mut dx = -search_x;
        while dx <= search_x {
            let sad = compute_sad(prev, curr, w, x_start, x_end, y_start, y_end, dx, dy, 2);
            if sad < best_sad {
                best_sad = sad;
                best_dx = dx;
                best_dy = dy;
            }
            dx += 2;
        }
        dy += 2;
    }

    // Fine 1-pixel refinement around coarse minimum
    let base_dx = best_dx;
    let base_dy = best_dy;
    for dy_off in -1..=1 {
        let cand_dy = (base_dy + dy_off).clamp(-search_y, search_y);
        for dx_off in -1..=1 {
            let cand_dx = (base_dx + dx_off).clamp(-search_x, search_x);
            let sad = compute_sad(
                prev, curr, w, x_start, x_end, y_start, y_end, cand_dx, cand_dy, 1,
            );
            if sad < best_sad {
                best_sad = sad;
                best_dx = cand_dx;
                best_dy = cand_dy;
            }
        }
    }

    (best_dx, best_dy)
}

#[allow(clippy::too_many_arguments, clippy::many_single_char_names)]
fn compute_sad(
    prev: &[u8],
    curr: &[u8],
    w: usize,
    x_start: usize,
    x_end: usize,
    y_start: usize,
    y_end: usize,
    dx: i32,
    dy: i32,
    step: usize,
) -> u64 {
    let mut sum = 0u64;
    let mut y = y_start;
    while y < y_end {
        let cy = (y as i32 + dy) as usize;
        let prev_row = y * w;
        let curr_row = cy * w;
        let mut x = x_start;
        while x < x_end {
            let cx = (x as i32 + dx) as usize;
            let p = i32::from(prev[prev_row + x]);
            let c = i32::from(curr[curr_row + cx]);
            sum = sum.saturating_add(u64::from(p.abs_diff(c)));
            x += step;
        }
        y += step;
    }
    sum
}

#[allow(clippy::too_many_arguments, clippy::similar_names)]
fn warp_rgba8_bilinear(
    src: &[u8],
    w: usize,
    h: usize,
    dst: &mut [u8],
    shift_x: f32,
    shift_y: f32,
    zoom: f32,
) {
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let inv_zoom = if zoom > 1e-4 { 1.0 / zoom } else { 1.0 };
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;

    for y in 0..h {
        let sy = ((y as f32 - cy) * inv_zoom + cy - shift_y).clamp(0.0, max_y);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let fy = sy - y0 as f32;
        let one_minus_fy = 1.0 - fy;

        let row0 = y0 * w * 4;
        let row1 = y1 * w * 4;
        let dst_row = y * w * 4;

        for x in 0..w {
            let sx = ((x as f32 - cx) * inv_zoom + cx - shift_x).clamp(0.0, max_x);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let fx = sx - x0 as f32;
            let one_minus_fx = 1.0 - fx;

            let w00 = one_minus_fx * one_minus_fy;
            let w10 = fx * one_minus_fy;
            let w01 = one_minus_fx * fy;
            let w11 = fx * fy;

            let p00 = row0 + x0 * 4;
            let p10 = row0 + x1 * 4;
            let p01 = row1 + x0 * 4;
            let p11 = row1 + x1 * 4;
            let out = dst_row + x * 4;

            for c in 0..4 {
                let v = f32::from(src[p00 + c]) * w00
                    + f32::from(src[p10 + c]) * w10
                    + f32::from(src[p01 + c]) * w01
                    + f32::from(src[p11 + c]) * w11;
                dst[out + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_textured_frame(w: u32, h: u32, off_x: i32, off_y: i32) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let wx = x as i32 - off_x;
                let wy = y as i32 - off_y;
                let bx = wx.div_euclid(12);
                let by = wy.div_euclid(12);
                let checker = ((bx + by) & 1) as u8;
                let v: u8 = if checker == 0 { 40 } else { 215 };
                let grad = (wx.rem_euclid(w as i32) as f32 / w as f32 * 30.0) as u8;
                let idx = ((y * w + x) * 4) as usize;
                buf[idx] = v.saturating_add(grad);
                buf[idx + 1] = v;
                buf[idx + 2] = 255u8.saturating_sub(v);
                buf[idx + 3] = 255;
            }
        }
        buf
    }

    #[test]
    fn static_sequence_produces_zero_offset() {
        let w = 160;
        let h = 120;
        let frame = make_textured_frame(w, h, 0, 0);
        let mut dst = vec![0u8; frame.len()];
        let mut stab = VideoStabilizer::new(0.7);
        stab.stabilize_rgba8_slice(&frame, w, h, &mut dst)
            .expect("first frame");
        stab.stabilize_rgba8_slice(&frame, w, h, &mut dst)
            .expect("second frame");
        let (dx, dy) = stab.current_offset();
        assert!(dx.abs() < 1e-3 && dy.abs() < 1e-3, "got ({dx}, {dy})");
    }

    #[test]
    fn detects_and_counteracts_camera_shake() {
        let w = 160;
        let h = 120;
        let mut stab = VideoStabilizer::new(0.8);
        let f0 = make_textured_frame(w, h, 0, 0);
        let f1 = make_textured_frame(w, h, 4, -2);
        let mut dst = vec![0u8; f0.len()];

        stab.stabilize_rgba8_slice(&f0, w, h, &mut dst)
            .expect("frame 0");
        stab.stabilize_rgba8_slice(&f1, w, h, &mut dst)
            .expect("frame 1");

        let (ox, oy) = stab.current_offset();
        // Frame content shifted by (+4, -2) => correction must oppose it (non-zero).
        assert!(
            ox.abs() > 0.5 || oy.abs() > 0.5,
            "expected non-zero stabilization offset, got ({ox}, {oy})"
        );
    }

    #[test]
    fn zero_strength_is_passthrough() {
        let w = 32;
        let h = 32;
        let src = make_textured_frame(w, h, 3, 1);
        let mut dst = vec![0u8; src.len()];
        let mut stab = VideoStabilizer::new(0.0);
        stab.stabilize_rgba8_slice(&src, w, h, &mut dst)
            .expect("passthrough");
        assert_eq!(src, dst);
    }

    #[test]
    fn invalid_buffers_return_error() {
        let mut stab = VideoStabilizer::new(0.5);
        let mut dst = vec![0u8; 4];
        assert!(
            stab.stabilize_rgba8_slice(&[0u8; 4], 0, 10, &mut dst)
                .is_err()
        );
        assert!(
            stab.stabilize_rgba8_slice(&[0u8; 4], 10, 10, &mut dst)
                .is_err()
        );
    }
}

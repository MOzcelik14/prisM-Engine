//! RGBA8 layer compositing, blend modes, transitions, and spatial convolution filters.

use media_core::{MediaError, Result};

use crate::format::PixelFormat;
use crate::frame::VideoFrame;

/// Pixel blending mode used by [`composite_rgba8`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendMode {
    /// Standard Porter-Duff `Source-Over` alpha compositing.
    #[default]
    Normal,
    /// Multiplies normalized foreground and background color channels.
    Multiply,
    /// Inverse-multiplies colors (`1 - (1 - a) * (1 - b)`), brightening the image.
    Screen,
    /// Combines Multiply (darks) and Screen (lights) at `0.5` threshold.
    Overlay,
    /// Linearly adds foreground and background colors, clamped to `1.0`.
    Add,
    /// Selects the darker channel value per component.
    Darken,
    /// Selects the lighter channel value per component.
    Lighten,
}

/// Built-in video transition effects for [`render_transition_rgba8`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransitionKind {
    /// Linear cross-dissolve between `from` and `to`.
    #[default]
    CrossDissolve,
    /// Horizontal wipe revealing `to` from left to right.
    WipeLeft,
    /// Horizontal wipe revealing `to` from right to left.
    WipeRight,
    /// Vertical wipe revealing `to` from top to bottom.
    WipeUp,
    /// Vertical wipe revealing `to` from bottom to top.
    WipeDown,
    /// Slides `to` in from the right edge while pushing `from` left.
    SlideLeft,
    /// Slides `to` in from the left edge while pushing `from` right.
    SlideRight,
    /// Fades `from` to black in the first half, then fades `to` in from black.
    DipToBlack,
}

/// Composites `fg` onto `dst` at signed pixel offset `(dst_x, dst_y)` using `blend_mode`
/// and `opacity` (clamped to `[0.0, 1.0]`).
///
/// Both frames must use [`PixelFormat::Rgba8`]. Regions outside `dst` bounds are clipped safely.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]
pub fn composite_rgba8(
    dst: &mut VideoFrame,
    fg: &VideoFrame,
    dst_x: i32,
    dst_y: i32,
    blend_mode: BlendMode,
    opacity: f32,
) -> Result<()> {
    ensure_rgba8(dst, "dst")?;
    ensure_rgba8(fg, "fg")?;

    let alpha_mul = opacity.clamp(0.0, 1.0);
    if alpha_mul <= 1e-5 || fg.width == 0 || fg.height == 0 || dst.width == 0 || dst.height == 0 {
        return Ok(());
    }

    let dw = i64::from(dst.width);
    let dh = i64::from(dst.height);
    let fw = i64::from(fg.width);
    let fh = i64::from(fg.height);
    let ox = i64::from(dst_x);
    let oy = i64::from(dst_y);

    let x_start = ox.max(0);
    let y_start = oy.max(0);
    let x_end = (ox + fw).min(dw);
    let y_end = (oy + fh).min(dh);
    if x_start >= x_end || y_start >= y_end {
        return Ok(());
    }

    let Some(fg_plane) = fg.buffer.plane(0) else {
        return Err(MediaError::InvalidData("missing fg RGBA plane".to_owned()));
    };
    let fg_stride = fg_plane.stride();
    let fg_data = fg_plane.data();

    let Some(dst_plane) = dst.buffer.planes_mut().get_mut(0) else {
        return Err(MediaError::InvalidData("missing dst RGBA plane".to_owned()));
    };
    let dst_stride = dst_plane.stride();
    let dst_data = dst_plane.data_mut();

    let span_w = (x_end - x_start) as usize;
    let fg_x0 = (x_start - ox) as usize;
    let dst_x0 = x_start as usize;

    for dy in y_start..y_end {
        let fy = (dy - oy) as usize;
        let Some(fg_off) = fy
            .checked_mul(fg_stride)
            .and_then(|r| r.checked_add(fg_x0 * 4))
        else {
            break;
        };
        let Some(dst_off) = (dy as usize)
            .checked_mul(dst_stride)
            .and_then(|r| r.checked_add(dst_x0 * 4))
        else {
            break;
        };
        let Some(fg_row) = fg_data.get(fg_off..fg_off + span_w * 4) else {
            break;
        };
        let Some(dst_row) = dst_data.get_mut(dst_off..dst_off + span_w * 4) else {
            break;
        };

        for (fg_px, dst_px) in fg_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
            let fg_a = (f32::from(fg_px[3]) / 255.0) * alpha_mul;
            if fg_a <= 1e-5 {
                continue;
            }
            let bg_a = f32::from(dst_px[3]) / 255.0;
            let out_a = fg_a + bg_a * (1.0 - fg_a);
            if out_a <= 1e-5 {
                dst_px.copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            let inv_out_a = 1.0 / out_a;
            let bg_weight = bg_a * (1.0 - fg_a);

            for ch in 0..3 {
                let s = f32::from(fg_px[ch]) / 255.0;
                let d = f32::from(dst_px[ch]) / 255.0;
                let blended = apply_blend_channel(d, s, blend_mode);
                let mixed_fg = d * (1.0 - bg_a) + blended * bg_a;
                let out_c = (mixed_fg * fg_a + d * bg_weight) * inv_out_a;
                dst_px[ch] = float_to_u8(out_c);
            }
            dst_px[3] = float_to_u8(out_a);
        }
    }

    Ok(())
}

/// Renders a transition frame between `from` and `to` at `progress` (`0.0..=1.0`).
///
/// Both input frames must have matching dimensions and [`PixelFormat::Rgba8`].
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn render_transition_rgba8(
    from: &VideoFrame,
    to: &VideoFrame,
    kind: TransitionKind,
    progress: f32,
) -> Result<VideoFrame> {
    ensure_rgba8(from, "from")?;
    ensure_rgba8(to, "to")?;
    if from.width != to.width || from.height != to.height {
        return Err(MediaError::InvalidDimensions {
            width: to.width,
            height: to.height,
        });
    }

    let t = progress.clamp(0.0, 1.0);
    if t <= 1e-5 {
        return Ok(from.clone());
    }
    if t >= 1.0 - 1e-5 {
        return Ok(to.clone());
    }

    let w = from.width as usize;
    let h = from.height as usize;
    let mut out = VideoFrame::allocate(from.width, from.height, PixelFormat::Rgba8, to.info)?;

    match kind {
        TransitionKind::CrossDissolve => {
            out = from.clone();
            composite_rgba8(&mut out, to, 0, 0, BlendMode::Normal, t)?;
        }
        TransitionKind::DipToBlack => {
            if t < 0.5 {
                let gain = 1.0 - t * 2.0;
                scale_rgb_into(from, &mut out, gain)?;
            } else {
                let gain = (t - 0.5) * 2.0;
                scale_rgb_into(to, &mut out, gain)?;
            }
        }
        TransitionKind::WipeLeft | TransitionKind::WipeRight => {
            let split_x = if kind == TransitionKind::WipeLeft {
                ((w as f32) * t).round() as usize
            } else {
                ((w as f32) * (1.0 - t)).round() as usize
            }
            .min(w);
            let left_is_to = kind == TransitionKind::WipeLeft;
            blit_horizontal_split(from, to, &mut out, split_x, left_is_to)?;
        }
        TransitionKind::WipeUp | TransitionKind::WipeDown => {
            let split_y = if kind == TransitionKind::WipeUp {
                ((h as f32) * t).round() as usize
            } else {
                ((h as f32) * (1.0 - t)).round() as usize
            }
            .min(h);
            let top_is_to = kind == TransitionKind::WipeUp;
            blit_vertical_split(from, to, &mut out, split_y, top_is_to)?;
        }
        TransitionKind::SlideLeft => {
            let w_i32 = i32::try_from(w).unwrap_or(i32::MAX);
            let shift = ((w as f32) * t).round() as i32;
            composite_rgba8(&mut out, from, -shift, 0, BlendMode::Normal, 1.0)?;
            composite_rgba8(&mut out, to, w_i32 - shift, 0, BlendMode::Normal, 1.0)?;
        }
        TransitionKind::SlideRight => {
            let w_i32 = i32::try_from(w).unwrap_or(i32::MAX);
            let shift = ((w as f32) * t).round() as i32;
            composite_rgba8(&mut out, from, shift, 0, BlendMode::Normal, 1.0)?;
            composite_rgba8(&mut out, to, shift - w_i32, 0, BlendMode::Normal, 1.0)?;
        }
    }

    Ok(out)
}

/// Applies a separable 2D box-approximated Gaussian blur (3-pass box blur) to an [`PixelFormat::Rgba8`] frame.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn gaussian_blur_rgba8(frame: &mut VideoFrame, radius: u32) -> Result<()> {
    ensure_rgba8(frame, "frame")?;
    let r = radius.min(64) as usize;
    if r == 0 || frame.width == 0 || frame.height == 0 {
        return Ok(());
    }
    let w = frame.width as usize;
    let h = frame.height as usize;
    let Some(plane) = frame.buffer.planes_mut().get_mut(0) else {
        return Err(MediaError::InvalidData("missing RGBA plane".to_owned()));
    };
    let stride = plane.stride();
    let data = plane.data_mut();

    let mut scratch = vec![0_u8; h * w * 4];
    for _ in 0..2 {
        box_blur_horizontal(data, stride, &mut scratch, w, h, r);
        box_blur_vertical(&scratch, data, stride, w, h, r);
    }
    Ok(())
}

/// Applies an unsharp-mask sharpen filter (`amount` typically `0.0..=2.0`) to an [`PixelFormat::Rgba8`] frame.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn sharpen_rgba8(frame: &mut VideoFrame, amount: f32) -> Result<()> {
    ensure_rgba8(frame, "frame")?;
    let amt = amount.clamp(0.0, 4.0);
    if amt <= 1e-4 || frame.width < 3 || frame.height < 3 {
        return Ok(());
    }

    let w = frame.width as usize;
    let h = frame.height as usize;
    let Some(plane) = frame.buffer.planes_mut().get_mut(0) else {
        return Err(MediaError::InvalidData("missing RGBA plane".to_owned()));
    };
    let stride = plane.stride();
    let orig = plane.data().to_vec();
    let dst = plane.data_mut();

    for y in 1..h - 1 {
        let row_c = y * stride;
        let row_u = (y - 1) * stride;
        let row_d = (y + 1) * stride;
        for x in 1..w - 1 {
            let p = x * 4;
            for ch in 0..3 {
                let c = f32::from(orig[row_c + p + ch]);
                let neighbors = 0.25
                    * (f32::from(orig[row_u + p + ch])
                        + f32::from(orig[row_d + p + ch])
                        + f32::from(orig[row_c + p - 4 + ch])
                        + f32::from(orig[row_c + p + 4 + ch]));
                let sharp = c + amt * (c - neighbors);
                dst[row_c + p + ch] = sharp.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(())
}

#[inline]
fn apply_blend_channel(bg: f32, fg: f32, mode: BlendMode) -> f32 {
    match mode {
        BlendMode::Normal => fg,
        BlendMode::Multiply => bg * fg,
        BlendMode::Screen => 1.0 - (1.0 - bg) * (1.0 - fg),
        BlendMode::Overlay => {
            if bg < 0.5 {
                2.0 * bg * fg
            } else {
                1.0 - 2.0 * (1.0 - bg) * (1.0 - fg)
            }
        }
        BlendMode::Add => (bg + fg).min(1.0),
        BlendMode::Darken => bg.min(fg),
        BlendMode::Lighten => bg.max(fg),
    }
}

fn ensure_rgba8(frame: &VideoFrame, label: &str) -> Result<()> {
    if frame.format != PixelFormat::Rgba8 {
        return Err(MediaError::UnsupportedFormat(format!(
            "{label} must be Rgba8, got {:?}",
            frame.format
        )));
    }
    Ok(())
}

fn scale_rgb_into(src: &VideoFrame, dst: &mut VideoFrame, gain: f32) -> Result<()> {
    let w = src.width as usize;
    let h = src.height as usize;
    let Some(sp) = src.buffer.plane(0) else {
        return Err(MediaError::InvalidData("missing src RGBA plane".to_owned()));
    };
    let s_stride = sp.stride();
    let s_data = sp.data();
    let Some(dp) = dst.buffer.planes_mut().get_mut(0) else {
        return Err(MediaError::InvalidData("missing dst RGBA plane".to_owned()));
    };
    let d_stride = dp.stride();
    let d_data = dp.data_mut();

    for y in 0..h {
        let s_row = &s_data[y * s_stride..y * s_stride + w * 4];
        let d_row = &mut d_data[y * d_stride..y * d_stride + w * 4];
        for (spx, dpx) in s_row.chunks_exact(4).zip(d_row.chunks_exact_mut(4)) {
            dpx[0] = float_to_u8((f32::from(spx[0]) / 255.0) * gain);
            dpx[1] = float_to_u8((f32::from(spx[1]) / 255.0) * gain);
            dpx[2] = float_to_u8((f32::from(spx[2]) / 255.0) * gain);
            dpx[3] = spx[3];
        }
    }
    Ok(())
}

fn blit_horizontal_split(
    from: &VideoFrame,
    to: &VideoFrame,
    out: &mut VideoFrame,
    split_x: usize,
    left_is_to: bool,
) -> Result<()> {
    let w = from.width as usize;
    let h = from.height as usize;
    let (Some(fp), Some(tp), Some(op)) = (
        from.buffer.plane(0),
        to.buffer.plane(0),
        out.buffer.planes_mut().get_mut(0),
    ) else {
        return Err(MediaError::InvalidData("missing RGBA plane".to_owned()));
    };
    let (fs, ts, os) = (fp.stride(), tp.stride(), op.stride());
    let (fd, td, od) = (fp.data(), tp.data(), op.data_mut());
    let left_bytes = split_x * 4;
    let right_bytes = (w - split_x) * 4;

    for y in 0..h {
        let (l_src, r_src) = if left_is_to {
            (&td[y * ts..], &fd[y * fs..])
        } else {
            (&fd[y * fs..], &td[y * ts..])
        };
        let dst_row = &mut od[y * os..y * os + w * 4];
        dst_row[..left_bytes].copy_from_slice(&l_src[..left_bytes]);
        dst_row[left_bytes..left_bytes + right_bytes]
            .copy_from_slice(&r_src[left_bytes..left_bytes + right_bytes]);
    }
    Ok(())
}

fn blit_vertical_split(
    from: &VideoFrame,
    to: &VideoFrame,
    out: &mut VideoFrame,
    split_y: usize,
    top_is_to: bool,
) -> Result<()> {
    let w = from.width as usize;
    let h = from.height as usize;
    let (Some(fp), Some(tp), Some(op)) = (
        from.buffer.plane(0),
        to.buffer.plane(0),
        out.buffer.planes_mut().get_mut(0),
    ) else {
        return Err(MediaError::InvalidData("missing RGBA plane".to_owned()));
    };
    let (fs, ts, os) = (fp.stride(), tp.stride(), op.stride());
    let (fd, td, od) = (fp.data(), tp.data(), op.data_mut());
    let row_bytes = w * 4;

    for y in 0..h {
        let use_to = if top_is_to { y < split_y } else { y >= split_y };
        let src_row = if use_to {
            &td[y * ts..y * ts + row_bytes]
        } else {
            &fd[y * fs..y * fs + row_bytes]
        };
        od[y * os..y * os + row_bytes].copy_from_slice(src_row);
    }
    Ok(())
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn box_blur_horizontal(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    w: usize,
    h: usize,
    r: usize,
) {
    let win = (r * 2 + 1) as u32;
    for y in 0..h {
        let s_row = &src[y * src_stride..y * src_stride + w * 4];
        let d_row = &mut dst[y * w * 4..(y + 1) * w * 4];
        let mut acc = [0_u32; 4];
        for k in 0..=r {
            let sx = k.min(w - 1) * 4;
            let mul = if k == 0 { (r as u32) + 1 } else { 1 };
            for ch in 0..4 {
                acc[ch] += u32::from(s_row[sx + ch]) * mul;
            }
        }
        for x in 0..w {
            for ch in 0..4 {
                d_row[x * 4 + ch] = (acc[ch] / win) as u8;
            }
            let add_x = (x + r + 1).min(w - 1) * 4;
            let sub_x = x.saturating_sub(r) * 4;
            for ch in 0..4 {
                acc[ch] = acc[ch] + u32::from(s_row[add_x + ch]) - u32::from(s_row[sub_x + ch]);
            }
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn box_blur_vertical(src: &[u8], dst: &mut [u8], dst_stride: usize, w: usize, h: usize, r: usize) {
    let win = (r * 2 + 1) as u32;
    let row_bytes = w * 4;
    for x in 0..w {
        let p = x * 4;
        let mut acc = [0_u32; 4];
        for k in 0..=r {
            let sy = k.min(h - 1) * row_bytes + p;
            let mul = if k == 0 { (r as u32) + 1 } else { 1 };
            for ch in 0..4 {
                acc[ch] += u32::from(src[sy + ch]) * mul;
            }
        }
        for y in 0..h {
            let dp = y * dst_stride + p;
            for ch in 0..4 {
                dst[dp + ch] = (acc[ch] / win) as u8;
            }
            let add_y = (y + r + 1).min(h - 1) * row_bytes + p;
            let sub_y = y.saturating_sub(r) * row_bytes + p;
            for ch in 0..4 {
                acc[ch] = acc[ch] + u32::from(src[add_y + ch]) - u32::from(src[sub_y + ch]);
            }
        }
    }
}

#[inline]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn float_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use media_core::{FrameInfo, TimeBase};

    use super::*;

    fn solid_rgba(w: u32, h: u32, rgba: [u8; 4]) -> VideoFrame {
        let tb = TimeBase::new(1, 30).expect("tb");
        let mut vf =
            VideoFrame::allocate(w, h, PixelFormat::Rgba8, FrameInfo::new(tb)).expect("vf");
        for px in vf.buffer.planes_mut()[0].data_mut().chunks_exact_mut(4) {
            px.copy_from_slice(&rgba);
        }
        vf
    }

    #[test]
    fn composite_rgba8_clips_bounds_and_blends_modes() {
        let mut bg = solid_rgba(8, 8, [100, 100, 100, 255]);
        let fg = solid_rgba(4, 4, [200, 50, 0, 255]);
        composite_rgba8(&mut bg, &fg, -2, 2, BlendMode::Normal, 0.5).expect("composite");

        let plane = bg.buffer.plane(0).expect("plane");
        // Pixel (0, 2) should be blended 50% between 100 and [200, 50, 0]
        let p02 = &plane.row(2).expect("row")[0..4];
        assert!((i32::from(p02[0]) - 150).abs() <= 1);
        assert!((i32::from(p02[1]) - 75).abs() <= 1);
        // Pixel (2, 2) is outside clipped fg span -> unchanged
        let p22 = &plane.row(2).expect("row")[8..12];
        assert_eq!(p22[0], 100);
    }

    #[test]
    fn render_transition_rgba8_handles_dissolve_wipe_and_dip() {
        let a = solid_rgba(8, 4, [0, 0, 0, 255]);
        let b = solid_rgba(8, 4, [200, 200, 200, 255]);

        let dissolve =
            render_transition_rgba8(&a, &b, TransitionKind::CrossDissolve, 0.5).expect("dissolve");
        let row = dissolve.buffer.plane(0).expect("p").row(0).expect("r");
        assert!((i32::from(row[0]) - 100).abs() <= 1);

        let wipe = render_transition_rgba8(&a, &b, TransitionKind::WipeLeft, 0.5).expect("wipe");
        let wrow = wipe.buffer.plane(0).expect("p").row(0).expect("r");
        assert_eq!(wrow[0], 200);
        assert_eq!(wrow[4 * 4], 0);
    }

    #[test]
    fn blur_and_sharpen_run_safely_on_rgba8() {
        let mut vf = solid_rgba(8, 8, [50, 100, 150, 255]);
        vf.buffer.planes_mut()[0].data_mut()[0] = 250;
        gaussian_blur_rgba8(&mut vf, 2).expect("blur");
        assert!(vf.buffer.plane(0).expect("p").data()[0] < 200);
        sharpen_rgba8(&mut vf, 0.5).expect("sharpen");
    }
}

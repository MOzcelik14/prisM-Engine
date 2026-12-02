//! Native video frame resizing (`Nearest`, `Bilinear`, and `Bicubic`).

use media_core::{MediaError, Result};

use crate::format::PixelFormat;
use crate::frame::{Plane, VideoFrame};

/// Resampling filter used by [`scale_video_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScaleAlgorithm {
    /// Nearest-neighbor point sampling.
    Nearest,
    /// Bilinear 2x2 interpolation (default).
    #[default]
    Bilinear,
    /// Catmull-Rom 4x4 bicubic interpolation (`a = -0.5`).
    Bicubic,
}

#[derive(Clone, Copy)]
struct ScaleDims {
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
}

/// Resizes `frame` to `(target_width, target_height)` using `algorithm`.
///
/// Supports [`PixelFormat::Yuv420p`] and [`PixelFormat::Rgba8`], preserving
/// frame timestamps, color space, and quantization range.
pub fn scale_video_frame(
    frame: &VideoFrame,
    target_width: u32,
    target_height: u32,
    algorithm: ScaleAlgorithm,
) -> Result<VideoFrame> {
    if target_width == 0 || target_height == 0 {
        return Err(MediaError::InvalidDimensions {
            width: target_width,
            height: target_height,
        });
    }
    if frame.width == target_width && frame.height == target_height {
        return Ok(frame.clone());
    }

    let mut out = VideoFrame::allocate(target_width, target_height, frame.format, frame.info)?;
    out.color_space = frame.color_space;
    out.color_range = frame.color_range;

    let sw = frame.width as usize;
    let sh = frame.height as usize;
    let dw = target_width as usize;
    let dh = target_height as usize;

    match frame.format {
        PixelFormat::Rgba8 => {
            let src = frame
                .buffer
                .plane(0)
                .ok_or_else(|| MediaError::InvalidData("missing RGBA source plane".to_owned()))?;
            let dst = out
                .buffer
                .planes_mut()
                .get_mut(0)
                .ok_or_else(|| MediaError::InvalidData("missing RGBA dest plane".to_owned()))?;
            scale_plane_channels::<4>(
                src,
                dst,
                ScaleDims {
                    src_w: sw,
                    src_h: sh,
                    dst_w: dw,
                    dst_h: dh,
                },
                algorithm,
            )?;
        }
        PixelFormat::Yuv420p => {
            let src_planes = frame.buffer.planes();
            if src_planes.len() < 3 {
                return Err(MediaError::InvalidData(
                    "Yuv420p frame missing chroma planes".to_owned(),
                ));
            }
            let dst_planes = out.buffer.planes_mut();
            let c_dims = ScaleDims {
                src_w: sw.div_ceil(2),
                src_h: sh.div_ceil(2),
                dst_w: dw.div_ceil(2),
                dst_h: dh.div_ceil(2),
            };
            scale_plane_channels::<1>(
                &src_planes[0],
                &mut dst_planes[0],
                ScaleDims {
                    src_w: sw,
                    src_h: sh,
                    dst_w: dw,
                    dst_h: dh,
                },
                algorithm,
            )?;
            scale_plane_channels::<1>(&src_planes[1], &mut dst_planes[1], c_dims, algorithm)?;
            scale_plane_channels::<1>(&src_planes[2], &mut dst_planes[2], c_dims, algorithm)?;
        }
        other => {
            return Err(MediaError::UnsupportedFormat(format!(
                "scale_video_frame does not support pixel format {other:?}"
            )));
        }
    }

    Ok(out)
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn scale_plane_channels<const CH: usize>(
    src: &Plane,
    dst: &mut Plane,
    dims: ScaleDims,
    algo: ScaleAlgorithm,
) -> Result<()> {
    let ScaleDims {
        src_w,
        src_h,
        dst_w,
        dst_h,
    } = dims;
    if src.row_bytes() < src_w * CH || src.height() < src_h {
        return Err(MediaError::InvalidData(
            "source plane smaller than declared dimensions".to_owned(),
        ));
    }

    let src_stride = src.stride();
    let dst_stride = dst.stride();
    let src_data = src.data();
    let dst_data = dst.data_mut();

    match algo {
        ScaleAlgorithm::Nearest => {
            for dy in 0..dst_h {
                let src_row = ((dy as f64 + 0.5) * (src_h as f64) / (dst_h as f64)) - 0.5;
                let sy = clamp_coord(src_row.round(), src_h);
                let s_off = sy * src_stride;
                let d_off = dy * dst_stride;
                for dx in 0..dst_w {
                    let src_col = ((dx as f64 + 0.5) * (src_w as f64) / (dst_w as f64)) - 0.5;
                    let sx = clamp_coord(src_col.round(), src_w);
                    let sp = s_off + sx * CH;
                    let dp = d_off + dx * CH;
                    dst_data[dp..dp + CH].copy_from_slice(&src_data[sp..sp + CH]);
                }
            }
        }
        ScaleAlgorithm::Bilinear => {
            for dy in 0..dst_h {
                let src_row = ((dy as f64 + 0.5) * (src_h as f64) / (dst_h as f64)) - 0.5;
                let (y0, y1, fy) = linear_taps(src_row, src_h);
                let row0 = &src_data[y0 * src_stride..];
                let row1 = &src_data[y1 * src_stride..];
                let d_off = dy * dst_stride;

                for dx in 0..dst_w {
                    let src_col = ((dx as f64 + 0.5) * (src_w as f64) / (dst_w as f64)) - 0.5;
                    let (x0, x1, fx) = linear_taps(src_col, src_w);
                    let dp = d_off + dx * CH;
                    for c in 0..CH {
                        let p00 = f64::from(row0[x0 * CH + c]);
                        let p10 = f64::from(row0[x1 * CH + c]);
                        let p01 = f64::from(row1[x0 * CH + c]);
                        let p11 = f64::from(row1[x1 * CH + c]);
                        let top = p00 + (p10 - p00) * fx;
                        let bot = p01 + (p11 - p01) * fx;
                        let val = top + (bot - top) * fy;
                        dst_data[dp + c] = val.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        ScaleAlgorithm::Bicubic => {
            for dy in 0..dst_h {
                let src_row = ((dy as f64 + 0.5) * (src_h as f64) / (dst_h as f64)) - 0.5;
                let (yi, wy) = cubic_taps(src_row, src_h);
                let d_off = dy * dst_stride;

                for dx in 0..dst_w {
                    let src_col = ((dx as f64 + 0.5) * (src_w as f64) / (dst_w as f64)) - 0.5;
                    let (xi, wx) = cubic_taps(src_col, src_w);
                    let dp = d_off + dx * CH;
                    for c in 0..CH {
                        let mut acc = 0.0_f64;
                        for j in 0..4 {
                            let row = &src_data[yi[j] * src_stride..];
                            let mut row_val = 0.0_f64;
                            for i in 0..4 {
                                row_val += wx[i] * f64::from(row[xi[i] * CH + c]);
                            }
                            acc += wy[j] * row_val;
                        }
                        dst_data[dp + c] = acc.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }

    Ok(())
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
#[inline]
fn clamp_coord(pos: f64, len: usize) -> usize {
    if pos <= 0.0 {
        0
    } else {
        (pos as usize).min(len - 1)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
#[inline]
fn linear_taps(pos: f64, len: usize) -> (usize, usize, f64) {
    let clamped = pos.clamp(0.0, (len - 1) as f64);
    let base = clamped.floor();
    #[allow(clippy::cast_sign_loss)]
    let i0 = (base as usize).min(len - 1);
    let i1 = (i0 + 1).min(len - 1);
    let frac = clamped - base;
    (i0, i1, frac)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
#[inline]
fn cubic_taps(pos: f64, len: usize) -> ([usize; 4], [f64; 4]) {
    let clamped = pos.clamp(0.0, (len - 1) as f64);
    let base = clamped.floor();
    let f = clamped - base;
    let base_i = base as isize;
    let max_i = isize::try_from(len - 1).unwrap_or(isize::MAX);

    let mut idx = [0_usize; 4];
    let mut w = [0.0_f64; 4];
    for (n, k) in (-1_isize..=2).enumerate() {
        let clamped_i = (base_i + k).clamp(0, max_i);
        #[allow(clippy::cast_sign_loss)]
        {
            idx[n] = clamped_i as usize;
        }
        w[n] = catmull_rom((k as f64) - f);
    }
    (idx, w)
}

#[inline]
fn catmull_rom(t: f64) -> f64 {
    let x = t.abs();
    if x < 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

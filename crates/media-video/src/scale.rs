//! Native video frame resizing (`Nearest`, `Bilinear`, and `Bicubic`).

use media_core::{MediaError, Result};

use crate::format::PixelFormat;
use crate::frame::{Plane, VideoFrame};
use crate::pool::FramePool;

const PARALLEL_SCALE_PIXEL_THRESHOLD: usize = 64_000;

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
    /// 6x6 Lanczos windowed-sinc interpolation (`a = 3`).
    Lanczos3,
}

#[derive(Clone, Copy)]
struct ScaleDims {
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
}

#[derive(Clone, Copy)]
struct LinearTap {
    i0: usize,
    i1: usize,
    wx: u32,
    inv_wx: u32,
}

#[derive(Clone, Copy)]
struct CubicTap {
    idx: [usize; 4],
    w: [f64; 4],
}

#[derive(Clone, Copy)]
struct LanczosTap {
    idx: [usize; 6],
    w: [f64; 6],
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
    scale_video_frame_into(frame, &mut out, algorithm)?;
    Ok(out)
}

/// Resizes `frame` to `(target_width, target_height)` into a [`VideoFrame`]
/// acquired from `pool`.
pub fn scale_video_frame_pooled(
    frame: &VideoFrame,
    target_width: u32,
    target_height: u32,
    algorithm: ScaleAlgorithm,
    pool: &dyn FramePool,
) -> Result<VideoFrame> {
    if target_width == 0 || target_height == 0 {
        return Err(MediaError::InvalidDimensions {
            width: target_width,
            height: target_height,
        });
    }
    let mut out = pool.acquire(target_width, target_height, frame.format, frame.info)?;
    scale_video_frame_into(frame, &mut out, algorithm)?;
    Ok(out)
}

/// Resizes `frame` into an existing destination frame `out` without allocating a new buffer.
pub fn scale_video_frame_into(
    frame: &VideoFrame,
    out: &mut VideoFrame,
    algorithm: ScaleAlgorithm,
) -> Result<()> {
    if out.width == 0 || out.height == 0 {
        return Err(MediaError::InvalidDimensions {
            width: out.width,
            height: out.height,
        });
    }
    if out.format != frame.format {
        return Err(MediaError::UnsupportedFormat(format!(
            "scale_video_frame_into format mismatch: src={:?}, dst={:?}",
            frame.format, out.format
        )));
    }

    out.info = frame.info;
    out.color_space = frame.color_space;
    out.color_range = frame.color_range;

    let sw = frame.width as usize;
    let sh = frame.height as usize;
    let dw = out.width as usize;
    let dh = out.height as usize;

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
            if dst_planes.len() < 3 {
                return Err(MediaError::InvalidData(
                    "Yuv420p destination frame missing chroma planes".to_owned(),
                ));
            }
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

    Ok(())
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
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
    if dst.row_bytes() < dst_w * CH || dst.height() < dst_h {
        return Err(MediaError::InvalidData(
            "destination plane smaller than declared dimensions".to_owned(),
        ));
    }

    let src_stride = src.stride();
    let dst_stride = dst.stride();
    let src_data = src.data();
    let dst_data = dst.data_mut();

    let workers = if dst_w.saturating_mul(dst_h) >= PARALLEL_SCALE_PIXEL_THRESHOLD {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(dst_h)
    } else {
        1
    };

    match algo {
        ScaleAlgorithm::Nearest => {
            let x_coords: Vec<usize> = (0..dst_w)
                .map(|dx| {
                    let pos = ((dx as f64 + 0.5) * (src_w as f64) / (dst_w as f64)) - 0.5;
                    clamp_coord(pos.round(), src_w) * CH
                })
                .collect();
            run_row_strips(
                workers,
                dst_h,
                dst_stride,
                dst_data,
                |start_y, rows, out| {
                    scale_nearest_rows::<CH>(
                        start_y, rows, src_h, dst_h, src_stride, dst_stride, src_data, &x_coords,
                        out,
                    );
                },
            );
        }
        ScaleAlgorithm::Bilinear => {
            let x_taps: Vec<LinearTap> = (0..dst_w)
                .map(|dx| {
                    let pos = ((dx as f64 + 0.5) * (src_w as f64) / (dst_w as f64)) - 0.5;
                    linear_taps(pos, src_w)
                })
                .collect();
            run_row_strips(
                workers,
                dst_h,
                dst_stride,
                dst_data,
                |start_y, rows, out| {
                    scale_bilinear_rows::<CH>(
                        start_y, rows, src_h, dst_h, src_stride, dst_stride, src_data, &x_taps, out,
                    );
                },
            );
        }
        ScaleAlgorithm::Bicubic => {
            let x_taps: Vec<CubicTap> = (0..dst_w)
                .map(|dx| {
                    let pos = ((dx as f64 + 0.5) * (src_w as f64) / (dst_w as f64)) - 0.5;
                    cubic_taps(pos, src_w)
                })
                .collect();
            run_row_strips(
                workers,
                dst_h,
                dst_stride,
                dst_data,
                |start_y, rows, out| {
                    scale_bicubic_rows::<CH>(
                        start_y, rows, src_h, dst_h, src_stride, dst_stride, src_data, &x_taps, out,
                    );
                },
            );
        }
        ScaleAlgorithm::Lanczos3 => {
            let x_taps: Vec<LanczosTap> = (0..dst_w)
                .map(|dx| {
                    let pos = ((dx as f64 + 0.5) * (src_w as f64) / (dst_w as f64)) - 0.5;
                    lanczos_taps(pos, src_w)
                })
                .collect();
            run_row_strips(
                workers,
                dst_h,
                dst_stride,
                dst_data,
                |start_y, rows, out| {
                    scale_lanczos_rows::<CH>(
                        start_y, rows, src_h, dst_h, src_stride, dst_stride, src_data, &x_taps, out,
                    );
                },
            );
        }
    }

    Ok(())
}

fn run_row_strips<F>(workers: usize, dst_h: usize, dst_stride: usize, dst_data: &mut [u8], f: F)
where
    F: Fn(usize, usize, &mut [u8]) + Sync,
{
    if workers <= 1 {
        f(0, dst_h, dst_data);
        return;
    }

    let rows_per_worker = dst_h.div_ceil(workers);
    let chunk_bytes = rows_per_worker * dst_stride;

    std::thread::scope(|scope| {
        for (chunk_idx, dst_chunk) in dst_data.chunks_mut(chunk_bytes).enumerate() {
            let start_y = chunk_idx * rows_per_worker;
            if start_y >= dst_h {
                break;
            }
            let row_count = (dst_h - start_y).min(rows_per_worker);
            let func = &f;
            scope.spawn(move || {
                func(start_y, row_count, dst_chunk);
            });
        }
    });
}

#[allow(clippy::cast_precision_loss, clippy::too_many_arguments)]
fn scale_nearest_rows<const CH: usize>(
    start_y: usize,
    row_count: usize,
    src_h: usize,
    dst_h: usize,
    src_stride: usize,
    dst_stride: usize,
    src_data: &[u8],
    x_offsets: &[usize],
    dst_data: &mut [u8],
) {
    for local_y in 0..row_count {
        let dy = start_y + local_y;
        let src_row = ((dy as f64 + 0.5) * (src_h as f64) / (dst_h as f64)) - 0.5;
        let sy = clamp_coord(src_row.round(), src_h);
        let s_off = sy * src_stride;
        let d_off = local_y * dst_stride;
        for (dx, &sx_off) in x_offsets.iter().enumerate() {
            let sp = s_off + sx_off;
            let dp = d_off + dx * CH;
            dst_data[dp..dp + CH].copy_from_slice(&src_data[sp..sp + CH]);
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::similar_names,
    clippy::too_many_arguments
)]
fn scale_bilinear_rows<const CH: usize>(
    start_y: usize,
    row_count: usize,
    src_h: usize,
    dst_h: usize,
    src_stride: usize,
    dst_stride: usize,
    src_data: &[u8],
    x_taps: &[LinearTap],
    dst_data: &mut [u8],
) {
    for local_y in 0..row_count {
        let dy = start_y + local_y;
        let src_row = ((dy as f64 + 0.5) * (src_h as f64) / (dst_h as f64)) - 0.5;
        let y_tap = linear_taps(src_row, src_h);
        let row0 = &src_data[y_tap.i0 * src_stride..];
        let row1 = &src_data[y_tap.i1 * src_stride..];
        let d_off = local_y * dst_stride;
        let wy = y_tap.wx;
        let inv_wy = y_tap.inv_wx;

        for (dx, tap) in x_taps.iter().enumerate() {
            let dp = d_off + dx * CH;
            let x0_off = tap.i0 * CH;
            let x1_off = tap.i1 * CH;
            let wx = tap.wx;
            let inv_wx = tap.inv_wx;
            for c in 0..CH {
                let p00 = u32::from(row0[x0_off + c]);
                let p10 = u32::from(row0[x1_off + c]);
                let p01 = u32::from(row1[x0_off + c]);
                let p11 = u32::from(row1[x1_off + c]);
                let top = p00 * inv_wx + p10 * wx;
                let bot = p01 * inv_wx + p11 * wx;
                let val = (top * inv_wy + bot * wy + (1 << 15)) >> 16;
                dst_data[dp + c] = val.min(255) as u8;
            }
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_arguments
)]
fn scale_bicubic_rows<const CH: usize>(
    start_y: usize,
    row_count: usize,
    src_h: usize,
    dst_h: usize,
    src_stride: usize,
    dst_stride: usize,
    src_data: &[u8],
    x_taps: &[CubicTap],
    dst_data: &mut [u8],
) {
    for local_y in 0..row_count {
        let dy = start_y + local_y;
        let src_row = ((dy as f64 + 0.5) * (src_h as f64) / (dst_h as f64)) - 0.5;
        let y_tap = cubic_taps(src_row, src_h);
        let rows = [
            &src_data[y_tap.idx[0] * src_stride..],
            &src_data[y_tap.idx[1] * src_stride..],
            &src_data[y_tap.idx[2] * src_stride..],
            &src_data[y_tap.idx[3] * src_stride..],
        ];
        let d_off = local_y * dst_stride;

        for (dx, tap) in x_taps.iter().enumerate() {
            let dp = d_off + dx * CH;
            let xi0 = tap.idx[0] * CH;
            let xi1 = tap.idx[1] * CH;
            let xi2 = tap.idx[2] * CH;
            let xi3 = tap.idx[3] * CH;
            for c in 0..CH {
                let mut acc = 0.0_f64;
                for (j, row) in rows.iter().enumerate() {
                    let row_val = tap.w[0] * f64::from(row[xi0 + c])
                        + tap.w[1] * f64::from(row[xi1 + c])
                        + tap.w[2] * f64::from(row[xi2 + c])
                        + tap.w[3] * f64::from(row[xi3 + c]);
                    acc += y_tap.w[j] * row_val;
                }
                dst_data[dp + c] = acc.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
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

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
#[inline]
fn linear_taps(pos: f64, len: usize) -> LinearTap {
    let clamped = pos.clamp(0.0, (len - 1) as f64);
    let base = clamped.floor();
    let i0 = (base as usize).min(len - 1);
    let i1 = (i0 + 1).min(len - 1);
    let frac = clamped - base;
    let wx = (frac * 256.0).round().clamp(0.0, 256.0) as u32;
    LinearTap {
        i0,
        i1,
        wx,
        inv_wx: 256 - wx,
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
#[inline]
fn cubic_taps(pos: f64, len: usize) -> CubicTap {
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
    CubicTap { idx, w }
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

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::too_many_arguments
)]
fn scale_lanczos_rows<const CH: usize>(
    start_y: usize,
    row_count: usize,
    src_h: usize,
    dst_h: usize,
    src_stride: usize,
    dst_stride: usize,
    src_data: &[u8],
    x_taps: &[LanczosTap],
    dst_data: &mut [u8],
) {
    for local_y in 0..row_count {
        let dy = start_y + local_y;
        let src_row = ((dy as f64 + 0.5) * (src_h as f64) / (dst_h as f64)) - 0.5;
        let y_tap = lanczos_taps(src_row, src_h);
        let rows = [
            &src_data[y_tap.idx[0] * src_stride..],
            &src_data[y_tap.idx[1] * src_stride..],
            &src_data[y_tap.idx[2] * src_stride..],
            &src_data[y_tap.idx[3] * src_stride..],
            &src_data[y_tap.idx[4] * src_stride..],
            &src_data[y_tap.idx[5] * src_stride..],
        ];
        let d_off = local_y * dst_stride;

        for (dx, tap) in x_taps.iter().enumerate() {
            let dp = d_off + dx * CH;
            let xi = [
                tap.idx[0] * CH,
                tap.idx[1] * CH,
                tap.idx[2] * CH,
                tap.idx[3] * CH,
                tap.idx[4] * CH,
                tap.idx[5] * CH,
            ];
            for c in 0..CH {
                let mut acc = 0.0_f64;
                for (j, row) in rows.iter().enumerate() {
                    let row_val = tap.w[0] * f64::from(row[xi[0] + c])
                        + tap.w[1] * f64::from(row[xi[1] + c])
                        + tap.w[2] * f64::from(row[xi[2] + c])
                        + tap.w[3] * f64::from(row[xi[3] + c])
                        + tap.w[4] * f64::from(row[xi[4] + c])
                        + tap.w[5] * f64::from(row[xi[5] + c]);
                    acc += y_tap.w[j] * row_val;
                }
                dst_data[dp + c] = acc.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
#[inline]
fn lanczos_taps(pos: f64, len: usize) -> LanczosTap {
    let clamped = pos.clamp(0.0, (len - 1) as f64);
    let base = clamped.floor();
    let f = clamped - base;
    let base_i = base as isize;
    let max_i = isize::try_from(len - 1).unwrap_or(isize::MAX);

    let mut idx = [0_usize; 6];
    let mut w = [0.0_f64; 6];
    let mut sum = 0.0_f64;
    for (n, k) in (-2_isize..=3).enumerate() {
        let clamped_i = (base_i + k).clamp(0, max_i);
        #[allow(clippy::cast_sign_loss)]
        {
            idx[n] = clamped_i as usize;
        }
        let weight = lanczos3_weight((k as f64) - f);
        w[n] = weight;
        sum += weight;
    }
    if sum.abs() > 1e-12 {
        for val in &mut w {
            *val /= sum;
        }
    }
    LanczosTap { idx, w }
}

#[inline]
fn lanczos3_weight(t: f64) -> f64 {
    let x = t.abs();
    if x < 1e-12 {
        1.0
    } else if x < 3.0 {
        let px = std::f64::consts::PI * x;
        let px3 = px / 3.0;
        (px.sin() / px) * (px3.sin() / px3)
    } else {
        0.0
    }
}

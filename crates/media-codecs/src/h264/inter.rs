//! H.264 inter prediction: quarter-pel luma (6-tap Wiener) and eighth-pel chroma
//! motion compensation (ITU-T H.264 §8.4.2).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]

use media_video::VideoFrame;

/// Samples a clamped pixel from `plane` at signed coordinates `(x, y)`.
#[inline]
fn sample_clamped(
    data: &[u8],
    stride: usize,
    width: isize,
    height: isize,
    x: isize,
    y: isize,
) -> i32 {
    let cx = x.clamp(0, width - 1) as usize;
    let cy = y.clamp(0, height - 1) as usize;
    i32::from(data[cy * stride + cx])
}

/// 6-tap H.264 half-pel FIR filter `[1, -5, 20, 20, -5, 1]`.
#[inline]
fn six_tap(p0: i32, p1: i32, p2: i32, p3: i32, p4: i32, p5: i32) -> i32 {
    p0 - 5 * p1 + 20 * p2 + 20 * p3 - 5 * p4 + p5
}

/// Performs quarter-pel luma motion compensation for a `bw x bh` block at
/// integer destination `(dst_x, dst_y)` using quarter-pel motion vector `(mv_x, mv_y)`.
pub fn mc_luma_block(
    ref_frame: &VideoFrame,
    dst_x: isize,
    dst_y: isize,
    bw: usize,
    bh: usize,
    mv_x: i32,
    mv_y: i32,
    out: &mut [u8],
) {
    let plane = &ref_frame.buffer.planes()[0];
    mc_luma_plane(
        plane.data(),
        plane.stride(),
        ref_frame.width as usize,
        ref_frame.height as usize,
        dst_x,
        dst_y,
        bw,
        bh,
        mv_x,
        mv_y,
        out,
    );
}

/// Performs quarter-pel luma motion compensation directly from a raw luma plane slice.
pub(crate) fn mc_luma_plane(
    data: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    dst_x: isize,
    dst_y: isize,
    bw: usize,
    bh: usize,
    mv_x: i32,
    mv_y: i32,
    out: &mut [u8],
) {
    let w = width as isize;
    let h = height as isize;

    let int_x = dst_x + isize::try_from(mv_x.div_euclid(4)).unwrap_or(0);
    let int_y = dst_y + isize::try_from(mv_y.div_euclid(4)).unwrap_or(0);
    let frac_x = mv_x.rem_euclid(4);
    let frac_y = mv_y.rem_euclid(4);

    // Fast interior path: zero boundary clamping and separable 2D half-pel caching.
    if bw <= 16
        && bh <= 16
        && int_x >= 2
        && int_y >= 2
        && int_x + (bw as isize) + 3 < w
        && int_y + (bh as isize) + 3 < h
    {
        let ux = int_x as usize;
        let uy = int_y as usize;
        if frac_x == 0 && frac_y == 0 {
            for r in 0..bh {
                let s_off = (uy + r) * stride + ux;
                out[r * bw..(r + 1) * bw].copy_from_slice(&data[s_off..s_off + bw]);
            }
            return;
        }
        if frac_y == 0 {
            for r in 0..bh {
                let row = &data[(uy + r) * stride..];
                for c in 0..bw {
                    let x = ux + c;
                    let h_raw = six_tap(
                        i32::from(row[x - 2]),
                        i32::from(row[x - 1]),
                        i32::from(row[x]),
                        i32::from(row[x + 1]),
                        i32::from(row[x + 2]),
                        i32::from(row[x + 3]),
                    );
                    let b = ((h_raw + 16) >> 5).clamp(0, 255);
                    out[r * bw + c] = match frac_x {
                        2 => b as u8,
                        1 => ((i32::from(row[x]) + b + 1) >> 1) as u8,
                        _ => ((i32::from(row[x + 1]) + b + 1) >> 1) as u8,
                    };
                }
            }
            return;
        }
        if frac_x == 0 {
            for r in 0..bh {
                let y = uy + r;
                for c in 0..bw {
                    let x = ux + c;
                    let base = y * stride + x;
                    let v_raw = six_tap(
                        i32::from(data[base - 2 * stride]),
                        i32::from(data[base - stride]),
                        i32::from(data[base]),
                        i32::from(data[base + stride]),
                        i32::from(data[base + 2 * stride]),
                        i32::from(data[base + 3 * stride]),
                    );
                    let hv = ((v_raw + 16) >> 5).clamp(0, 255);
                    out[r * bw + c] = match frac_y {
                        2 => hv as u8,
                        1 => ((i32::from(data[base]) + hv + 1) >> 1) as u8,
                        _ => ((i32::from(data[base + stride]) + hv + 1) >> 1) as u8,
                    };
                }
            }
            return;
        }

        // 2D quarter-pel interior: precompute vertical half-pels for `c in -2..bw+3` once per row.
        let vw = bw + 5;
        let mut vert_row = [0_i32; 22];
        for r in 0..bh {
            let y = uy + r;
            let row_base = y * stride;
            for (vc, slot) in vert_row.iter_mut().enumerate().take(vw) {
                let x = ux + vc - 2;
                let base = row_base + x;
                *slot = six_tap(
                    i32::from(data[base - 2 * stride]),
                    i32::from(data[base - stride]),
                    i32::from(data[base]),
                    i32::from(data[base + stride]),
                    i32::from(data[base + 2 * stride]),
                    i32::from(data[base + 3 * stride]),
                );
            }
            let row = &data[row_base..];
            let next_row = &data[row_base + stride..];
            for c in 0..bw {
                let x = ux + c;
                let j_raw = six_tap(
                    vert_row[c],
                    vert_row[c + 1],
                    vert_row[c + 2],
                    vert_row[c + 3],
                    vert_row[c + 4],
                    vert_row[c + 5],
                );
                let j = ((j_raw + 512) >> 10).clamp(0, 255);
                let val = match (frac_x, frac_y) {
                    (2, 2) => j,
                    (1, 2) => (((vert_row[c + 2] + 16) >> 5).clamp(0, 255) + j + 1) >> 1,
                    (3, 2) => (((vert_row[c + 3] + 16) >> 5).clamp(0, 255) + j + 1) >> 1,
                    (2, 1) => {
                        let b_raw = six_tap(
                            i32::from(row[x - 2]),
                            i32::from(row[x - 1]),
                            i32::from(row[x]),
                            i32::from(row[x + 1]),
                            i32::from(row[x + 2]),
                            i32::from(row[x + 3]),
                        );
                        (((b_raw + 16) >> 5).clamp(0, 255) + j + 1) >> 1
                    }
                    (2, 3) => {
                        let b_raw = six_tap(
                            i32::from(next_row[x - 2]),
                            i32::from(next_row[x - 1]),
                            i32::from(next_row[x]),
                            i32::from(next_row[x + 1]),
                            i32::from(next_row[x + 2]),
                            i32::from(next_row[x + 3]),
                        );
                        (((b_raw + 16) >> 5).clamp(0, 255) + j + 1) >> 1
                    }
                    (1, 1) => {
                        let b_raw = six_tap(
                            i32::from(row[x - 2]),
                            i32::from(row[x - 1]),
                            i32::from(row[x]),
                            i32::from(row[x + 1]),
                            i32::from(row[x + 2]),
                            i32::from(row[x + 3]),
                        );
                        let b = ((b_raw + 16) >> 5).clamp(0, 255);
                        let hv = ((vert_row[c + 2] + 16) >> 5).clamp(0, 255);
                        (b + hv + 1) >> 1
                    }
                    (3, 1) => {
                        let b_raw = six_tap(
                            i32::from(row[x - 2]),
                            i32::from(row[x - 1]),
                            i32::from(row[x]),
                            i32::from(row[x + 1]),
                            i32::from(row[x + 2]),
                            i32::from(row[x + 3]),
                        );
                        let b = ((b_raw + 16) >> 5).clamp(0, 255);
                        let hv = ((vert_row[c + 3] + 16) >> 5).clamp(0, 255);
                        (b + hv + 1) >> 1
                    }
                    (1, 3) => {
                        let b_raw = six_tap(
                            i32::from(next_row[x - 2]),
                            i32::from(next_row[x - 1]),
                            i32::from(next_row[x]),
                            i32::from(next_row[x + 1]),
                            i32::from(next_row[x + 2]),
                            i32::from(next_row[x + 3]),
                        );
                        let b = ((b_raw + 16) >> 5).clamp(0, 255);
                        let hv = ((vert_row[c + 2] + 16) >> 5).clamp(0, 255);
                        (b + hv + 1) >> 1
                    }
                    _ => {
                        let b_raw = six_tap(
                            i32::from(next_row[x - 2]),
                            i32::from(next_row[x - 1]),
                            i32::from(next_row[x]),
                            i32::from(next_row[x + 1]),
                            i32::from(next_row[x + 2]),
                            i32::from(next_row[x + 3]),
                        );
                        let b = ((b_raw + 16) >> 5).clamp(0, 255);
                        let hv = ((vert_row[c + 3] + 16) >> 5).clamp(0, 255);
                        (b + hv + 1) >> 1
                    }
                };
                out[r * bw + c] = val as u8;
            }
        }
        return;
    }

    if frac_x == 0 && frac_y == 0 {
        for r in 0..bh {
            let ry = int_y + (r as isize);
            for c in 0..bw {
                let rx = int_x + (c as isize);
                out[r * bw + c] = sample_clamped(data, stride, w, h, rx, ry) as u8;
            }
        }
        return;
    }

    let horiz_half = |x: isize, y: isize| -> i32 {
        six_tap(
            sample_clamped(data, stride, w, h, x - 2, y),
            sample_clamped(data, stride, w, h, x - 1, y),
            sample_clamped(data, stride, w, h, x, y),
            sample_clamped(data, stride, w, h, x + 1, y),
            sample_clamped(data, stride, w, h, x + 2, y),
            sample_clamped(data, stride, w, h, x + 3, y),
        )
    };

    let vert_half = |x: isize, y: isize| -> i32 {
        six_tap(
            sample_clamped(data, stride, w, h, x, y - 2),
            sample_clamped(data, stride, w, h, x, y - 1),
            sample_clamped(data, stride, w, h, x, y),
            sample_clamped(data, stride, w, h, x, y + 1),
            sample_clamped(data, stride, w, h, x, y + 2),
            sample_clamped(data, stride, w, h, x, y + 3),
        )
    };

    for r in 0..bh {
        let ry = int_y + (r as isize);
        for c in 0..bw {
            let rx = int_x + (c as isize);
            let val = match (frac_x, frac_y) {
                (2, 0) => ((horiz_half(rx, ry) + 16) >> 5).clamp(0, 255),
                (1, 0) => {
                    let g = sample_clamped(data, stride, w, h, rx, ry);
                    let b = ((horiz_half(rx, ry) + 16) >> 5).clamp(0, 255);
                    (g + b + 1) >> 1
                }
                (3, 0) => {
                    let h1 = sample_clamped(data, stride, w, h, rx + 1, ry);
                    let b = ((horiz_half(rx, ry) + 16) >> 5).clamp(0, 255);
                    (h1 + b + 1) >> 1
                }
                (0, 2) => ((vert_half(rx, ry) + 16) >> 5).clamp(0, 255),
                (0, 1) => {
                    let g = sample_clamped(data, stride, w, h, rx, ry);
                    let h_val = ((vert_half(rx, ry) + 16) >> 5).clamp(0, 255);
                    (g + h_val + 1) >> 1
                }
                (0, 3) => {
                    let m = sample_clamped(data, stride, w, h, rx, ry + 1);
                    let h_val = ((vert_half(rx, ry) + 16) >> 5).clamp(0, 255);
                    (m + h_val + 1) >> 1
                }
                _ => {
                    let j_raw = six_tap(
                        vert_half(rx - 2, ry),
                        vert_half(rx - 1, ry),
                        vert_half(rx, ry),
                        vert_half(rx + 1, ry),
                        vert_half(rx + 2, ry),
                        vert_half(rx + 3, ry),
                    );
                    let j = ((j_raw + 512) >> 10).clamp(0, 255);
                    match (frac_x, frac_y) {
                        (2, 2) => j,
                        (1, 2) => (((vert_half(rx, ry) + 16) >> 5).clamp(0, 255) + j + 1) >> 1,
                        (3, 2) => (((vert_half(rx + 1, ry) + 16) >> 5).clamp(0, 255) + j + 1) >> 1,
                        (2, 1) => (((horiz_half(rx, ry) + 16) >> 5).clamp(0, 255) + j + 1) >> 1,
                        (2, 3) => (((horiz_half(rx, ry + 1) + 16) >> 5).clamp(0, 255) + j + 1) >> 1,
                        (1, 1) => {
                            let b = ((horiz_half(rx, ry) + 16) >> 5).clamp(0, 255);
                            let hv = ((vert_half(rx, ry) + 16) >> 5).clamp(0, 255);
                            (b + hv + 1) >> 1
                        }
                        (3, 1) => {
                            let b = ((horiz_half(rx, ry) + 16) >> 5).clamp(0, 255);
                            let hv = ((vert_half(rx + 1, ry) + 16) >> 5).clamp(0, 255);
                            (b + hv + 1) >> 1
                        }
                        (1, 3) => {
                            let b = ((horiz_half(rx, ry + 1) + 16) >> 5).clamp(0, 255);
                            let hv = ((vert_half(rx, ry) + 16) >> 5).clamp(0, 255);
                            (b + hv + 1) >> 1
                        }
                        _ => {
                            let b = ((horiz_half(rx, ry + 1) + 16) >> 5).clamp(0, 255);
                            let hv = ((vert_half(rx + 1, ry) + 16) >> 5).clamp(0, 255);
                            (b + hv + 1) >> 1
                        }
                    }
                }
            };
            out[r * bw + c] = val as u8;
        }
    }
}

/// Performs eighth-pel bilinear chroma motion compensation on plane `plane_idx` (`1` or `2`).
pub fn mc_chroma_block(
    ref_frame: &VideoFrame,
    plane_idx: usize,
    dst_x: isize,
    dst_y: isize,
    bw: usize,
    bh: usize,
    mv_x: i32,
    mv_y: i32,
    out: &mut [u8],
) {
    let plane = &ref_frame.buffer.planes()[plane_idx];
    mc_chroma_plane(
        plane.data(),
        plane.stride(),
        ref_frame.width.div_ceil(2) as usize,
        ref_frame.height.div_ceil(2) as usize,
        dst_x,
        dst_y,
        bw,
        bh,
        mv_x,
        mv_y,
        out,
    );
}

/// Performs eighth-pel chroma motion compensation directly from a raw chroma plane slice.
pub(crate) fn mc_chroma_plane(
    data: &[u8],
    stride: usize,
    chroma_width: usize,
    chroma_height: usize,
    dst_x: isize,
    dst_y: isize,
    bw: usize,
    bh: usize,
    mv_x: i32,
    mv_y: i32,
    out: &mut [u8],
) {
    let chroma_w = chroma_width as isize;
    let chroma_h = chroma_height as isize;

    let int_x = dst_x + isize::try_from(mv_x.div_euclid(8)).unwrap_or(0);
    let int_y = dst_y + isize::try_from(mv_y.div_euclid(8)).unwrap_or(0);
    let dx = mv_x.rem_euclid(8);
    let dy = mv_y.rem_euclid(8);

    if int_x >= 0
        && int_y >= 0
        && int_x + (bw as isize) < chroma_w
        && int_y + (bh as isize) < chroma_h
    {
        let ux = int_x as usize;
        let uy = int_y as usize;
        if dx == 0 && dy == 0 {
            for r in 0..bh {
                let s_off = (uy + r) * stride + ux;
                out[r * bw..(r + 1) * bw].copy_from_slice(&data[s_off..s_off + bw]);
            }
            return;
        }
        let w00 = (8 - dx) * (8 - dy);
        let w10 = dx * (8 - dy);
        let w01 = (8 - dx) * dy;
        let w11 = dx * dy;
        for r in 0..bh {
            let row0 = &data[(uy + r) * stride + ux..];
            let row1 = &data[(uy + r + 1) * stride + ux..];
            for c in 0..bw {
                let a = i32::from(row0[c]);
                let b = i32::from(row0[c + 1]);
                let c_val = i32::from(row1[c]);
                let d = i32::from(row1[c + 1]);
                let val = (w00 * a + w10 * b + w01 * c_val + w11 * d + 32) >> 6;
                out[r * bw + c] = val as u8;
            }
        }
        return;
    }

    let w00 = (8 - dx) * (8 - dy);
    let w10 = dx * (8 - dy);
    let w01 = (8 - dx) * dy;
    let w11 = dx * dy;
    for r in 0..bh {
        let ry = int_y + (r as isize);
        for c in 0..bw {
            let rx = int_x + (c as isize);
            let a = sample_clamped(data, stride, chroma_w, chroma_h, rx, ry);
            let b = sample_clamped(data, stride, chroma_w, chroma_h, rx + 1, ry);
            let c_val = sample_clamped(data, stride, chroma_w, chroma_h, rx, ry + 1);
            let d = sample_clamped(data, stride, chroma_w, chroma_h, rx + 1, ry + 1);
            let val = (w00 * a + w10 * b + w01 * c_val + w11 * d + 32) >> 6;
            out[r * bw + c] = val.clamp(0, 255) as u8;
        }
    }
}

//! H.264 in-loop deblocking filter (ITU-T H.264 §8.7).
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use media_video::VideoFrame;

/// ITU-T H.264 Table 8-16: `alpha` threshold indexed by `indexA` (`0..=51`).
#[rustfmt::skip]
const ALPHA_TAB: [i32; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    4, 4, 5, 6, 7, 8, 9, 10, 12, 13, 15, 17, 20, 22, 25, 28,
    32, 36, 40, 45, 50, 56, 63, 71, 80, 90, 101, 113, 127, 144, 162, 182,
    203, 226, 255, 255,
];

/// ITU-T H.264 Table 8-16: `beta` threshold indexed by `indexB` (`0..=51`).
#[rustfmt::skip]
const BETA_TAB: [i32; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 6, 6, 7, 7, 8, 8,
    9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15, 16, 16,
    17, 17, 18, 18,
];

/// ITU-T H.264 Table 8-17: `tC0` indexed by `[indexA][bS - 1]` for `bS` in `1..=3`.
#[rustfmt::skip]
const TC0_TAB: [[i32; 3]; 52] = [
    [0,0,0], [0,0,0], [0,0,0], [0,0,0], [0,0,0], [0,0,0], [0,0,0], [0,0,0],
    [0,0,0], [0,0,0], [0,0,0], [0,0,0], [0,0,0], [0,0,0], [0,0,0], [0,0,0],
    [0,0,0], [0,0,1], [0,0,1], [0,0,1], [0,0,1], [0,1,1], [0,1,1], [1,1,1],
    [1,1,1], [1,1,1], [1,1,1], [1,1,2], [1,1,2], [1,1,2], [1,1,2], [1,2,3],
    [1,2,3], [2,2,3], [2,2,4], [2,3,4], [2,3,4], [3,3,5], [3,4,6], [3,4,6],
    [4,5,7], [4,5,8], [4,6,9], [5,7,10], [6,8,11], [6,8,13], [7,10,14], [8,11,16],
    [9,12,18], [10,13,20], [11,15,23], [13,17,25],
];

/// Applies the H.264 in-loop deblocking filter across all macroblocks of `frame`.
///
/// `mb_qps` and `mb_is_intra` must have length `mb_w * mb_h`.
pub fn deblock_frame(
    frame: &mut VideoFrame,
    mb_w: usize,
    mb_h: usize,
    mb_qps: &[u8],
    mb_is_intra: &[bool],
) {
    if mb_qps.len() < mb_w * mb_h || mb_is_intra.len() < mb_w * mb_h {
        return;
    }

    let plane = &mut frame.buffer.planes_mut()[0];
    let stride = plane.stride();
    let data = plane.data_mut();

    for mb_y in 0..mb_h {
        for mb_x in 0..mb_w {
            let mb_idx = mb_y * mb_w + mb_x;
            let qp = usize::from(mb_qps[mb_idx].min(51));
            let intra = mb_is_intra[mb_idx];

            // Vertical edges (left boundary + 3 internal 4-px edges)
            for edge_x in 0..4 {
                if mb_x == 0 && edge_x == 0 {
                    continue;
                }
                let bs = if edge_x == 0 && (intra || mb_is_intra[mb_idx - 1]) {
                    4
                } else if intra {
                    3
                } else {
                    1
                };
                let avg_qp = if edge_x == 0 {
                    (qp + usize::from(mb_qps[mb_idx - 1].min(51)) + 1) >> 1
                } else {
                    qp
                };
                filter_luma_vertical_edge(
                    data,
                    stride,
                    mb_x * 16 + edge_x * 4,
                    mb_y * 16,
                    avg_qp,
                    bs,
                );
            }

            // Horizontal edges (top boundary + 3 internal 4-px edges)
            for edge_y in 0..4 {
                if mb_y == 0 && edge_y == 0 {
                    continue;
                }
                let bs = if edge_y == 0 && (intra || mb_is_intra[mb_idx - mb_w]) {
                    4
                } else if intra {
                    3
                } else {
                    1
                };
                let avg_qp = if edge_y == 0 {
                    (qp + usize::from(mb_qps[mb_idx - mb_w].min(51)) + 1) >> 1
                } else {
                    qp
                };
                filter_luma_horizontal_edge(
                    data,
                    stride,
                    mb_x * 16,
                    mb_y * 16 + edge_y * 4,
                    avg_qp,
                    bs,
                );
            }
        }
    }
}

fn filter_luma_vertical_edge(
    data: &mut [u8],
    stride: usize,
    edge_x: usize,
    y0: usize,
    qp: usize,
    bs: u8,
) {
    let alpha = ALPHA_TAB[qp];
    let beta = BETA_TAB[qp];
    if alpha == 0 || beta == 0 {
        return;
    }

    if bs == 4 {
        let small_alpha = (alpha >> 2) + 2;
        for r in 0..16 {
            let base = (y0 + r) * stride + edge_x - 3;
            let px = &mut data[base..base + 6];
            let p2 = i32::from(px[0]);
            let p1 = i32::from(px[1]);
            let p0 = i32::from(px[2]);
            let q0 = i32::from(px[3]);
            let q1 = i32::from(px[4]);
            let q2 = i32::from(px[5]);

            if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
                continue;
            }

            let ap = (p2 - p0).abs() < beta;
            let aq = (q2 - q0).abs() < beta;
            let small_gap = (p0 - q0).abs() < small_alpha;

            if ap && small_gap {
                px[2] = ((p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3) as u8;
                px[1] = ((p2 + p1 + p0 + q0 + 2) >> 2) as u8;
            } else {
                px[2] = ((2 * p1 + p0 + q1 + 2) >> 2) as u8;
            }

            if aq && small_gap {
                px[3] = ((p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3) as u8;
                px[4] = ((p0 + q0 + q1 + q2 + 2) >> 2) as u8;
            } else {
                px[3] = ((2 * q1 + q0 + p1 + 2) >> 2) as u8;
            }
        }
    } else {
        let tc = TC0_TAB[qp][usize::from(bs - 1)] + 1;
        for r in 0..16 {
            let base = (y0 + r) * stride + edge_x - 2;
            let px = &mut data[base..base + 4];
            let p1 = i32::from(px[0]);
            let p0 = i32::from(px[1]);
            let q0 = i32::from(px[2]);
            let q1 = i32::from(px[3]);

            if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
                continue;
            }

            let delta = (((q0 - p0) << 2) + (p1 - q1) + 4) >> 3;
            let clamped = delta.clamp(-tc, tc);
            px[1] = (p0 + clamped).clamp(0, 255) as u8;
            px[2] = (q0 - clamped).clamp(0, 255) as u8;
        }
    }
}

fn filter_luma_horizontal_edge(
    data: &mut [u8],
    stride: usize,
    x0: usize,
    edge_y: usize,
    qp: usize,
    bs: u8,
) {
    let alpha = ALPHA_TAB[qp];
    let beta = BETA_TAB[qp];
    if alpha == 0 || beta == 0 {
        return;
    }

    if bs == 4 {
        let small_alpha = (alpha >> 2) + 2;
        for c in 0..16 {
            let col = x0 + c;
            let p1 = i32::from(data[(edge_y - 2) * stride + col]);
            let p0 = i32::from(data[(edge_y - 1) * stride + col]);
            let q0 = i32::from(data[edge_y * stride + col]);
            let q1 = i32::from(data[(edge_y + 1) * stride + col]);

            if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
                continue;
            }

            let p2 = i32::from(data[(edge_y - 3) * stride + col]);
            let q2 = i32::from(data[(edge_y + 2) * stride + col]);
            let ap = (p2 - p0).abs() < beta;
            let aq = (q2 - q0).abs() < beta;
            let small_gap = (p0 - q0).abs() < small_alpha;

            if ap && small_gap {
                data[(edge_y - 1) * stride + col] =
                    ((p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3) as u8;
                data[(edge_y - 2) * stride + col] = ((p2 + p1 + p0 + q0 + 2) >> 2) as u8;
            } else {
                data[(edge_y - 1) * stride + col] = ((2 * p1 + p0 + q1 + 2) >> 2) as u8;
            }

            if aq && small_gap {
                data[edge_y * stride + col] = ((p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3) as u8;
                data[(edge_y + 1) * stride + col] = ((p0 + q0 + q1 + q2 + 2) >> 2) as u8;
            } else {
                data[edge_y * stride + col] = ((2 * q1 + q0 + p1 + 2) >> 2) as u8;
            }
        }
    } else {
        let tc = TC0_TAB[qp][usize::from(bs - 1)] + 1;
        let row_m2 = (edge_y - 2) * stride + x0;
        let row_m1 = (edge_y - 1) * stride + x0;
        let row_0 = edge_y * stride + x0;
        let row_next = (edge_y + 1) * stride + x0;
        for c in 0..16 {
            let p1 = i32::from(data[row_m2 + c]);
            let p0 = i32::from(data[row_m1 + c]);
            let q0 = i32::from(data[row_0 + c]);
            let q1 = i32::from(data[row_next + c]);

            if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
                continue;
            }

            let delta = (((q0 - p0) << 2) + (p1 - q1) + 4) >> 3;
            let clamped = delta.clamp(-tc, tc);
            data[row_m1 + c] = (p0 + clamped).clamp(0, 255) as u8;
            data[row_0 + c] = (q0 - clamped).clamp(0, 255) as u8;
        }
    }
}

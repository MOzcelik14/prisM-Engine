//! H.264 integer inverse transforms and dequantization (ITU-T H.264 §8.5).

/// ITU-T H.264 Table 8-13 `levelScale` base values for `qp % 6` (4x4).
/// Indexed by `[qp_rem][row_or_col_class]` where class 0 = even/even, 1 = odd/odd, 2 = mixed.
const LEVEL_SCALE_4X4: [[i32; 3]; 6] = [
    [10, 16, 13],
    [11, 18, 14],
    [13, 20, 16],
    [14, 23, 18],
    [16, 25, 20],
    [18, 29, 23],
];

#[inline]
const fn scale_coeff_with_pivot(val: i32, level_scale: i32, qp_per: usize, pivot: usize) -> i32 {
    let prod = val * level_scale;
    if qp_per >= pivot {
        prod << (qp_per - pivot)
    } else {
        let down = pivot - qp_per;
        (prod + (1 << (down - 1))) >> down
    }
}

/// Performs inverse quantization on a 4x4 residual coefficient block in-place using flat scaling (`16`).
///
/// If `skip_dc` is `true` (used for `I_16x16` luma AC blocks where DC was
/// scaled separately via Hadamard), `coeffs[0]` is left untouched.
#[inline]
pub fn dequant_4x4(coeffs: &mut [i32; 16], qp: u8, skip_dc: bool) {
    dequant_4x4_scaled(coeffs, qp, skip_dc, &[16; 16]);
}

/// Performs inverse quantization on a 4x4 residual coefficient block using a raster-order
/// `weight_scale` matrix (ITU-T H.264 §8.5.9 / §8.5.12.1).
#[inline]
pub fn dequant_4x4_scaled(coeffs: &mut [i32; 16], qp: u8, skip_dc: bool, weight_scale: &[u8; 16]) {
    let qp_clamped = qp.min(51);
    let qp_per = usize::from(qp_clamped / 6);
    let qp_rem = usize::from(qp_clamped % 6);

    for (idx, coeff) in coeffs.iter_mut().enumerate() {
        if skip_dc && idx == 0 {
            continue;
        }
        let r = idx / 4;
        let c = idx % 4;
        let class = match (r & 1, c & 1) {
            (0, 0) => 0,
            (1, 1) => 1,
            _ => 2,
        };
        let level_scale = LEVEL_SCALE_4X4[qp_rem][class] * i32::from(weight_scale[idx]);
        *coeff = scale_coeff_with_pivot(*coeff, level_scale, qp_per, 4);
    }
}

/// Dequantizes a 2x2 chroma DC block after Hadamard transform (ITU-T H.264 §8.5.8).
pub fn dequant_chroma_dc(dc: &mut [i32; 4], qp: u8) {
    let qp_clamped = qp.min(51);
    let qp_per = usize::from(qp_clamped / 6);
    let qp_rem = usize::from(qp_clamped % 6);
    let scale = LEVEL_SCALE_4X4[qp_rem][0];
    for coeff in dc.iter_mut() {
        *coeff = (*coeff * scale) << qp_per;
    }
}

/// Dequantizes and normalizes a 4x4 `I_16x16` luma DC block after Hadamard transform using
/// `weight_scale_dc` (`WeightScale4x4(0, 0)`) per ITU-T H.264 §8.5.10 Eq. (8-334)/(8-335).
pub fn dequant_luma_dc_scaled(dc: &mut [i32; 16], qp: u8, weight_scale_dc: u8) {
    let qp_clamped = qp.min(51);
    let qp_per = usize::from(qp_clamped / 6);
    let qp_rem = usize::from(qp_clamped % 6);
    let level_scale = LEVEL_SCALE_4X4[qp_rem][0] * i32::from(weight_scale_dc);
    for coeff in dc.iter_mut() {
        *coeff = scale_coeff_with_pivot(*coeff, level_scale, qp_per, 6);
    }
}

/// Dequantizes and normalizes a 2x2 chroma DC block after Hadamard transform using
/// `weight_scale_dc` (`WeightScale4x4(0, 0)`) per ITU-T H.264 §8.5.11 Eq. (8-338).
///
/// The returned values already incorporate the final `>> 5` division and must not be
/// shifted right again before `idct_4x4`.
pub fn dequant_chroma_dc_scaled(dc: &mut [i32; 4], qp: u8, weight_scale_dc: u8) {
    let qp_clamped = qp.min(51);
    let qp_per = usize::from(qp_clamped / 6);
    let qp_rem = usize::from(qp_clamped % 6);
    let level_scale = LEVEL_SCALE_4X4[qp_rem][0] * i32::from(weight_scale_dc);
    for coeff in dc.iter_mut() {
        *coeff = ((*coeff * level_scale) << qp_per) >> 5;
    }
}

/// Performs the exact ITU-T H.264 §8.5.12 4x4 inverse integer transform.
///
/// Input `coeffs` is in row-major order; `out` receives the spatial residual
/// values normalized by `(val + 32) >> 6`.
#[inline]
pub fn idct_4x4(coeffs: &[i32; 16], out: &mut [i32; 16]) {
    if coeffs[1..].iter().all(|&c| c == 0) {
        out.fill((coeffs[0] + 32) >> 6);
        return;
    }
    let mut tmp = [0_i32; 16];

    // Horizontal 1D inverse transform
    for row in 0..4 {
        let i = row * 4;
        let e0 = coeffs[i] + coeffs[i + 2];
        let e1 = coeffs[i] - coeffs[i + 2];
        let e2 = (coeffs[i + 1] >> 1) - coeffs[i + 3];
        let e3 = coeffs[i + 1] + (coeffs[i + 3] >> 1);

        tmp[i] = e0 + e3;
        tmp[i + 1] = e1 + e2;
        tmp[i + 2] = e1 - e2;
        tmp[i + 3] = e0 - e3;
    }

    // Vertical 1D inverse transform + normalization
    for col in 0..4 {
        let f0 = tmp[col] + tmp[8 + col];
        let f1 = tmp[col] - tmp[8 + col];
        let f2 = (tmp[4 + col] >> 1) - tmp[12 + col];
        let f3 = tmp[4 + col] + (tmp[12 + col] >> 1);

        out[col] = (f0 + f3 + 32) >> 6;
        out[4 + col] = (f1 + f2 + 32) >> 6;
        out[8 + col] = (f1 - f2 + 32) >> 6;
        out[12 + col] = (f0 - f3 + 32) >> 6;
    }
}

/// Performs the 4x4 Hadamard inverse transform for `I_16x16` luma DC coefficients
/// (ITU-T H.264 §8.5.10).
pub fn hadamard_4x4(dc: &[i32; 16]) -> [i32; 16] {
    let mut tmp = [0_i32; 16];
    let mut out = [0_i32; 16];

    for row in 0..4 {
        let i = row * 4;
        let s0 = dc[i] + dc[i + 2];
        let s1 = dc[i] - dc[i + 2];
        let s2 = dc[i + 1] - dc[i + 3];
        let s3 = dc[i + 1] + dc[i + 3];

        tmp[i] = s0 + s3;
        tmp[i + 1] = s1 + s2;
        tmp[i + 2] = s1 - s2;
        tmp[i + 3] = s0 - s3;
    }

    for col in 0..4 {
        let s0 = tmp[col] + tmp[8 + col];
        let s1 = tmp[col] - tmp[8 + col];
        let s2 = tmp[4 + col] - tmp[12 + col];
        let s3 = tmp[4 + col] + tmp[12 + col];

        out[col] = s0 + s3;
        out[4 + col] = s1 + s2;
        out[8 + col] = s1 - s2;
        out[12 + col] = s0 - s3;
    }

    out
}

/// Performs the 2x2 Hadamard inverse transform for 4:2:0 chroma DC coefficients
/// (ITU-T H.264 §8.5.11).
pub fn hadamard_2x2(dc: &[i32; 4]) -> [i32; 4] {
    let s0 = dc[0] + dc[2];
    let s1 = dc[0] - dc[2];
    let s2 = dc[1] + dc[3];
    let s3 = dc[1] - dc[3];
    [s0 + s2, s0 - s2, s1 + s3, s1 - s3]
}

/// ITU-T H.264 Table 8-15 8x8 frame zig-zag scan order (`0..64` -> row-major index `r * 8 + c`).
pub const ZIGZAG_8X8: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// ITU-T H.264 Table 8-14 `v8x8` base scaling matrix (`qp % 6`, indexed `[qp_rem][row % 4][col % 4]`).
const LEVEL_SCALE_8X8_V: [[[i32; 4]; 4]; 6] = [
    [
        [20, 19, 25, 19],
        [19, 18, 24, 18],
        [25, 24, 32, 24],
        [19, 18, 24, 18],
    ],
    [
        [22, 21, 28, 21],
        [21, 19, 26, 19],
        [28, 26, 35, 26],
        [21, 19, 26, 19],
    ],
    [
        [26, 24, 33, 24],
        [24, 23, 31, 23],
        [33, 31, 42, 31],
        [24, 23, 31, 23],
    ],
    [
        [28, 26, 35, 26],
        [26, 25, 33, 25],
        [35, 33, 45, 33],
        [26, 25, 33, 25],
    ],
    [
        [32, 30, 40, 30],
        [30, 28, 38, 28],
        [40, 38, 51, 38],
        [30, 28, 38, 28],
    ],
    [
        [36, 34, 46, 34],
        [34, 32, 43, 32],
        [46, 43, 58, 43],
        [34, 32, 43, 32],
    ],
];

/// Performs inverse quantization on an 8x8 luma residual block in-place (ITU-T H.264 §8.5.9).
///
/// Uses default flat `weightScale8x8 = 16` scaling matrix.
pub fn dequant_8x8(coeffs: &mut [i32; 64], qp: u8) {
    dequant_8x8_scaled(coeffs, qp, &[16; 64]);
}

/// Performs inverse quantization on an 8x8 luma residual block using a raster-order
/// `weight_scale` matrix (ITU-T H.264 §8.5.9 / §8.5.12.2).
pub fn dequant_8x8_scaled(coeffs: &mut [i32; 64], qp: u8, weight_scale: &[u8; 64]) {
    let qp_clamped = qp.min(51);
    let qp_per = usize::from(qp_clamped / 6);
    let qp_rem = usize::from(qp_clamped % 6);

    for (idx, coeff) in coeffs.iter_mut().enumerate() {
        let r = (idx / 8) % 4;
        let c = (idx % 8) % 4;
        let level_scale = LEVEL_SCALE_8X8_V[qp_rem][r][c] * i32::from(weight_scale[idx]);
        *coeff = scale_coeff_with_pivot(*coeff, level_scale, qp_per, 6);
    }
}

/// Performs the exact ITU-T H.264 §8.5.12.2 8x8 inverse integer transform.
///
/// Input `coeffs` is in row-major order; `out` receives the spatial residual
/// values normalized by `(val + 32) >> 6`.
pub fn idct_8x8(coeffs: &[i32; 64], out: &mut [i32; 64]) {
    let mut tmp = [0_i32; 64];

    for row in 0..8 {
        let base = row * 8;
        let e0 = coeffs[base] + coeffs[base + 4];
        let e1 = coeffs[base] - coeffs[base + 4];
        let e2 = coeffs[base + 6] - (coeffs[base + 2] >> 1);
        let e3 = coeffs[base + 2] + (coeffs[base + 6] >> 1);

        let g0 = e0 + e3;
        let g2 = e1 - e2;
        let g4 = e1 + e2;
        let g6 = e0 - e3;

        let f0 = -coeffs[base + 3] + coeffs[base + 5] - coeffs[base + 7] - (coeffs[base + 7] >> 1);
        let f1 = coeffs[base + 1] + coeffs[base + 7] - coeffs[base + 3] - (coeffs[base + 3] >> 1);
        let f2 = -coeffs[base + 1] + coeffs[base + 7] + coeffs[base + 5] + (coeffs[base + 5] >> 1);
        let f3 = coeffs[base + 3] + coeffs[base + 5] + coeffs[base + 1] + (coeffs[base + 1] >> 1);

        let g1 = f0 + (f3 >> 2);
        let g3 = f1 + (f2 >> 2);
        let g5 = f2 - (f1 >> 2);
        let g7 = f3 - (f0 >> 2);

        tmp[base] = g0 + g7;
        tmp[base + 1] = g2 - g5;
        tmp[base + 2] = g4 + g3;
        tmp[base + 3] = g6 + g1;
        tmp[base + 4] = g6 - g1;
        tmp[base + 5] = g4 - g3;
        tmp[base + 6] = g2 + g5;
        tmp[base + 7] = g0 - g7;
    }

    for col in 0..8 {
        let e0 = tmp[col] + tmp[4 * 8 + col];
        let e1 = tmp[col] - tmp[4 * 8 + col];
        let e2 = tmp[6 * 8 + col] - (tmp[2 * 8 + col] >> 1);
        let e3 = tmp[2 * 8 + col] + (tmp[6 * 8 + col] >> 1);

        let g0 = e0 + e3;
        let g2 = e1 - e2;
        let g4 = e1 + e2;
        let g6 = e0 - e3;

        let f0 = -tmp[3 * 8 + col] + tmp[5 * 8 + col] - tmp[7 * 8 + col] - (tmp[7 * 8 + col] >> 1);
        let f1 = tmp[8 + col] + tmp[7 * 8 + col] - tmp[3 * 8 + col] - (tmp[3 * 8 + col] >> 1);
        let f2 = -tmp[8 + col] + tmp[7 * 8 + col] + tmp[5 * 8 + col] + (tmp[5 * 8 + col] >> 1);
        let f3 = tmp[3 * 8 + col] + tmp[5 * 8 + col] + tmp[8 + col] + (tmp[8 + col] >> 1);

        let g1 = f0 + (f3 >> 2);
        let g3 = f1 + (f2 >> 2);
        let g5 = f2 - (f1 >> 2);
        let g7 = f3 - (f0 >> 2);

        out[col] = (g0 + g7 + 32) >> 6;
        out[8 + col] = (g2 - g5 + 32) >> 6;
        out[2 * 8 + col] = (g4 + g3 + 32) >> 6;
        out[3 * 8 + col] = (g6 + g1 + 32) >> 6;
        out[4 * 8 + col] = (g6 - g1 + 32) >> 6;
        out[5 * 8 + col] = (g4 - g3 + 32) >> 6;
        out[6 * 8 + col] = (g2 + g5 + 32) >> 6;
        out[7 * 8 + col] = (g0 - g7 + 32) >> 6;
    }
}

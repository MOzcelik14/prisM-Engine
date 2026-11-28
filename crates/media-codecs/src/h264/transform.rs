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

/// Performs inverse quantization on a 4x4 residual coefficient block in-place.
///
/// If `skip_dc` is `true` (used for `I_16x16` luma AC blocks where DC was
/// scaled separately via Hadamard), `coeffs[0]` is left untouched.
pub fn dequant_4x4(coeffs: &mut [i32; 16], qp: u8, skip_dc: bool) {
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
        let scale = LEVEL_SCALE_4X4[qp_rem][class];
        *coeff = (*coeff * scale) << qp_per;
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

/// Performs the exact ITU-T H.264 §8.5.12 4x4 inverse integer transform.
///
/// Input `coeffs` is in row-major order; `out` receives the spatial residual
/// values normalized by `(val + 32) >> 6`.
pub fn idct_4x4(coeffs: &[i32; 16], out: &mut [i32; 16]) {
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

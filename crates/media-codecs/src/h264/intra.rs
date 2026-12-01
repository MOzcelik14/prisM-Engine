//! H.264 intra prediction modes (ITU-T H.264 §8.3).
#![allow(clippy::cast_possible_truncation)]

/// `Intra_16x16` prediction mode (ITU-T H.264 Table 8-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intra16x16Mode {
    /// Mode 0: Vertical.
    Vertical,
    /// Mode 1: Horizontal.
    Horizontal,
    /// Mode 2: DC.
    Dc,
    /// Mode 3: Plane.
    Plane,
}

/// `Intra_4x4` prediction mode (ITU-T H.264 Table 8-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intra4x4Mode {
    /// Mode 0: Vertical.
    Vertical,
    /// Mode 1: Horizontal.
    Horizontal,
    /// Mode 2: DC.
    Dc,
    /// Mode 3: Diagonal Down-Left.
    DiagonalDownLeft,
    /// Mode 4: Diagonal Down-Right.
    DiagonalDownRight,
    /// Mode 5: Vertical-Right.
    VerticalRight,
    /// Mode 6: Horizontal-Down.
    HorizontalDown,
    /// Mode 7: Vertical-Left.
    VerticalLeft,
    /// Mode 8: Horizontal-Up.
    HorizontalUp,
}

/// `Intra_Chroma` 8x8 prediction mode for 4:2:0 (ITU-T H.264 Table 8-4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntraChromaMode {
    /// Mode 0: DC.
    Dc,
    /// Mode 1: Horizontal.
    Horizontal,
    /// Mode 2: Vertical.
    Vertical,
    /// Mode 3: Plane.
    Plane,
}

/// Neighboring reconstructed pixels for `Intra_16x16` prediction.
pub struct Intra16x16Neighbors<'a> {
    /// 16 top neighbor samples (`None` if top macroblock unavailable).
    pub top: Option<&'a [u8; 16]>,
    /// 16 left neighbor samples (`None` if left macroblock unavailable).
    pub left: Option<&'a [u8; 16]>,
    /// Top-left corner sample (required for `Plane`).
    pub top_left: Option<u8>,
}

/// Generates a 16x16 intra prediction block in row-major order.
pub fn predict_intra_16x16(
    mode: Intra16x16Mode,
    nbr: &Intra16x16Neighbors<'_>,
    out: &mut [u8; 256],
) {
    match mode {
        Intra16x16Mode::Vertical => {
            if let Some(top) = nbr.top {
                for row in 0..16 {
                    out[row * 16..(row + 1) * 16].copy_from_slice(top);
                }
            } else {
                out.fill(128);
            }
        }
        Intra16x16Mode::Horizontal => {
            if let Some(left) = nbr.left {
                for row in 0..16 {
                    out[row * 16..(row + 1) * 16].fill(left[row]);
                }
            } else {
                out.fill(128);
            }
        }
        Intra16x16Mode::Dc => {
            let dc = match (nbr.top, nbr.left) {
                (Some(t), Some(l)) => {
                    let sum: u32 = t.iter().chain(l.iter()).map(|&v| u32::from(v)).sum();
                    ((sum + 16) >> 5) as u8
                }
                (Some(t), None) => {
                    let sum: u32 = t.iter().map(|&v| u32::from(v)).sum();
                    ((sum + 8) >> 4) as u8
                }
                (None, Some(l)) => {
                    let sum: u32 = l.iter().map(|&v| u32::from(v)).sum();
                    ((sum + 8) >> 4) as u8
                }
                (None, None) => 128,
            };
            out.fill(dc);
        }
        Intra16x16Mode::Plane => {
            let (Some(top), Some(left), Some(tl)) = (nbr.top, nbr.left, nbr.top_left) else {
                out.fill(128);
                return;
            };
            let mut h_sum = 0_i32;
            let mut v_sum = 0_i32;
            for x in 0..7 {
                let x_idx = x + 1;
                let left_val = if x == 6 {
                    i32::from(tl)
                } else {
                    i32::from(top[6 - x])
                };
                let x_factor = i32::try_from(x_idx).unwrap_or(0);
                h_sum += x_factor * (i32::from(top[8 + x]) - left_val);

                let top_val = if x == 6 {
                    i32::from(tl)
                } else {
                    i32::from(left[6 - x])
                };
                v_sum += x_factor * (i32::from(left[8 + x]) - top_val);
            }
            h_sum += 8 * (i32::from(top[15]) - i32::from(tl));
            v_sum += 8 * (i32::from(left[15]) - i32::from(tl));

            let a = 16 * (i32::from(top[15]) + i32::from(left[15]));
            let b = (5 * h_sum + 32) >> 6;
            let c = (5 * v_sum + 32) >> 6;

            for y in 0..16_i32 {
                for x in 0..16_i32 {
                    let val = (a + b * (x - 7) + c * (y - 7) + 16) >> 5;
                    let idx = usize::try_from(y * 16 + x).unwrap_or(0);
                    out[idx] = u8::try_from(val.clamp(0, 255)).unwrap_or(0);
                }
            }
        }
    }
}

/// Neighboring reconstructed pixels for `Intra_4x4` prediction.
pub struct Intra4x4Neighbors<'a> {
    /// 4 top samples (`p[0..4, -1]`).
    pub top: Option<&'a [u8; 4]>,
    /// 4 top-right samples (`p[4..8, -1]`); falls back to `top[3]` when unavailable.
    pub top_right: Option<&'a [u8; 4]>,
    /// 4 left samples (`p[-1, 0..4]`).
    pub left: Option<&'a [u8; 4]>,
    /// Top-left corner sample (`p[-1, -1]`).
    pub top_left: Option<u8>,
}

/// Generates a 4x4 intra prediction block in row-major order.
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
pub fn predict_intra_4x4(mode: Intra4x4Mode, nbr: &Intra4x4Neighbors<'_>, out: &mut [u8; 16]) {
    let t = nbr.top.copied().unwrap_or([128; 4]);
    let tr = nbr.top_right.copied().unwrap_or([t[3]; 4]);
    let l = nbr.left.copied().unwrap_or([128; 4]);
    let tl = nbr.top_left.unwrap_or(128);

    match mode {
        Intra4x4Mode::Vertical => {
            for row in 0..4 {
                out[row * 4..(row + 1) * 4].copy_from_slice(&t);
            }
        }
        Intra4x4Mode::Horizontal => {
            for row in 0..4 {
                out[row * 4..(row + 1) * 4].fill(l[row]);
            }
        }
        Intra4x4Mode::Dc => {
            let dc = match (nbr.top, nbr.left) {
                (Some(top), Some(left)) => {
                    let sum: u32 = top.iter().chain(left.iter()).map(|&v| u32::from(v)).sum();
                    ((sum + 4) >> 3) as u8
                }
                (Some(top), None) => {
                    let sum: u32 = top.iter().map(|&v| u32::from(v)).sum();
                    ((sum + 2) >> 2) as u8
                }
                (None, Some(left)) => {
                    let sum: u32 = left.iter().map(|&v| u32::from(v)).sum();
                    ((sum + 2) >> 2) as u8
                }
                (None, None) => 128,
            };
            out.fill(dc);
        }
        Intra4x4Mode::DiagonalDownLeft => {
            let p = [t[0], t[1], t[2], t[3], tr[0], tr[1], tr[2], tr[3]];
            for y in 0..4 {
                for x in 0..4 {
                    let i = x + y;
                    let val = if i == 6 {
                        (u16::from(p[6]) + 3 * u16::from(p[7]) + 2) >> 2
                    } else {
                        (u16::from(p[i]) + 2 * u16::from(p[i + 1]) + u16::from(p[i + 2]) + 2) >> 2
                    };
                    out[y * 4 + x] = val as u8;
                }
            }
        }
        Intra4x4Mode::DiagonalDownRight => {
            for y in 0..4 {
                for x in 0..4 {
                    let val = match x.cmp(&y) {
                        std::cmp::Ordering::Greater => {
                            let d = x - y;
                            let a = if d == 1 { tl } else { t[d - 2] };
                            let b = t[d - 1];
                            let c = t[d];
                            (u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2
                        }
                        std::cmp::Ordering::Less => {
                            let d = y - x;
                            let a = if d == 1 { tl } else { l[d - 2] };
                            let b = l[d - 1];
                            let c = l[d];
                            (u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2
                        }
                        std::cmp::Ordering::Equal => {
                            (u16::from(l[0]) + 2 * u16::from(tl) + u16::from(t[0]) + 2) >> 2
                        }
                    };
                    out[y * 4 + x] = val as u8;
                }
            }
        }
        Intra4x4Mode::VerticalRight => {
            let avg2 = |a: u8, b: u8| -> u8 { ((u16::from(a) + u16::from(b) + 1) >> 1) as u8 };
            let avg3 = |a: u8, b: u8, c: u8| -> u8 {
                ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
            };
            out[0] = avg2(tl, t[0]);
            out[1] = avg2(t[0], t[1]);
            out[2] = avg2(t[1], t[2]);
            out[3] = avg2(t[2], t[3]);
            out[4] = avg3(l[0], tl, t[0]);
            out[5] = avg3(tl, t[0], t[1]);
            out[6] = avg3(t[0], t[1], t[2]);
            out[7] = avg3(t[1], t[2], t[3]);
            out[8] = avg3(tl, l[0], l[1]);
            out.copy_within(0..3, 9);
            out[12] = avg3(l[0], l[1], l[2]);
            out.copy_within(4..7, 13);
        }
        Intra4x4Mode::HorizontalDown => {
            let avg2 = |a: u8, b: u8| -> u8 { ((u16::from(a) + u16::from(b) + 1) >> 1) as u8 };
            let avg3 = |a: u8, b: u8, c: u8| -> u8 {
                ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
            };
            out[0] = avg2(tl, l[0]);
            out[1] = avg3(l[0], tl, t[0]);
            out[2] = avg3(tl, t[0], t[1]);
            out[3] = avg3(t[0], t[1], t[2]);
            out[4] = avg2(l[0], l[1]);
            out[5] = avg3(tl, l[0], l[1]);
            out[6] = out[0];
            out[7] = out[1];
            out[8] = avg2(l[1], l[2]);
            out[9] = avg3(l[0], l[1], l[2]);
            out[10] = out[4];
            out[11] = out[5];
            out[12] = avg2(l[2], l[3]);
            out[13] = avg3(l[1], l[2], l[3]);
            out[14] = out[8];
            out[15] = out[9];
        }
        Intra4x4Mode::VerticalLeft => {
            let avg2 = |a: u8, b: u8| -> u8 { ((u16::from(a) + u16::from(b) + 1) >> 1) as u8 };
            let avg3 = |a: u8, b: u8, c: u8| -> u8 {
                ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
            };
            out[0] = avg2(t[0], t[1]);
            out[1] = avg2(t[1], t[2]);
            out[2] = avg2(t[2], t[3]);
            out[3] = avg2(t[3], tr[0]);
            out[4] = avg3(t[0], t[1], t[2]);
            out[5] = avg3(t[1], t[2], t[3]);
            out[6] = avg3(t[2], t[3], tr[0]);
            out[7] = avg3(t[3], tr[0], tr[1]);
            out.copy_within(1..4, 8);
            out[11] = avg2(tr[0], tr[1]);
            out.copy_within(5..8, 12);
            out[15] = avg3(tr[0], tr[1], tr[2]);
        }
        Intra4x4Mode::HorizontalUp => {
            let avg2 = |a: u8, b: u8| -> u8 { ((u16::from(a) + u16::from(b) + 1) >> 1) as u8 };
            let avg3 = |a: u8, b: u8, c: u8| -> u8 {
                ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
            };
            out[0] = avg2(l[0], l[1]);
            out[1] = avg3(l[0], l[1], l[2]);
            out[2] = avg2(l[1], l[2]);
            out[3] = avg3(l[1], l[2], l[3]);
            out[4] = out[2];
            out[5] = out[3];
            out[6] = avg2(l[2], l[3]);
            out[7] = avg3(l[2], l[3], l[3]);
            out[8] = out[6];
            out[9] = out[7];
            out[10] = l[3];
            out[11] = l[3];
            out[12..16].fill(l[3]);
        }
    }
}

/// Generates an 8x8 4:2:0 chroma intra prediction block in row-major order.
pub fn predict_intra_8x8_chroma(
    mode: IntraChromaMode,
    top: Option<&[u8; 8]>,
    left: Option<&[u8; 8]>,
    out: &mut [u8; 64],
) {
    predict_intra_8x8_chroma_with_tl(mode, top, left, None, out);
}

/// Generates an 8x8 4:2:0 chroma intra prediction block with optional `top_left` pixel
/// (required for full ITU-T H.264 §8.3.4.4 `Plane` prediction).
pub fn predict_intra_8x8_chroma_with_tl(
    mode: IntraChromaMode,
    top: Option<&[u8; 8]>,
    left: Option<&[u8; 8]>,
    top_left: Option<u8>,
    out: &mut [u8; 64],
) {
    match mode {
        IntraChromaMode::Vertical => {
            if let Some(t) = top {
                for row in 0..8 {
                    out[row * 8..(row + 1) * 8].copy_from_slice(t);
                }
            } else {
                out.fill(128);
            }
        }
        IntraChromaMode::Horizontal => {
            if let Some(l) = left {
                for row in 0..8 {
                    out[row * 8..(row + 1) * 8].fill(l[row]);
                }
            } else {
                out.fill(128);
            }
        }
        IntraChromaMode::Dc => {
            let avg1 = |s: &[u8]| -> u8 {
                let sum: u32 = s.iter().map(|&v| u32::from(v)).sum();
                ((sum + 2) >> 2) as u8
            };
            let avg2 = |a: &[u8], b: &[u8]| -> u8 {
                let sum: u32 = a.iter().chain(b.iter()).map(|&v| u32::from(v)).sum();
                ((sum + 4) >> 3) as u8
            };
            let dc00 = match (top, left) {
                (Some(t), Some(l)) => avg2(&t[0..4], &l[0..4]),
                (Some(t), None) => avg1(&t[0..4]),
                (None, Some(l)) => avg1(&l[0..4]),
                (None, None) => 128,
            };
            let dc10 = match (top, left) {
                (Some(t), _) => avg1(&t[4..8]),
                (None, Some(l)) => avg1(&l[0..4]),
                (None, None) => 128,
            };
            let dc01 = match (top, left) {
                (_, Some(l)) => avg1(&l[4..8]),
                (Some(t), None) => avg1(&t[0..4]),
                (None, None) => 128,
            };
            let dc11 = match (top, left) {
                (Some(t), Some(l)) => avg2(&t[4..8], &l[4..8]),
                (Some(t), None) => avg1(&t[4..8]),
                (None, Some(l)) => avg1(&l[4..8]),
                (None, None) => 128,
            };
            for r in 0..4 {
                out[r * 8..r * 8 + 4].fill(dc00);
                out[r * 8 + 4..r * 8 + 8].fill(dc10);
                out[(r + 4) * 8..(r + 4) * 8 + 4].fill(dc01);
                out[(r + 4) * 8 + 4..(r + 4) * 8 + 8].fill(dc11);
            }
        }
        IntraChromaMode::Plane => {
            let top_px = top.copied().unwrap_or([128; 8]);
            let left_px = left.copied().unwrap_or([128; 8]);
            let tl_px = top_left.unwrap_or(128);
            let mut h_sum = 0_i32;
            let mut v_sum = 0_i32;
            for x in 0..4_usize {
                let factor = i32::try_from(x + 1).unwrap_or(0);
                let left_ref = if x == 3 {
                    i32::from(tl_px)
                } else {
                    i32::from(top_px[2 - x])
                };
                h_sum += factor * (i32::from(top_px[4 + x]) - left_ref);
                let top_ref = if x == 3 {
                    i32::from(tl_px)
                } else {
                    i32::from(left_px[2 - x])
                };
                v_sum += factor * (i32::from(left_px[4 + x]) - top_ref);
            }
            let coeff_a = 16 * (i32::from(top_px[7]) + i32::from(left_px[7]));
            let coeff_b = (34 * h_sum + 32) >> 6;
            let coeff_c = (34 * v_sum + 32) >> 6;
            for y in 0..8_i32 {
                for x in 0..8_i32 {
                    let val = (coeff_a + coeff_b * (x - 3) + coeff_c * (y - 3) + 16) >> 5;
                    let idx = usize::try_from(y * 8 + x).unwrap_or(0);
                    out[idx] = u8::try_from(val.clamp(0, 255)).unwrap_or(0);
                }
            }
        }
    }
}

/// Neighboring reconstructed pixels for `Intra_8x8` prediction (ITU-T H.264 §8.3.2.2).
pub struct Intra8x8Neighbors<'a> {
    /// 8 top samples (`p[0..8, -1]`).
    pub top: Option<&'a [u8; 8]>,
    /// 8 top-right samples (`p[8..16, -1]`); falls back to `top[7]` when unavailable.
    pub top_right: Option<&'a [u8; 8]>,
    /// 8 left samples (`p[-1, 0..8]`).
    pub left: Option<&'a [u8; 8]>,
    /// Top-left corner sample (`p[-1, -1]`).
    pub top_left: Option<u8>,
}

fn filter_top_8x8(nbr: &Intra8x8Neighbors<'_>) -> [u8; 16] {
    let Some(t) = nbr.top else {
        return [128; 16];
    };
    let mut raw = [t[7]; 16];
    raw[..8].copy_from_slice(t);
    if let Some(tr) = nbr.top_right {
        raw[8..16].copy_from_slice(tr);
    }
    let mut out = [0_u8; 16];
    let prev0 = nbr.top_left.unwrap_or(raw[0]);
    out[0] = ((u16::from(prev0) + 2 * u16::from(raw[0]) + u16::from(raw[1]) + 2) >> 2) as u8;
    for i in 1..15 {
        out[i] = ((u16::from(raw[i - 1]) + 2 * u16::from(raw[i]) + u16::from(raw[i + 1]) + 2) >> 2)
            as u8;
    }
    out[15] = ((u16::from(raw[14]) + 3 * u16::from(raw[15]) + 2) >> 2) as u8;
    out
}

fn filter_left_8x8(nbr: &Intra8x8Neighbors<'_>) -> [u8; 8] {
    let Some(l) = nbr.left else {
        return [128; 8];
    };
    let mut out = [0_u8; 8];
    let prev0 = nbr.top_left.unwrap_or(l[0]);
    out[0] = ((u16::from(prev0) + 2 * u16::from(l[0]) + u16::from(l[1]) + 2) >> 2) as u8;
    for i in 1..7 {
        out[i] = ((u16::from(l[i - 1]) + 2 * u16::from(l[i]) + u16::from(l[i + 1]) + 2) >> 2) as u8;
    }
    out[7] = ((u16::from(l[6]) + 3 * u16::from(l[7]) + 2) >> 2) as u8;
    out
}

fn avg2_u8(a: u8, b: u8) -> u8 {
    ((u16::from(a) + u16::from(b) + 1) >> 1) as u8
}

fn avg3_u8(a: u8, b: u8, c: u8) -> u8 {
    ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
}

fn predict_8x8_half_angle(
    main_f: &[u8],
    side_f: &[u8],
    tlf: u8,
    out: &mut [u8; 64],
    transpose: bool,
) {
    for y in 0..8_usize {
        for x in 0..8_usize {
            let (major, minor) = if transpose { (y, x) } else { (x, y) };
            let z = 2 * isize::try_from(major).unwrap_or(0) - isize::try_from(minor).unwrap_or(0);
            let val = if z >= 0 && z % 2 == 0 {
                let idx = major - (minor >> 1);
                let a = if idx > 0 { main_f[idx - 1] } else { tlf };
                avg2_u8(a, main_f[idx])
            } else if z > 0 {
                let idx = major - (minor >> 1);
                if idx > 1 {
                    avg3_u8(main_f[idx - 2], main_f[idx - 1], main_f[idx])
                } else {
                    avg3_u8(tlf, main_f[0], main_f[1])
                }
            } else if z == -1 {
                avg3_u8(side_f[0], tlf, main_f[0])
            } else if z == -2 {
                avg3_u8(side_f[1], side_f[0], tlf)
            } else {
                let k = z.unsigned_abs();
                avg3_u8(side_f[k - 1], side_f[k - 2], side_f[k - 3])
            };
            out[y * 8 + x] = val;
        }
    }
}

/// Generates an 8x8 High Profile luma intra prediction block in row-major order
/// with §8.3.2.2.1 reference sample low-pass filtering.
pub fn predict_intra_8x8(mode: Intra4x4Mode, nbr: &Intra8x8Neighbors<'_>, out: &mut [u8; 64]) {
    let tf = filter_top_8x8(nbr);
    let lf = filter_left_8x8(nbr);
    let tlf = match (nbr.top, nbr.left, nbr.top_left) {
        (Some(t), Some(l), Some(tl)) => avg3_u8(l[0], tl, t[0]),
        _ => 128,
    };

    match mode {
        Intra4x4Mode::Vertical => {
            for r in 0..8 {
                out[r * 8..(r + 1) * 8].copy_from_slice(&tf[..8]);
            }
        }
        Intra4x4Mode::Horizontal => {
            for r in 0..8 {
                out[r * 8..(r + 1) * 8].fill(lf[r]);
            }
        }
        Intra4x4Mode::Dc => {
            let dc = match (nbr.top.is_some(), nbr.left.is_some()) {
                (true, true) => {
                    let sum: u32 = tf[..8].iter().chain(lf.iter()).map(|&v| u32::from(v)).sum();
                    ((sum + 8) >> 4) as u8
                }
                (true, false) => {
                    let sum: u32 = tf[..8].iter().map(|&v| u32::from(v)).sum();
                    ((sum + 4) >> 3) as u8
                }
                (false, true) => {
                    let sum: u32 = lf.iter().map(|&v| u32::from(v)).sum();
                    ((sum + 4) >> 3) as u8
                }
                (false, false) => 128,
            };
            out.fill(dc);
        }
        Intra4x4Mode::DiagonalDownLeft => {
            for y in 0..8 {
                for x in 0..8 {
                    out[y * 8 + x] = if x == 7 && y == 7 {
                        ((u16::from(tf[14]) + 3 * u16::from(tf[15]) + 2) >> 2) as u8
                    } else {
                        avg3_u8(tf[x + y], tf[x + y + 1], tf[x + y + 2])
                    };
                }
            }
        }
        Intra4x4Mode::DiagonalDownRight => {
            for y in 0..8 {
                for x in 0..8 {
                    out[y * 8 + x] = match x.cmp(&y) {
                        std::cmp::Ordering::Greater => {
                            let d = x - y;
                            let a = if d == 1 { tlf } else { tf[d - 2] };
                            avg3_u8(a, tf[d - 1], tf[d])
                        }
                        std::cmp::Ordering::Less => {
                            let d = y - x;
                            let a = if d == 1 { tlf } else { lf[d - 2] };
                            avg3_u8(a, lf[d - 1], lf[d])
                        }
                        std::cmp::Ordering::Equal => avg3_u8(lf[0], tlf, tf[0]),
                    };
                }
            }
        }
        Intra4x4Mode::VerticalRight => predict_8x8_half_angle(&tf[..8], &lf, tlf, out, false),
        Intra4x4Mode::HorizontalDown => predict_8x8_half_angle(&lf, &tf[..8], tlf, out, true),
        Intra4x4Mode::VerticalLeft => {
            for y in 0..8 {
                let half = y >> 1;
                for x in 0..8 {
                    out[y * 8 + x] = if y % 2 == 0 {
                        avg2_u8(tf[x + half], tf[x + half + 1])
                    } else {
                        avg3_u8(tf[x + half], tf[x + half + 1], tf[x + half + 2])
                    };
                }
            }
        }
        Intra4x4Mode::HorizontalUp => {
            for y in 0..8 {
                for x in 0..8 {
                    let z_hu = x + 2 * y;
                    out[y * 8 + x] = if z_hu < 13 && z_hu % 2 == 0 {
                        avg2_u8(lf[z_hu >> 1], lf[(z_hu >> 1) + 1])
                    } else if z_hu < 13 {
                        avg3_u8(lf[z_hu >> 1], lf[(z_hu >> 1) + 1], lf[(z_hu >> 1) + 2])
                    } else if z_hu == 13 {
                        ((u16::from(lf[6]) + 3 * u16::from(lf[7]) + 2) >> 2) as u8
                    } else {
                        lf[7]
                    };
                }
            }
        }
    }
}

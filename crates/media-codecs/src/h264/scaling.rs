//! H.264 High Profile scaling matrices (ITU-T H.264 §7.3.2.1.1.1, Table 7-2 / 7-3 / 7-4).

use media_core::Result;
use media_io::BitReader;

use crate::h264::cavlc::ZIGZAG_4X4;
use crate::h264::transform::ZIGZAG_8X8;

const DEFAULT_4X4_INTRA_ZIGZAG: [u8; 16] = [
    6, 13, 13, 20, 20, 20, 28, 28, 28, 28, 32, 32, 32, 37, 37, 42,
];

const DEFAULT_4X4_INTER_ZIGZAG: [u8; 16] = [
    10, 14, 14, 20, 20, 20, 24, 24, 24, 24, 27, 27, 27, 30, 30, 34,
];

const DEFAULT_8X8_INTRA_ZIGZAG: [u8; 64] = [
    6, 10, 10, 13, 11, 13, 16, 16, 16, 16, 18, 18, 18, 18, 18, 23, 23, 23, 23, 23, 23, 25, 25, 25,
    25, 25, 25, 25, 27, 27, 27, 27, 27, 27, 27, 27, 29, 29, 29, 29, 29, 29, 29, 31, 31, 31, 31, 31,
    31, 33, 33, 33, 33, 33, 36, 36, 36, 36, 38, 38, 38, 40, 40, 42,
];

const DEFAULT_8X8_INTER_ZIGZAG: [u8; 64] = [
    9, 13, 13, 15, 13, 15, 17, 17, 17, 17, 19, 19, 19, 19, 19, 21, 21, 21, 21, 21, 21, 22, 22, 22,
    22, 22, 22, 22, 24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27, 27,
    27, 28, 28, 28, 28, 28, 30, 30, 30, 30, 32, 32, 32, 33, 33, 35,
];

const fn unzigzag<const N: usize>(zigzag: &[u8; N], scan: &[usize; N]) -> [u8; N] {
    let mut out = [0_u8; N];
    let mut i = 0;
    while i < N {
        out[scan[i]] = zigzag[i];
        i += 1;
    }
    out
}

const DEFAULT_4X4_INTRA: [u8; 16] = unzigzag(&DEFAULT_4X4_INTRA_ZIGZAG, &ZIGZAG_4X4);
const DEFAULT_4X4_INTER: [u8; 16] = unzigzag(&DEFAULT_4X4_INTER_ZIGZAG, &ZIGZAG_4X4);
const DEFAULT_8X8_INTRA: [u8; 64] = unzigzag(&DEFAULT_8X8_INTRA_ZIGZAG, &ZIGZAG_8X8);
const DEFAULT_8X8_INTER: [u8; 64] = unzigzag(&DEFAULT_8X8_INTER_ZIGZAG, &ZIGZAG_8X8);

/// Active H.264 inverse-quantization weight matrices in raster order.
///
/// `scaling_4x4` indices follow ITU-T H.264 Table 7-2:
/// `0` Intra Y, `1` Intra Cb, `2` Intra Cr, `3` Inter Y, `4` Inter Cb, `5` Inter Cr.
/// `scaling_8x8` indices: `0` Intra Y, `1` Inter Y.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalingLists {
    /// 4x4 weight matrices (`1..=255`, flat default = `16`).
    pub scaling_4x4: [[u8; 16]; 6],
    /// 8x8 weight matrices (`1..=255`, flat default = `16`).
    pub scaling_8x8: [[u8; 64]; 2],
}

impl ScalingLists {
    /// Returns the Baseline/Main-compatible flat scaling matrices (all weights = `16`).
    pub const fn flat() -> Self {
        Self {
            scaling_4x4: [[16; 16]; 6],
            scaling_8x8: [[16; 64]; 2],
        }
    }
}

impl Default for ScalingLists {
    fn default() -> Self {
        Self::flat()
    }
}

/// Signal state for a single SPS/PPS scaling list slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SignaledScalingList<const N: usize> {
    #[default]
    NotSignaled,
    UseDefault,
    Explicit([u8; N]),
}

/// Raw signaled scaling matrices parsed from an SPS or PPS RBSP.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RawScalingMatrices {
    pub present: bool,
    pub lists_4x4: [SignaledScalingList<16>; 6],
    pub lists_8x8: [SignaledScalingList<64>; 2],
}

fn parse_scaling_list<const N: usize>(
    br: &mut BitReader<'_>,
    scan: &[usize; N],
) -> Result<SignaledScalingList<N>> {
    let mut out = [16_u8; N];
    let mut last_scale = 8_i32;
    let mut next_scale = 8_i32;
    let mut use_default = false;
    for j in 0..N {
        if next_scale != 0 {
            let delta = br.read_se()?;
            next_scale = last_scale
                .wrapping_add(delta)
                .wrapping_add(256)
                .rem_euclid(256);
            if j == 0 && next_scale == 0 {
                use_default = true;
            }
        }
        let val = if next_scale == 0 {
            last_scale
        } else {
            next_scale
        };
        out[scan[j]] = u8::try_from(val).unwrap_or(16);
        last_scale = val;
    }
    Ok(if use_default {
        SignaledScalingList::UseDefault
    } else {
        SignaledScalingList::Explicit(out)
    })
}

pub(crate) fn parse_scaling_list_4x4(br: &mut BitReader<'_>) -> Result<SignaledScalingList<16>> {
    parse_scaling_list(br, &ZIGZAG_4X4)
}

pub(crate) fn parse_scaling_list_8x8(br: &mut BitReader<'_>) -> Result<SignaledScalingList<64>> {
    parse_scaling_list(br, &ZIGZAG_8X8)
}

/// Resolves active 4x4 and 8x8 scaling matrices from SPS and PPS signals per ITU-T H.264 Table 7-2.
pub(crate) fn resolve_scaling_lists(
    sps_raw: &RawScalingMatrices,
    pps_raw: &RawScalingMatrices,
) -> ScalingLists {
    if !sps_raw.present && !pps_raw.present {
        return ScalingLists::flat();
    }

    let sps_resolved = if sps_raw.present {
        resolve_overlay(&ScalingLists::flat(), sps_raw, false)
    } else {
        ScalingLists::flat()
    };

    if pps_raw.present {
        resolve_overlay(&sps_resolved, pps_raw, sps_raw.present)
    } else {
        sps_resolved
    }
}

fn resolve_overlay(
    base: &ScalingLists,
    overlay: &RawScalingMatrices,
    use_sps_fallback_for_0_3: bool,
) -> ScalingLists {
    let mut out = base.clone();

    for idx in 0..6 {
        let default_4x4 = if idx < 3 {
            DEFAULT_4X4_INTRA
        } else {
            DEFAULT_4X4_INTER
        };
        out.scaling_4x4[idx] = match overlay.lists_4x4[idx] {
            SignaledScalingList::Explicit(matrix) => matrix,
            SignaledScalingList::UseDefault => default_4x4,
            SignaledScalingList::NotSignaled => match idx {
                0 | 3 => {
                    if use_sps_fallback_for_0_3 {
                        base.scaling_4x4[idx]
                    } else {
                        default_4x4
                    }
                }
                _ => out.scaling_4x4[idx - 1],
            },
        };
    }

    for idx in 0..2 {
        let default_8x8 = if idx == 0 {
            DEFAULT_8X8_INTRA
        } else {
            DEFAULT_8X8_INTER
        };
        out.scaling_8x8[idx] = match overlay.lists_8x8[idx] {
            SignaledScalingList::Explicit(matrix) => matrix,
            SignaledScalingList::UseDefault => default_8x8,
            SignaledScalingList::NotSignaled => {
                if use_sps_fallback_for_0_3 {
                    base.scaling_8x8[idx]
                } else {
                    default_8x8
                }
            }
        };
    }

    out
}

//! H.264 CAVLC (Context-Adaptive Variable-Length Coding) residual decoder
//! (ITU-T H.264 §9.2).

use media_core::{MediaError, Result};
use media_io::BitReader;

use crate::h264::cavlc_tables::{
    decode_coeff_token_exact, decode_run_before_exact, decode_total_zeros_exact,
};

/// Standard 4x4 zigzag scan order mapping scan index `0..16` -> row-major index.
pub const ZIGZAG_4X4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// Decodes a 4x4 (or `max_num_coeff <= 16`) CAVLC residual block into `coeffs`
/// in row-major order, returning `TotalCoeff`.
#[allow(clippy::too_many_lines)]
pub fn decode_cavlc_block(
    br: &mut BitReader<'_>,
    coeffs: &mut [i32; 16],
    max_num_coeff: usize,
    n_c: i8,
) -> Result<u8> {
    coeffs.fill(0);
    if max_num_coeff == 0 || max_num_coeff > 16 {
        return Err(MediaError::InvalidData(format!(
            "invalid CAVLC max_num_coeff: {max_num_coeff}"
        )));
    }

    let (total_coeff, trailing_ones) = decode_coeff_token_exact(br, n_c)?;
    if total_coeff == 0 {
        return Ok(0);
    }
    let tc = usize::from(total_coeff);
    let t1 = usize::from(trailing_ones);
    if tc > max_num_coeff {
        return Err(MediaError::InvalidData(format!(
            "CAVLC total_coeff {tc} exceeds max_num_coeff {max_num_coeff}"
        )));
    }

    let mut level = [0_i32; 16];
    for slot in level.iter_mut().take(t1) {
        *slot = if br.read_bit()? { -1 } else { 1 };
    }

    let mut suffix_length: u8 = u8::from(tc > 10 && t1 < 3);
    for (i, slot) in level.iter_mut().enumerate().take(tc).skip(t1) {
        let mut level_prefix = 0_u32;
        while !br.read_bit()? {
            level_prefix += 1;
            if level_prefix > 32 {
                return Err(MediaError::InvalidData(
                    "CAVLC level_prefix > 32".to_owned(),
                ));
            }
        }

        let level_suffix_size = if level_prefix == 14 && suffix_length == 0 {
            4
        } else if level_prefix >= 15 {
            u8::try_from(level_prefix - 3).unwrap_or(12)
        } else {
            suffix_length
        };

        let level_suffix = if level_suffix_size > 0 {
            br.read_bits(level_suffix_size)?
        } else {
            0
        };

        let mut level_code = (level_prefix.min(15) << suffix_length) + level_suffix;
        if level_prefix >= 15 && suffix_length == 0 {
            level_code += 15;
        }
        if level_prefix >= 16 {
            level_code += (1_u32 << (level_prefix - 3)) - 4096;
        }
        if i == t1 && t1 < 3 {
            level_code += 2;
        }

        let val = if level_code % 2 == 0 {
            i32::try_from(u32::midpoint(level_code, 2)).unwrap_or(i32::MAX)
        } else {
            -i32::try_from((level_code + 1) >> 1).unwrap_or(i32::MAX)
        };
        *slot = val;

        if suffix_length == 0 {
            suffix_length = 1;
        }
        let abs_val = val.unsigned_abs();
        if abs_val > (3_u32 << (suffix_length - 1)) && suffix_length < 6 {
            suffix_length += 1;
        }
    }

    let zeros_left = if tc < max_num_coeff {
        decode_total_zeros_exact(br, tc, max_num_coeff)?
    } else {
        0
    };

    let mut run = [0_usize; 16];
    let mut rem_zeros = zeros_left;
    for slot in run.iter_mut().take(tc.saturating_sub(1)) {
        if rem_zeros == 0 {
            break;
        }
        let r = decode_run_before_exact(br, rem_zeros)?;
        *slot = r;
        rem_zeros = rem_zeros.saturating_sub(r);
    }
    if tc > 0 {
        run[tc - 1] = rem_zeros;
    }

    let mut coeff_num: isize = -1;
    for i in (0..tc).rev() {
        coeff_num += 1 + isize::try_from(run[i]).unwrap_or(0);
        let scan_idx = usize::try_from(coeff_num)
            .map_err(|_| MediaError::InvalidData("CAVLC scan index negative".to_owned()))?;
        if scan_idx >= max_num_coeff {
            return Err(MediaError::InvalidData(
                "CAVLC scan index out of bounds".to_owned(),
            ));
        }
        if max_num_coeff <= 4 {
            coeffs[scan_idx] = level[i];
        } else {
            let offset = usize::from(max_num_coeff == 15);
            coeffs[ZIGZAG_4X4[scan_idx + offset]] = level[i];
        }
    }

    Ok(total_coeff)
}

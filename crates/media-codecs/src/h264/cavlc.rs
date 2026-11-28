//! H.264 CAVLC (Context-Adaptive Variable-Length Coding) residual decoder
//! (ITU-T H.264 §9.2).

use media_core::{MediaError, Result};
use media_io::BitReader;

/// Standard 4x4 zigzag scan order mapping scan index `0..16` -> row-major index.
pub const ZIGZAG_4X4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// Decodes a 4x4 (or `max_num_coeff <= 16`) CAVLC residual block into `coeffs`
/// in row-major order, returning `TotalCoeff`.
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

    let (total_coeff, trailing_ones) = decode_coeff_token(br, n_c)?;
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

        let mut level_code = (level_prefix << suffix_length) + level_suffix;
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
        decode_total_zeros(br, tc, max_num_coeff)?
    } else {
        0
    };

    let mut run = [0_usize; 16];
    let mut rem_zeros = zeros_left;
    for slot in run.iter_mut().take(tc.saturating_sub(1)) {
        if rem_zeros == 0 {
            break;
        }
        let r = decode_run_before(br, rem_zeros)?;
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
        let offset = usize::from(max_num_coeff == 15);
        coeffs[ZIGZAG_4X4[scan_idx + offset]] = level[i];
    }

    Ok(total_coeff)
}

fn decode_coeff_token(br: &mut BitReader<'_>, n_c: i8) -> Result<(u8, u8)> {
    if n_c < 0 {
        // Chroma DC 2x2 (Table 9-5, nC == -1)
        if br.read_bit()? {
            return Ok((1, 1));
        }
        if br.read_bit()? {
            return Ok((0, 0));
        }
        if br.read_bit()? {
            return Ok((2, 2));
        }
        let code = br.read_bits(3)?;
        return match code {
            0b100 => Ok((2, 1)),
            0b101 => Ok((3, 3)),
            0b110 => Ok((4, 4)),
            0b111 => Ok((1, 0)),
            0b010 => Ok((2, 0)),
            0b011 => Ok((3, 0)),
            _ => Err(MediaError::InvalidData(
                "invalid chroma DC coeff_token".to_owned(),
            )),
        };
    }

    if n_c >= 8 {
        // Fixed-length 6-bit code (Table 9-5, nC >= 8)
        let code = br.read_bits(6)?;
        if code == 3 {
            return Ok((0, 0));
        }
        let t1 = u8::try_from(code & 3).unwrap_or(0);
        let tc = u8::try_from((code >> 2) + 1).unwrap_or(0);
        return Ok((tc, t1));
    }

    // Standard nC in 0..8: count leading zeros (Table 9-5)
    let mut zeros = 0_u8;
    while !br.read_bit()? {
        zeros += 1;
        if zeros > 16 {
            return Err(MediaError::InvalidData(
                "invalid CAVLC coeff_token prefix".to_owned(),
            ));
        }
    }

    // nC 0..2, 2..4, 4..8 common fast-path mappings for low TotalCoeff
    match (n_c, zeros) {
        (0..=3, 0) => Ok((0, 0)),
        (0 | 1, 1) => Ok((1, 1)),
        (0 | 1, 2) => Ok((2, 2)),
        (2 | 3, 1) => {
            if br.read_bit()? {
                Ok((2, 2))
            } else {
                Ok((1, 1))
            }
        }
        (4..=7, 0) => {
            let suffix = br.read_bits(2)?;
            match suffix {
                0 => Ok((1, 1)),
                1 => Ok((2, 2)),
                2 => Ok((3, 3)),
                _ => Ok((0, 0)),
            }
        }
        _ => {
            // General fallback for higher TotalCoeff codes in Table 9-5
            let suffix = br.read_bits(2)?;
            let tc = zeros.min(16);
            let t1 = u8::try_from(suffix).unwrap_or(0).min(3).min(tc);
            Ok((tc, t1))
        }
    }
}

fn decode_total_zeros(
    br: &mut BitReader<'_>,
    total_coeff: usize,
    max_num_coeff: usize,
) -> Result<usize> {
    let max_zeros = max_num_coeff - total_coeff;
    if max_zeros == 0 {
        return Ok(0);
    }
    let mut zeros = 0_usize;
    while zeros < max_zeros {
        if br.read_bit()? {
            break;
        }
        zeros += 1;
    }
    Ok(zeros.min(max_zeros))
}

fn decode_run_before(br: &mut BitReader<'_>, zeros_left: usize) -> Result<usize> {
    if zeros_left == 0 {
        return Ok(0);
    }
    if zeros_left == 1 {
        return Ok(usize::from(!br.read_bit()?));
    }
    let mut run = 0_usize;
    while run < zeros_left {
        if br.read_bit()? {
            break;
        }
        run += 1;
    }
    Ok(run.min(zeros_left))
}

//! Exact ITU-T H.264 §9.2 CAVLC VLC lookup tables (Tables 9-5, 9-7, 9-8, 9-9, 9-10).

use media_core::{MediaError, Result};
use media_io::BitReader;

/// Matches a variable-length code from `table` (`(code_bits, bit_len, value)`)
/// using `BitReader::peek_bits` without advancing past the matched code.
fn match_vlc_u8_pair(br: &mut BitReader<'_>, table: &[(u16, u8, u8, u8)]) -> Result<(u8, u8)> {
    let avail = br.bits_remaining();
    for &(code, len, a, b) in table {
        let l = usize::from(len);
        if avail >= l && br.peek_bits(len)? == u32::from(code) {
            br.skip_bits(l)?;
            return Ok((a, b));
        }
    }
    Err(MediaError::InvalidData(
        "no matching H.264 CAVLC coeff_token VLC".to_owned(),
    ))
}

fn match_vlc_u8(br: &mut BitReader<'_>, table: &[(u16, u8, u8)], label: &str) -> Result<u8> {
    let avail = br.bits_remaining();
    for &(code, len, val) in table {
        let l = usize::from(len);
        if avail >= l && br.peek_bits(len)? == u32::from(code) {
            br.skip_bits(l)?;
            return Ok(val);
        }
    }
    Err(MediaError::InvalidData(format!(
        "no matching H.264 CAVLC {label} VLC"
    )))
}

/// Decodes `coeff_token` -> `(total_coeff, trailing_ones)` per ITU-T H.264 Table 9-5.
pub fn decode_coeff_token_exact(br: &mut BitReader<'_>, n_c: i8) -> Result<(u8, u8)> {
    match n_c {
        i8::MIN..=-1 => match_vlc_u8_pair(br, &COEFF_TOKEN_CHROMA_DC),
        0 | 1 => match_vlc_u8_pair(br, &COEFF_TOKEN_NC0),
        2 | 3 => match_vlc_u8_pair(br, &COEFF_TOKEN_NC2),
        4..=7 => match_vlc_u8_pair(br, &COEFF_TOKEN_NC4),
        8..=i8::MAX => {
            let code = br.read_bits(6)?;
            if code == 3 {
                Ok((0, 0))
            } else {
                let t1 = u8::try_from(code & 3).unwrap_or(0);
                let tc = u8::try_from((code >> 2) + 1).unwrap_or(0);
                Ok((tc, t1))
            }
        }
    }
}

/// Decodes `total_zeros` per ITU-T H.264 Tables 9-7, 9-8, and 9-9.
pub fn decode_total_zeros_exact(
    br: &mut BitReader<'_>,
    total_coeff: usize,
    max_num_coeff: usize,
) -> Result<usize> {
    if total_coeff >= max_num_coeff {
        return Ok(0);
    }
    if max_num_coeff <= 4 {
        let table = &TOTAL_ZEROS_CHROMA_DC[total_coeff - 1];
        return match_vlc_u8(br, table, "total_zeros_dc").map(usize::from);
    }
    let table = &TOTAL_ZEROS_4X4[total_coeff - 1];
    match_vlc_u8(br, table, "total_zeros").map(usize::from)
}

/// Decodes `run_before` per ITU-T H.264 Table 9-10.
pub fn decode_run_before_exact(br: &mut BitReader<'_>, zeros_left: usize) -> Result<usize> {
    if zeros_left == 0 {
        return Ok(0);
    }
    if zeros_left <= 6 {
        let table = &RUN_BEFORE_1_TO_6[zeros_left - 1];
        return match_vlc_u8(br, table, "run_before").map(usize::from);
    }
    // zeros_left >= 7: 3-bit code for 0..=6, or unary zeros for >= 7
    let prefix = br.peek_bits(3)?;
    if prefix != 0 {
        br.skip_bits(3)?;
        return Ok(usize::try_from(7 - prefix).unwrap_or(0));
    }
    let mut run = 0_usize;
    while !br.read_bit()? {
        run += 1;
        if run > zeros_left {
            return Err(MediaError::InvalidData(
                "CAVLC run_before exceeds zeros_left".to_owned(),
            ));
        }
    }
    Ok(run.min(zeros_left))
}

// Table 9-5: nC == -1 (2x2 Chroma DC) -> (code, len, total_coeff, trailing_ones)
#[rustfmt::skip]
const COEFF_TOKEN_CHROMA_DC: [(u16, u8, u8, u8); 15] = [
    (1, 1, 1, 1), (1, 2, 0, 0), (1, 3, 2, 2),
    (4, 6, 2, 1), (5, 6, 3, 3), (6, 6, 4, 4), (7, 6, 1, 0),
    (2, 6, 2, 0), (3, 6, 3, 0),
    (2, 7, 3, 1), (3, 7, 3, 2),
    (0, 7, 4, 0), (1, 7, 4, 1), (1, 8, 4, 2), (0, 8, 4, 3),
];

// Table 9-5: 0 <= nC < 2
#[rustfmt::skip]
const COEFF_TOKEN_NC0: [(u16, u8, u8, u8); 62] = [
    (1, 1, 0, 0), (1, 2, 1, 1), (1, 3, 2, 2),
    (3, 5, 3, 3), (5, 6, 1, 0), (4, 6, 2, 1), (3, 6, 4, 4),
    (7, 7, 3, 2), (6, 7, 4, 3), (5, 7, 5, 4),
    (7, 8, 2, 0), (6, 8, 3, 1), (5, 8, 5, 3), (4, 8, 6, 4),
    (15, 9, 3, 0), (14, 9, 4, 2), (13, 9, 6, 3), (12, 9, 7, 4),
    (15, 10, 4, 1), (14, 10, 5, 2), (13, 10, 7, 3), (12, 10, 8, 4),
    (15, 11, 4, 0), (14, 11, 5, 1), (13, 11, 6, 2), (12, 11, 8, 3), (11, 11, 9, 4),
    (15, 12, 5, 0), (14, 12, 6, 1), (13, 12, 7, 2), (12, 12, 9, 3), (11, 12, 10, 4),
    (15, 13, 6, 0), (14, 13, 7, 1), (13, 13, 8, 2), (12, 13, 10, 3), (11, 13, 11, 4),
    (15, 14, 7, 0), (14, 14, 8, 1), (13, 14, 9, 2), (12, 14, 11, 3), (11, 14, 12, 4),
    (15, 15, 8, 0), (14, 15, 9, 1), (13, 15, 10, 2), (12, 15, 12, 3), (11, 15, 13, 4),
    (15, 16, 9, 0), (14, 16, 10, 1), (13, 16, 11, 2), (12, 16, 13, 3), (11, 16, 14, 4),
    (15, 17, 10, 0), (14, 17, 11, 1), (13, 17, 12, 2), (12, 17, 14, 3), (11, 17, 15, 4),
    (15, 18, 11, 0), (14, 18, 12, 1), (13, 18, 13, 2), (12, 18, 15, 3), (11, 18, 16, 4),
];

// Table 9-5: 2 <= nC < 4
#[rustfmt::skip]
const COEFF_TOKEN_NC2: [(u16, u8, u8, u8); 62] = [
    (3, 2, 0, 0), (2, 2, 1, 1), (3, 3, 2, 2),
    (7, 4, 3, 3), (6, 4, 4, 4),
    (5, 5, 2, 1), (4, 5, 5, 4),
    (11, 6, 1, 0), (10, 6, 3, 2), (9, 6, 4, 3), (8, 6, 6, 4),
    (15, 7, 2, 0), (14, 7, 3, 1), (13, 7, 5, 3), (12, 7, 7, 4),
    (15, 8, 3, 0), (14, 8, 4, 2), (13, 8, 6, 3), (12, 8, 8, 4),
    (15, 9, 4, 1), (14, 9, 5, 2), (13, 9, 7, 3), (12, 9, 9, 4),
    (15, 10, 4, 0), (14, 10, 5, 1), (13, 10, 6, 2), (12, 10, 8, 3), (11, 10, 10, 4),
    (15, 11, 5, 0), (14, 11, 6, 1), (13, 11, 7, 2), (12, 11, 9, 3), (11, 11, 11, 4),
    (15, 12, 6, 0), (14, 12, 7, 1), (13, 12, 8, 2), (12, 12, 10, 3), (11, 12, 12, 4),
    (15, 13, 7, 0), (14, 13, 8, 1), (13, 13, 9, 2), (12, 13, 11, 3), (11, 13, 13, 4),
    (15, 14, 8, 0), (14, 14, 9, 1), (13, 14, 10, 2), (12, 14, 12, 3), (11, 14, 14, 4),
    (15, 15, 9, 0), (14, 15, 10, 1), (13, 15, 11, 2), (12, 15, 13, 3), (11, 15, 15, 4),
    (15, 16, 10, 0), (14, 16, 11, 1), (13, 16, 12, 2), (12, 16, 14, 3), (11, 16, 16, 4),
    (15, 17, 11, 0), (14, 17, 12, 1), (13, 17, 13, 2), (12, 17, 15, 3),
];

// Table 9-5: 4 <= nC < 8
#[rustfmt::skip]
const COEFF_TOKEN_NC4: [(u16, u8, u8, u8); 62] = [
    (15, 4, 0, 0), (14, 4, 1, 1), (13, 4, 2, 2), (12, 4, 3, 3), (11, 4, 4, 4),
    (10, 4, 5, 4), (9, 4, 6, 4), (8, 4, 7, 4),
    (15, 5, 2, 1), (14, 5, 3, 2), (13, 5, 4, 3), (12, 5, 5, 3), (11, 5, 6, 3), (10, 5, 8, 4),
    (15, 6, 1, 0), (14, 6, 2, 0), (13, 6, 3, 1), (12, 6, 4, 2), (11, 6, 7, 3), (10, 6, 9, 4),
    (15, 7, 3, 0), (14, 7, 4, 1), (13, 7, 5, 2), (12, 7, 6, 2), (11, 7, 8, 3), (10, 7, 10, 4),
    (15, 8, 4, 0), (14, 8, 5, 1), (13, 8, 6, 1), (12, 8, 7, 2), (11, 8, 9, 3), (10, 8, 11, 4),
    (15, 9, 5, 0), (14, 9, 6, 0), (13, 9, 7, 1), (12, 9, 8, 2), (11, 9, 10, 3), (10, 9, 12, 4),
    (15, 10, 7, 0), (14, 10, 8, 1), (13, 10, 9, 2), (12, 10, 11, 3), (11, 10, 13, 4),
    (15, 11, 8, 0), (14, 11, 9, 1), (13, 11, 10, 2), (12, 11, 12, 3), (11, 11, 14, 4),
    (15, 12, 9, 0), (14, 12, 10, 1), (13, 12, 11, 2), (12, 12, 13, 3), (11, 12, 15, 4),
    (15, 13, 10, 0), (14, 13, 11, 1), (13, 13, 12, 2), (12, 13, 14, 3), (11, 13, 16, 4),
    (15, 14, 11, 0), (14, 14, 12, 1), (13, 14, 13, 2), (12, 14, 15, 3),
];

// Table 9-9: total_zeros for 2x2 Chroma DC (indexed by total_coeff - 1 = 0..3)
#[rustfmt::skip]
const TOTAL_ZEROS_CHROMA_DC: [&[(u16, u8, u8)]; 3] = [
    &[(1, 1, 0), (1, 2, 1), (1, 3, 2), (0, 3, 3)],
    &[(1, 1, 0), (1, 2, 1), (0, 2, 2)],
    &[(1, 1, 0), (0, 1, 1)],
];

// Tables 9-7 & 9-8: total_zeros for 4x4 blocks (indexed by total_coeff - 1 = 0..15)
#[rustfmt::skip]
const TOTAL_ZEROS_4X4: [&[(u16, u8, u8)]; 15] = [
    // total_coeff = 1
    &[
        (1, 1, 0), (3, 3, 1), (2, 3, 2), (3, 4, 3), (2, 4, 4), (3, 5, 5), (2, 5, 6),
        (3, 6, 7), (2, 6, 8), (3, 7, 9), (2, 7, 10), (3, 8, 11), (2, 8, 12),
        (3, 9, 13), (2, 9, 14), (1, 9, 15),
    ],
    // total_coeff = 2
    &[
        (7, 3, 0), (6, 3, 1), (5, 3, 2), (4, 3, 3), (3, 3, 4), (5, 4, 5), (4, 4, 6),
        (3, 4, 7), (2, 4, 8), (3, 5, 9), (2, 5, 10), (3, 6, 11), (2, 6, 12),
        (1, 6, 13), (0, 6, 14),
    ],
    // total_coeff = 3
    &[
        (5, 4, 0), (7, 3, 1), (6, 3, 2), (5, 3, 3), (4, 4, 4), (3, 4, 5), (4, 3, 6),
        (3, 3, 7), (2, 4, 8), (3, 5, 9), (2, 5, 10), (1, 6, 11), (1, 5, 12), (0, 6, 13),
    ],
    // total_coeff = 4
    &[
        (3, 5, 0), (7, 3, 1), (5, 4, 2), (4, 4, 3), (6, 3, 4), (5, 3, 5), (4, 3, 6),
        (3, 4, 7), (3, 3, 8), (2, 4, 9), (2, 5, 10), (1, 5, 11), (0, 5, 12),
    ],
    // total_coeff = 5
    &[
        (5, 4, 0), (4, 4, 1), (3, 4, 2), (7, 3, 3), (6, 3, 4), (5, 3, 5), (4, 3, 6),
        (3, 3, 7), (2, 4, 8), (1, 5, 9), (1, 4, 10), (0, 5, 11),
    ],
    // total_coeff = 6
    &[
        (1, 6, 0), (1, 5, 1), (7, 3, 2), (6, 3, 3), (5, 3, 4), (4, 3, 5), (3, 3, 6),
        (2, 3, 7), (1, 4, 8), (1, 3, 9), (0, 6, 10),
    ],
    // total_coeff = 7
    &[
        (1, 6, 0), (1, 5, 1), (5, 3, 2), (4, 3, 3), (3, 3, 4), (3, 2, 5), (2, 3, 6),
        (1, 4, 7), (1, 3, 8), (0, 6, 9),
    ],
    // total_coeff = 8
    &[
        (1, 6, 0), (1, 4, 1), (1, 3, 2), (3, 2, 3), (2, 2, 4), (1, 2, 5), (1, 5, 6),
        (0, 6, 7), (0, 3, 8),
    ],
    // total_coeff = 9
    &[(1, 6, 0), (0, 6, 1), (1, 4, 2), (3, 2, 3), (2, 2, 4), (1, 2, 5), (1, 3, 6), (0, 5, 7)],
    // total_coeff = 10
    &[(1, 5, 0), (0, 5, 1), (1, 3, 2), (3, 2, 3), (2, 2, 4), (1, 2, 5), (0, 4, 6)],
    // total_coeff = 11
    &[(0, 4, 0), (1, 4, 1), (1, 3, 2), (2, 3, 3), (3, 2, 4), (1, 1, 5)],
    // total_coeff = 12
    &[(0, 4, 0), (1, 4, 1), (1, 2, 2), (1, 1, 3), (2, 2, 4)],
    // total_coeff = 13
    &[(0, 3, 0), (1, 3, 1), (1, 2, 2), (1, 1, 3)],
    // total_coeff = 14
    &[(0, 2, 0), (1, 2, 1), (1, 1, 2)],
    // total_coeff = 15
    &[(0, 1, 0), (1, 1, 1)],
];

// Table 9-10: run_before for zeros_left = 1..=6
#[rustfmt::skip]
const RUN_BEFORE_1_TO_6: [&[(u16, u8, u8)]; 6] = [
    &[(1, 1, 0), (0, 1, 1)],
    &[(1, 1, 0), (1, 2, 1), (0, 2, 2)],
    &[(3, 2, 0), (2, 2, 1), (1, 2, 2), (0, 2, 3)],
    &[(3, 2, 0), (2, 2, 1), (1, 2, 2), (1, 3, 3), (0, 3, 4)],
    &[(3, 2, 0), (2, 2, 1), (3, 3, 2), (2, 3, 3), (1, 3, 4), (0, 3, 5)],
    &[(3, 2, 0), (0, 3, 1), (1, 3, 2), (3, 3, 3), (2, 3, 4), (5, 3, 5), (4, 3, 6)],
];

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
    // zeros_left >= 7: 3-bit code for 0..=6, or 000 + unary for >= 7
    let prefix = br.peek_bits(3)?;
    if prefix != 0 {
        br.skip_bits(3)?;
        return Ok(usize::try_from(7 - prefix).unwrap_or(0));
    }
    br.skip_bits(3)?;
    let mut run = 7_usize;
    while !br.read_bit()? {
        run += 1;
        if run > zeros_left {
            return Err(MediaError::InvalidData(format!(
                "CAVLC run_before exceeds zeros_left (run={run}, zeros_left={zeros_left})"
            )));
        }
    }
    Ok(run.min(zeros_left))
}

/// Encodes `coeff_token` `(total_coeff, trailing_ones)` per ITU-T H.264 Table 9-5.
pub(crate) fn encode_coeff_token_exact(
    bw: &mut crate::bitwriter::BitWriter,
    n_c: i8,
    total_coeff: u8,
    trailing_ones: u8,
) -> Result<()> {
    if n_c >= 8 {
        let tc = total_coeff.min(16);
        let t1 = trailing_ones.min(3).min(tc);
        if tc == 0 {
            bw.write_bits(3, 6);
        } else {
            let code = ((u32::from(tc) - 1) << 2) | u32::from(t1);
            bw.write_bits(code, 6);
        }
        return Ok(());
    }

    let table: &[(u16, u8, u8, u8)] = match n_c {
        i8::MIN..=-1 => &COEFF_TOKEN_CHROMA_DC,
        0 | 1 => &COEFF_TOKEN_NC0,
        2 | 3 => &COEFF_TOKEN_NC2,
        _ => &COEFF_TOKEN_NC4,
    };

    for &(code, len, tc, t1) in table {
        if tc == total_coeff && t1 == trailing_ones {
            bw.write_bits(u32::from(code), len);
            return Ok(());
        }
    }

    Err(MediaError::InvalidData(format!(
        "no CAVLC coeff_token encoding for nC={n_c}, tc={total_coeff}, t1={trailing_ones}"
    )))
}

/// Encodes `total_zeros` per ITU-T H.264 Tables 9-7 and 9-8.
pub(crate) fn encode_total_zeros_exact(
    bw: &mut crate::bitwriter::BitWriter,
    total_coeff: usize,
    max_num_coeff: usize,
    total_zeros: usize,
) -> Result<()> {
    let table: &[(u16, u8, u8)] = if max_num_coeff == 4 {
        TOTAL_ZEROS_CHROMA_DC[total_coeff - 1]
    } else {
        TOTAL_ZEROS_4X4[total_coeff - 1]
    };
    let tz = u8::try_from(total_zeros).unwrap_or(u8::MAX);
    for &(code, len, val) in table {
        if val == tz {
            bw.write_bits(u32::from(code), len);
            return Ok(());
        }
    }
    Err(MediaError::InvalidData(format!(
        "no CAVLC total_zeros encoding for tc={total_coeff}, max={max_num_coeff}, tz={total_zeros}"
    )))
}

/// Encodes `run_before` per ITU-T H.264 Table 9-9.
pub(crate) fn encode_run_before_exact(
    bw: &mut crate::bitwriter::BitWriter,
    zeros_left: usize,
    run_before: usize,
) {
    if zeros_left == 0 {
        return;
    }
    if zeros_left <= 6 {
        let rb = u8::try_from(run_before).unwrap_or(u8::MAX);
        for &(code, len, val) in RUN_BEFORE_1_TO_6[zeros_left - 1] {
            if val == rb {
                bw.write_bits(u32::from(code), len);
                return;
            }
        }
        return;
    }
    if run_before < 7 {
        let prefix = u32::try_from(7 - run_before).unwrap_or(1);
        bw.write_bits(prefix, 3);
    } else {
        bw.write_bits(0, 3);
        for _ in 7..run_before {
            bw.write_bit(false);
        }
        bw.write_bit(true);
    }
}

// Table 9-5: nC == -1 (2x2 Chroma DC) -> (code, len, total_coeff, trailing_ones)
#[rustfmt::skip]
const COEFF_TOKEN_CHROMA_DC: [(u16, u8, u8, u8); 14] = [
    (1, 1, 1, 1), (1, 2, 0, 0), (1, 3, 2, 2),
    (7, 6, 1, 0), (6, 6, 2, 1), (5, 6, 3, 3), (4, 6, 2, 0),
    (3, 6, 3, 0), (2, 6, 4, 0),
    (3, 7, 3, 1), (2, 7, 3, 2), (0, 7, 4, 3),
    (3, 8, 4, 1), (2, 8, 4, 2),
];

// Table 9-5: 0 <= nC < 2 (62 entries, prefix-free)
#[rustfmt::skip]
const COEFF_TOKEN_NC0: [(u16, u8, u8, u8); 62] = [
    (1, 1, 0, 0), (1, 2, 1, 1), (1, 3, 2, 2), (3, 5, 3, 3),
    (5, 6, 1, 0), (4, 6, 2, 1), (3, 6, 4, 3), (5, 7, 3, 2),
    (4, 7, 5, 3), (7, 8, 2, 0), (6, 8, 3, 1), (5, 8, 4, 2),
    (4, 8, 6, 3), (7, 9, 3, 0), (6, 9, 4, 1), (5, 9, 5, 2),
    (4, 9, 7, 3), (7, 10, 4, 0), (6, 10, 5, 1), (5, 10, 6, 2),
    (4, 10, 8, 3), (7, 11, 5, 0), (6, 11, 6, 1), (5, 11, 7, 2),
    (4, 11, 9, 3), (15, 13, 6, 0), (14, 13, 7, 1), (13, 13, 8, 2),
    (12, 13, 10, 3), (11, 13, 7, 0), (10, 13, 8, 1), (9, 13, 9, 2),
    (8, 13, 8, 0), (15, 14, 9, 0), (14, 14, 9, 1), (13, 14, 10, 2),
    (12, 14, 11, 3), (11, 14, 10, 0), (10, 14, 10, 1), (9, 14, 11, 2),
    (8, 14, 12, 3), (15, 15, 11, 0), (14, 15, 11, 1), (13, 15, 12, 2),
    (12, 15, 13, 3), (11, 15, 12, 0), (10, 15, 12, 1), (9, 15, 13, 2),
    (8, 15, 14, 3), (1, 15, 13, 1), (15, 16, 13, 0), (14, 16, 14, 1),
    (13, 16, 14, 2), (12, 16, 15, 3), (11, 16, 14, 0), (10, 16, 15, 1),
    (9, 16, 15, 2), (8, 16, 16, 3), (7, 16, 15, 0), (6, 16, 16, 1),
    (5, 16, 16, 2), (4, 16, 16, 0),
];

// Table 9-5: 2 <= nC < 4 (62 entries, prefix-free)
#[rustfmt::skip]
const COEFF_TOKEN_NC2: [(u16, u8, u8, u8); 62] = [
    (3, 2, 0, 0), (2, 2, 1, 1), (3, 3, 2, 2), (5, 4, 3, 3),
    (4, 4, 4, 3), (7, 5, 2, 1), (6, 5, 5, 3), (11, 6, 1, 0),
    (10, 6, 3, 1), (9, 6, 3, 2), (8, 6, 6, 3), (7, 6, 2, 0),
    (6, 6, 4, 1), (5, 6, 4, 2), (4, 6, 7, 3), (7, 7, 3, 0),
    (6, 7, 5, 1), (5, 7, 5, 2), (4, 7, 8, 3), (7, 8, 4, 0),
    (6, 8, 6, 1), (5, 8, 6, 2), (4, 8, 5, 0), (7, 9, 6, 0),
    (6, 9, 7, 1), (5, 9, 7, 2), (4, 9, 9, 3), (15, 11, 7, 0),
    (14, 11, 8, 1), (13, 11, 8, 2), (12, 11, 10, 3), (11, 11, 8, 0),
    (10, 11, 9, 1), (9, 11, 9, 2), (8, 11, 11, 3), (15, 12, 9, 0),
    (14, 12, 10, 1), (13, 12, 10, 2), (12, 12, 12, 3), (11, 12, 10, 0),
    (10, 12, 11, 1), (9, 12, 11, 2), (8, 12, 11, 0), (15, 13, 12, 0),
    (14, 13, 12, 1), (13, 13, 12, 2), (12, 13, 13, 3), (11, 13, 13, 0),
    (10, 13, 13, 1), (9, 13, 13, 2), (8, 13, 14, 3), (7, 13, 14, 0),
    (6, 13, 14, 2), (1, 13, 15, 3), (11, 14, 14, 1), (10, 14, 15, 2),
    (9, 14, 15, 0), (8, 14, 15, 1), (7, 14, 16, 0), (6, 14, 16, 1),
    (5, 14, 16, 2), (4, 14, 16, 3),
];

// Table 9-5: 4 <= nC < 8 (62 entries, prefix-free)
#[rustfmt::skip]
const COEFF_TOKEN_NC4: [(u16, u8, u8, u8); 62] = [
    (15, 4, 0, 0), (14, 4, 1, 1), (13, 4, 2, 2), (12, 4, 3, 3),
    (11, 4, 4, 3), (10, 4, 5, 3), (9, 4, 6, 3), (8, 4, 7, 3),
    (15, 5, 2, 1), (14, 5, 3, 2), (13, 5, 8, 3), (12, 5, 3, 1),
    (11, 5, 4, 2), (10, 5, 4, 1), (9, 5, 5, 2), (8, 5, 5, 1),
    (15, 6, 1, 0), (14, 6, 6, 1), (13, 6, 6, 2), (12, 6, 9, 3),
    (11, 6, 2, 0), (10, 6, 7, 1), (9, 6, 7, 2), (8, 6, 3, 0),
    (15, 7, 4, 0), (14, 7, 8, 1), (13, 7, 8, 2), (12, 7, 10, 3),
    (11, 7, 5, 0), (10, 7, 9, 2), (9, 7, 6, 0), (8, 7, 7, 0),
    (15, 8, 8, 0), (14, 8, 9, 1), (13, 8, 10, 2), (12, 8, 11, 3),
    (11, 8, 9, 0), (10, 8, 10, 1), (9, 8, 11, 2), (8, 8, 12, 3),
    (15, 9, 10, 0), (14, 9, 11, 1), (13, 9, 12, 2), (12, 9, 13, 3),
    (11, 9, 11, 0), (10, 9, 12, 1), (9, 9, 13, 2), (8, 9, 12, 0),
    (7, 9, 13, 1), (13, 10, 13, 0), (12, 10, 14, 1), (11, 10, 14, 2),
    (10, 10, 14, 3), (9, 10, 14, 0), (8, 10, 15, 1), (7, 10, 15, 2),
    (6, 10, 15, 3), (5, 10, 15, 0), (4, 10, 16, 1), (3, 10, 16, 2),
    (2, 10, 16, 3), (1, 10, 16, 0),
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
        (1, 6, 0), (1, 4, 1), (1, 5, 2), (3, 3, 3), (3, 2, 4), (2, 2, 5), (2, 3, 6),
        (1, 3, 7), (0, 6, 8),
    ],
    // total_coeff = 9
    &[(1, 6, 0), (0, 6, 1), (1, 4, 2), (3, 2, 3), (2, 2, 4), (1, 3, 5), (1, 2, 6), (1, 5, 7)],
    // total_coeff = 10
    &[(1, 5, 0), (0, 5, 1), (1, 3, 2), (3, 2, 3), (2, 2, 4), (1, 2, 5), (1, 4, 6)],
    // total_coeff = 11
    &[(0, 4, 0), (1, 4, 1), (1, 3, 2), (2, 3, 3), (1, 1, 4), (3, 3, 5)],
    // total_coeff = 12
    &[(0, 4, 0), (1, 4, 1), (1, 2, 2), (1, 1, 3), (1, 3, 4)],
    // total_coeff = 13
    &[(0, 3, 0), (1, 3, 1), (1, 1, 2), (1, 2, 3)],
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

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_prefix_free(name: &str, entries: &[(u16, u8, u8, u8)]) {
        for (i, &(c1, l1, _, _)) in entries.iter().enumerate() {
            for (j, &(c2, l2, _, _)) in entries.iter().enumerate() {
                if i == j || l1 > l2 {
                    continue;
                }
                let shifted = u32::from(c2) >> (l2 - l1);
                assert_ne!(
                    u32::from(c1),
                    shifted,
                    "{name}: entry {i} ({c1:#b}, len {l1}) is a prefix of entry {j} ({c2:#b}, len {l2})"
                );
            }
        }
    }

    fn assert_prefix_free_3(name: &str, entries: &[(u16, u8, u8)]) {
        for (i, &(c1, l1, _)) in entries.iter().enumerate() {
            for (j, &(c2, l2, _)) in entries.iter().enumerate() {
                if i == j || l1 > l2 {
                    continue;
                }
                let shifted = u32::from(c2) >> (l2 - l1);
                assert_ne!(
                    u32::from(c1),
                    shifted,
                    "{name}: entry {i} ({c1:#b}, len {l1}) is a prefix of entry {j} ({c2:#b}, len {l2})"
                );
            }
        }
    }

    #[test]
    fn coeff_token_tables_are_prefix_free() {
        assert_prefix_free("CHROMA_DC", &COEFF_TOKEN_CHROMA_DC);
        assert_prefix_free("NC0", &COEFF_TOKEN_NC0);
        assert_prefix_free("NC2", &COEFF_TOKEN_NC2);
        assert_prefix_free("NC4", &COEFF_TOKEN_NC4);
        for (i, t) in TOTAL_ZEROS_CHROMA_DC.iter().enumerate() {
            assert_prefix_free_3(&format!("TZ_DC_{i}"), t);
        }
        for (i, t) in TOTAL_ZEROS_4X4.iter().enumerate() {
            assert_prefix_free_3(&format!("TZ_4X4_{i}"), t);
        }
        for (i, t) in RUN_BEFORE_1_TO_6.iter().enumerate() {
            assert_prefix_free_3(&format!("RB_{i}"), t);
        }
    }

    #[test]
    fn coeff_token_tables_cover_all_62_pairs() {
        for (name, table) in [
            ("NC0", &COEFF_TOKEN_NC0[..]),
            ("NC2", &COEFF_TOKEN_NC2[..]),
            ("NC4", &COEFF_TOKEN_NC4[..]),
        ] {
            assert_eq!(table.len(), 62, "{name} must have 62 entries");
            let mut seen = std::collections::BTreeSet::new();
            for &(_, _, tc, t1) in table {
                assert!(
                    tc <= 16 && t1 <= 3 && t1 <= tc,
                    "{name}: invalid ({tc}, {t1})"
                );
                assert!(seen.insert((tc, t1)), "{name}: duplicate ({tc}, {t1})");
            }
            assert_eq!(seen.len(), 62, "{name}: missing pairs");
        }
    }
}

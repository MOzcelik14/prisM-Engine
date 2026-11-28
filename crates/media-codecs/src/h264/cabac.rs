//! H.264 CABAC arithmetic decoding engine (ITU-T H.264 §9.3).

use media_core::{MediaError, Result};

/// CABAC probability context model (`pStateIdx` in `0..=63`, `valMPS` in `0..=1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextModel {
    /// Probability state index (`0..=63`).
    pub state: u8,
    /// Most probable symbol (`0` or `1`).
    pub mps: u8,
}

impl ContextModel {
    /// Initializes a context model from `(m, n)` weights and `slice_qp` per ITU-T H.264 §9.3.1.1.
    pub fn init(m: i32, n: i32, slice_qp: i32) -> Self {
        let qp = slice_qp.clamp(0, 51);
        let pre_ctx_state = (((m * qp) >> 4) + n).clamp(1, 126);
        if pre_ctx_state <= 63 {
            Self {
                state: u8::try_from(63 - pre_ctx_state).unwrap_or(0),
                mps: 0,
            }
        } else {
            Self {
                state: u8::try_from(pre_ctx_state - 64).unwrap_or(0),
                mps: 1,
            }
        }
    }
}

/// ITU-T H.264 §9.3.3.2 binary arithmetic decoding engine.
#[derive(Debug)]
pub struct CabacDecoder<'a> {
    data: &'a [u8],
    byte_pos: usize,
    cod_i_range: u16,
    cod_i_offset: u16,
    bits_left: u8,
    bit_buf: u16,
}

impl<'a> CabacDecoder<'a> {
    /// Initializes the CABAC engine from a byte-aligned slice RBSP starting at `byte_pos = 0`.
    pub fn new(data: &'a [u8]) -> Result<Self> {
        if data.len() < 2 {
            return Err(MediaError::UnexpectedEof);
        }
        let cod_i_offset = u16::from_be_bytes([data[0], data[1]]);
        Ok(Self {
            data,
            byte_pos: 2,
            cod_i_range: 510,
            cod_i_offset,
            bits_left: 0,
            bit_buf: 0,
        })
    }

    /// Decodes a single regular context-modeled bin (`DecodeDecision`, §9.3.3.2.1).
    pub fn decode_decision(&mut self, ctx: &mut ContextModel) -> Result<u8> {
        let state = usize::from(ctx.state.min(63));
        let q_cod_i_range_idx = usize::from((self.cod_i_range >> 6) & 3);
        let cod_i_range_lps = u16::from(RANGE_TAB_LPS[state][q_cod_i_range_idx]);
        self.cod_i_range -= cod_i_range_lps;

        let bin_val = if self.cod_i_offset >= self.cod_i_range {
            // LPS path
            let lps_bin = 1 - ctx.mps;
            self.cod_i_offset -= self.cod_i_range;
            self.cod_i_range = cod_i_range_lps;

            if ctx.state == 0 {
                ctx.mps = 1 - ctx.mps;
            }
            ctx.state = TRANS_IDX_LPS[state];
            lps_bin
        } else {
            // MPS path
            let mps_bin = ctx.mps;
            ctx.state = TRANS_IDX_MPS[state];
            mps_bin
        };

        self.renormalize()?;
        Ok(bin_val)
    }

    /// Decodes an equiprobable bypass bin (`DecodeBypass`, §9.3.3.2.3).
    pub fn decode_bypass(&mut self) -> Result<u8> {
        let bit = self.read_one_bit()?;
        self.cod_i_offset = (self.cod_i_offset << 1) | u16::from(bit);
        if self.cod_i_offset >= self.cod_i_range {
            self.cod_i_offset -= self.cod_i_range;
            Ok(1)
        } else {
            Ok(0)
        }
    }

    /// Decodes the `end_of_slice_flag` / `I_PCM` terminating bin (`DecodeTerminate`, §9.3.3.2.4).
    pub fn decode_terminate(&mut self) -> Result<u8> {
        self.cod_i_range -= 2;
        if self.cod_i_offset >= self.cod_i_range {
            Ok(1)
        } else {
            self.renormalize()?;
            Ok(0)
        }
    }

    fn renormalize(&mut self) -> Result<()> {
        while self.cod_i_range < 256 {
            self.cod_i_range <<= 1;
            let bit = self.read_one_bit()?;
            self.cod_i_offset = (self.cod_i_offset << 1) | u16::from(bit);
        }
        Ok(())
    }

    fn read_one_bit(&mut self) -> Result<u8> {
        if self.bits_left == 0 {
            if self.byte_pos >= self.data.len() {
                return Err(MediaError::UnexpectedEof);
            }
            self.bit_buf = u16::from(self.data[self.byte_pos]);
            self.byte_pos += 1;
            self.bits_left = 8;
        }
        self.bits_left -= 1;
        Ok(((self.bit_buf >> self.bits_left) & 1) as u8)
    }
}

/// ITU-T H.264 Table 9-44: `rangeTabLPS` `[pStateIdx][qCodIRangeIdx]`.
#[rustfmt::skip]
const RANGE_TAB_LPS: [[u8; 4]; 64] = [
    [128, 176, 208, 240], [128, 167, 197, 227], [128, 158, 187, 216], [123, 150, 178, 205],
    [116, 142, 169, 195], [111, 135, 160, 185], [105, 128, 152, 175], [100, 122, 144, 166],
    [ 95, 116, 137, 158], [ 90, 110, 130, 150], [ 85, 104, 123, 142], [ 81,  99, 117, 135],
    [ 77,  94, 111, 128], [ 73,  89, 105, 122], [ 69,  85, 100, 116], [ 66,  80,  95, 110],
    [ 62,  76,  90, 104], [ 59,  72,  86,  99], [ 56,  69,  81,  94], [ 53,  65,  77,  89],
    [ 51,  62,  73,  85], [ 48,  59,  69,  80], [ 46,  56,  66,  76], [ 43,  53,  63,  72],
    [ 41,  50,  59,  69], [ 39,  48,  56,  65], [ 37,  45,  54,  62], [ 35,  43,  51,  59],
    [ 33,  41,  48,  56], [ 32,  39,  46,  53], [ 30,  37,  43,  50], [ 29,  35,  41,  48],
    [ 27,  33,  39,  45], [ 26,  31,  37,  43], [ 24,  30,  35,  41], [ 23,  28,  33,  39],
    [ 22,  27,  32,  37], [ 21,  26,  30,  35], [ 20,  24,  29,  33], [ 19,  23,  27,  31],
    [ 18,  22,  26,  30], [ 17,  21,  25,  28], [ 16,  20,  23,  27], [ 15,  19,  22,  25],
    [ 14,  18,  21,  24], [ 14,  17,  20,  23], [ 13,  16,  19,  22], [ 12,  15,  18,  21],
    [ 12,  14,  17,  20], [ 11,  14,  16,  19], [ 11,  13,  15,  18], [ 10,  12,  15,  17],
    [ 10,  12,  14,  16], [  9,  11,  13,  15], [  9,  11,  12,  14], [  8,  10,  12,  14],
    [  8,   9,  11,  13], [  7,   9,  11,  12], [  7,   9,  10,  12], [  7,   8,  10,  11],
    [  6,   8,   9,  11], [  6,   7,   9,  10], [  6,   7,   8,   9], [  2,   2,   2,   2],
];

/// ITU-T H.264 Table 9-45: `transIdxLPS`.
#[rustfmt::skip]
const TRANS_IDX_LPS: [u8; 64] = [
     0,  0,  1,  2,  2,  4,  4,  5,  6,  7,  8,  9,  9, 11, 11, 12,
    13, 13, 15, 15, 16, 16, 18, 18, 19, 19, 21, 21, 22, 22, 23, 24,
    24, 25, 26, 26, 27, 27, 28, 29, 29, 30, 30, 30, 31, 32, 32, 33,
    33, 33, 34, 34, 35, 35, 35, 36, 36, 36, 37, 37, 37, 38, 38, 63,
];

/// ITU-T H.264 Table 9-45: `transIdxMPS`.
#[rustfmt::skip]
const TRANS_IDX_MPS: [u8; 64] = [
     1,  2,  3,  4,  5,  6,  7,  8,  9, 10, 11, 12, 13, 14, 15, 16,
    17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32,
    33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48,
    49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 62, 63,
];

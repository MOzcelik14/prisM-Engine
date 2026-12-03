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
    ///
    /// Reads the initial 9-bit `codIOffset` per ITU-T H.264 §9.3.1.2 and leaves the
    /// remaining 7 bits of `data[1]` buffered for subsequent renormalization/bypass reads.
    pub fn new(data: &'a [u8]) -> Result<Self> {
        if data.len() < 2 {
            return Err(MediaError::UnexpectedEof);
        }
        let cod_i_offset = (u16::from(data[0]) << 1) | (u16::from(data[1]) >> 7);
        Ok(Self {
            data,
            byte_pos: 2,
            cod_i_range: 510,
            cod_i_offset,
            bits_left: 7,
            bit_buf: u16::from(data[1]),
        })
    }

    /// Decodes a single regular context-modeled bin (`DecodeDecision`, §9.3.3.2.1).
    #[inline]
    pub fn decode_decision(&mut self, ctx: &mut ContextModel) -> Result<u8> {
        let state = usize::from(ctx.state & 63);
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
    #[inline]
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
    #[inline]
    pub fn decode_terminate(&mut self) -> Result<u8> {
        self.cod_i_range -= 2;
        if self.cod_i_offset >= self.cod_i_range {
            Ok(1)
        } else {
            self.renormalize()?;
            Ok(0)
        }
    }

    /// Decodes a `UEGk` (`k = 0` or `k = 3`) bypass suffix (ITU-T H.264 §9.3.2.3).
    pub fn decode_egk_bypass(&mut self, k: u8) -> Result<u32> {
        let mut order = u32::from(k);
        let mut prefix = 0_u32;
        while self.decode_bypass()? != 0 {
            prefix = prefix.saturating_add(1_u32 << order);
            order += 1;
            if order > 30 {
                return Err(MediaError::InvalidData(
                    "CABAC UEGk prefix overflow".to_owned(),
                ));
            }
        }
        let mut suffix = 0_u32;
        for _ in 0..order {
            suffix = (suffix << 1) | u32::from(self.decode_bypass()?);
        }
        Ok(prefix.saturating_add(suffix))
    }

    /// Consumes byte-alignment and `count` raw `I_PCM` bytes after `decode_terminate() == 1`,
    /// then re-initializes the CABAC engine from the bytes following the `I_PCM` payload.
    pub fn read_ipcm_and_reinit(&mut self, count: usize) -> Result<&'a [u8]> {
        // After DecodeTerminate(1), encoder wrote >= (bits_pulled + 1) padded to byte alignment.
        let pcm_start = if self.bits_left == 0 {
            self.byte_pos + 1
        } else {
            self.byte_pos
        };
        let pcm_end = pcm_start
            .checked_add(count)
            .ok_or_else(|| MediaError::InvalidData("I_PCM byte offset overflow".to_owned()))?;
        if pcm_end > self.data.len() {
            return Err(MediaError::UnexpectedEof);
        }
        let pcm_bytes = &self.data[pcm_start..pcm_end];
        if pcm_end + 2 <= self.data.len() {
            *self = Self::new(&self.data[pcm_end..])?;
        } else {
            self.byte_pos = pcm_end;
            self.bits_left = 0;
        }
        Ok(pcm_bytes)
    }

    #[inline]
    fn renormalize(&mut self) -> Result<()> {
        if self.cod_i_range < 256 {
            let shift = u8::try_from(self.cod_i_range.leading_zeros())
                .unwrap_or(16)
                .saturating_sub(7);
            if self.bits_left >= shift {
                self.cod_i_range <<= shift;
                self.bits_left -= shift;
                let mask = (1_u16 << shift) - 1;
                self.cod_i_offset =
                    (self.cod_i_offset << shift) | ((self.bit_buf >> self.bits_left) & mask);
            } else {
                self.renormalize_slow()?;
            }
        }
        Ok(())
    }

    #[cold]
    fn renormalize_slow(&mut self) -> Result<()> {
        while self.cod_i_range < 256 {
            self.cod_i_range <<= 1;
            let bit = self.read_one_bit()?;
            self.cod_i_offset = (self.cod_i_offset << 1) | u16::from(bit);
        }
        Ok(())
    }

    #[inline]
    fn read_one_bit(&mut self) -> Result<u8> {
        if self.bits_left == 0 {
            self.refill_byte()?;
        }
        self.bits_left -= 1;
        Ok(((self.bit_buf >> self.bits_left) & 1) as u8)
    }

    #[cold]
    fn refill_byte(&mut self) -> Result<()> {
        if self.byte_pos >= self.data.len() {
            return Err(MediaError::UnexpectedEof);
        }
        self.bit_buf = u16::from(self.data[self.byte_pos]);
        self.byte_pos += 1;
        self.bits_left = 8;
        Ok(())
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

//! MSB-first bitstream reader with ITU-T H.264 Exp-Golomb decoding.

use media_core::{MediaError, Result};

/// Zero-copy, MSB-first bitstream reader over an in-memory byte slice.
///
/// Designed for parsing H.264/AVC NAL headers, SPS/PPS, slice headers, and
/// other variable-length bitstreams without heap allocation.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    /// Current bit offset from the start of `data`.
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    /// Creates a new `BitReader` positioned at bit 0 of `data`.
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    /// Returns the total number of unread bits remaining.
    pub fn bits_remaining(&self) -> usize {
        self.data
            .len()
            .saturating_mul(8)
            .saturating_sub(self.bit_pos)
    }

    /// Returns the number of whole unread bytes remaining from the current bit position.
    pub fn bytes_remaining(&self) -> usize {
        self.bits_remaining() / 8
    }

    /// Returns the current bit offset from the start of the slice.
    pub const fn bit_position(&self) -> usize {
        self.bit_pos
    }

    /// Returns `true` if the reader is currently aligned to a byte boundary.
    pub const fn is_byte_aligned(&self) -> bool {
        self.bit_pos % 8 == 0
    }

    /// Advances to the next byte boundary if not already aligned.
    pub fn align_to_byte(&mut self) {
        let rem = self.bit_pos % 8;
        if rem != 0 {
            self.bit_pos = self
                .bit_pos
                .saturating_add(8 - rem)
                .min(self.data.len().saturating_mul(8));
        }
    }

    /// Reads a single bit.
    pub fn read_bit(&mut self) -> Result<bool> {
        if self.bits_remaining() == 0 {
            return Err(MediaError::UnexpectedEof);
        }
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Ok(((self.data[byte_idx] >> bit_idx) & 1) != 0)
    }

    /// Reads `count` bits (`0..=32`) in MSB-first order as a `u32`.
    pub fn read_bits(&mut self, count: u8) -> Result<u32> {
        let val = self.peek_bits(count)?;
        self.bit_pos += usize::from(count);
        Ok(val)
    }

    /// Peeks `count` bits (`0..=32`) in MSB-first order without advancing the cursor.
    pub fn peek_bits(&self, count: u8) -> Result<u32> {
        if count > 32 {
            return Err(MediaError::InvalidData(format!(
                "cannot read {count} bits into u32 (max 32)"
            )));
        }
        let n = usize::from(count);
        if self.bits_remaining() < n {
            return Err(MediaError::UnexpectedEof);
        }
        if count == 0 {
            return Ok(0);
        }

        let mut acc: u32 = 0;
        let mut pos = self.bit_pos;
        let mut remaining = n;

        while remaining > 0 {
            let byte_idx = pos / 8;
            let bit_offset = pos % 8;
            let bits_in_byte = (8 - bit_offset).min(remaining);
            let shift = 8 - bit_offset - bits_in_byte;
            let mask = u8::MAX >> (8 - bits_in_byte);
            let chunk = u32::from((self.data[byte_idx] >> shift) & mask);

            acc = (acc << bits_in_byte) | chunk;
            pos += bits_in_byte;
            remaining -= bits_in_byte;
        }

        Ok(acc)
    }

    /// Reads `count` bits (`0..=64`) in MSB-first order as a `u64`.
    pub fn read_bits_u64(&mut self, count: u8) -> Result<u64> {
        if count > 64 {
            return Err(MediaError::InvalidData(format!(
                "cannot read {count} bits into u64 (max 64)"
            )));
        }
        if count <= 32 {
            return self.read_bits(count).map(u64::from);
        }
        let high_bits = count - 32;
        let high = u64::from(self.read_bits(high_bits)?);
        let low = u64::from(self.read_bits(32)?);
        Ok((high << 32) | low)
    }

    /// Skips `count` bits forward.
    pub fn skip_bits(&mut self, count: usize) -> Result<()> {
        if self.bits_remaining() < count {
            return Err(MediaError::UnexpectedEof);
        }
        self.bit_pos += count;
        Ok(())
    }

    /// Reads an unsigned Exp-Golomb coded integer `ue(v)` (ITU-T H.264 §9.1).
    ///
    /// Rejects malformed codes with more than 31 leading zero bits or values
    /// exceeding `u32::MAX`.
    pub fn read_ue(&mut self) -> Result<u32> {
        let mut leading_zeros: u8 = 0;
        while !self.read_bit()? {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return Err(MediaError::InvalidData(
                    "Exp-Golomb ue(v) leading zeros exceed 31 bits".to_owned(),
                ));
            }
        }
        if leading_zeros == 0 {
            return Ok(0);
        }
        let suffix = u64::from(self.read_bits(leading_zeros)?);
        let value = ((1_u64 << leading_zeros) - 1) + suffix;
        u32::try_from(value)
            .map_err(|_| MediaError::InvalidData("Exp-Golomb ue(v) value overflows u32".to_owned()))
    }

    /// Reads a signed Exp-Golomb coded integer `se(v)` (ITU-T H.264 §9.1.1).
    pub fn read_se(&mut self) -> Result<i32> {
        let code_num = i64::from(self.read_ue()?);
        let signed = if code_num == 0 {
            0
        } else if code_num % 2 == 1 {
            (code_num + 1) / 2
        } else {
            -(code_num / 2)
        };
        i32::try_from(signed)
            .map_err(|_| MediaError::InvalidData("Exp-Golomb se(v) value overflows i32".to_owned()))
    }

    /// Aligns to the next byte boundary (if needed) and returns a zero-copy slice
    /// of `count` bytes.
    pub fn read_aligned_bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        self.align_to_byte();
        let byte_pos = self.bit_pos / 8;
        let end = byte_pos
            .checked_add(count)
            .ok_or(MediaError::UnexpectedEof)?;
        if end > self.data.len() {
            return Err(MediaError::UnexpectedEof);
        }
        self.bit_pos = end * 8;
        Ok(&self.data[byte_pos..end])
    }
}

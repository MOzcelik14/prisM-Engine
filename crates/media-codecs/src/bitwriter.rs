//! MSB-first bitstream writer with ITU-T H.264 Exp-Golomb and RBSP-to-NAL escaping.

/// MSB-first bit writer for H.264/AVC and AAC bitstreams.
#[derive(Debug, Default, Clone)]
pub struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    /// Creates an empty `BitWriter`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the total number of bits written so far.
    pub fn bit_len(&self) -> usize {
        self.bytes.len() * 8 + usize::from(self.bits_in_cur)
    }

    /// Writes a single bit (`0` or `1`).
    #[inline]
    pub fn write_bit(&mut self, bit: bool) {
        self.cur = (self.cur << 1) | u8::from(bit);
        self.bits_in_cur += 1;
        if self.bits_in_cur == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.bits_in_cur = 0;
        }
    }

    /// Writes the lowest `n` bits of `val` in MSB-first order (`0..=32`).
    #[inline]
    pub fn write_bits(&mut self, val: u32, n: u8) {
        for shift in (0..n).rev() {
            self.write_bit(((val >> shift) & 1) != 0);
        }
    }

    /// Writes an unsigned Exp-Golomb coded integer `ue(v)` (ITU-T H.264 §9.1).
    pub fn write_ue(&mut self, val: u32) {
        let code_num = val + 1;
        let bit_len = 32 - code_num.leading_zeros();
        let leading_zeros = u8::try_from(bit_len - 1).unwrap_or(0);
        self.write_bits(0, leading_zeros);
        self.write_bits(code_num, u8::try_from(bit_len).unwrap_or(1));
    }

    /// Writes a signed Exp-Golomb coded integer `se(v)` (ITU-T H.264 §9.1.1).
    pub fn write_se(&mut self, val: i32) {
        let code_num = if val <= 0 {
            val.unsigned_abs().saturating_mul(2)
        } else {
            val.unsigned_abs().saturating_mul(2).saturating_sub(1)
        };
        self.write_ue(code_num);
    }

    /// Pads with zero bits until byte-aligned.
    pub fn align_to_byte(&mut self) {
        if self.bits_in_cur > 0 {
            let rem = 8 - self.bits_in_cur;
            self.write_bits(0, rem);
        }
    }

    /// Writes RBSP trailing bits (`rbsp_stop_one_bit = 1` followed by zero alignment bits).
    pub fn write_rbsp_trailing_bits(&mut self) {
        self.write_bit(true);
        self.align_to_byte();
    }

    /// Finishes writing (zero-padding any partial trailing byte) and returns the raw bytes.
    pub fn into_bytes(mut self) -> Vec<u8> {
        self.align_to_byte();
        self.bytes
    }

    /// Converts RBSP bytes into an H.264 NAL unit with `nal_header` and `0x03`
    /// emulation-prevention bytes per ITU-T H.264 §7.4.1.
    pub fn rbsp_to_nal(nal_header: u8, rbsp: &[u8]) -> Vec<u8> {
        let mut nal = Vec::with_capacity(rbsp.len() + 8);
        nal.push(nal_header);
        let mut zero_count = 0_u8;
        for &b in rbsp {
            if zero_count >= 2 && b <= 0x03 {
                nal.push(0x03);
                zero_count = 0;
            }
            nal.push(b);
            if b == 0x00 {
                zero_count = zero_count.saturating_add(1);
            } else {
                zero_count = 0;
            }
        }
        nal
    }
}

#[cfg(test)]
mod tests {
    use media_io::BitReader;

    use super::BitWriter;

    #[test]
    fn bitwriter_roundtrips_with_bitreader_ue_se() {
        let mut bw = BitWriter::new();
        bw.write_bits(0b10110, 5);
        for v in [0_u32, 1, 2, 7, 15, 255] {
            bw.write_ue(v);
        }
        for s in [0_i32, 1, -1, 5, -12, 42] {
            bw.write_se(s);
        }
        bw.write_rbsp_trailing_bits();
        let bytes = bw.into_bytes();

        let mut br = BitReader::new(&bytes);
        assert_eq!(br.read_bits(5).expect("bits"), 0b10110);
        for v in [0_u32, 1, 2, 7, 15, 255] {
            assert_eq!(br.read_ue().expect("ue"), v);
        }
        for s in [0_i32, 1, -1, 5, -12, 42] {
            assert_eq!(br.read_se().expect("se"), s);
        }
    }
}

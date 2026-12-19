//! Native Rust FLAC lossless audio [`Encoder`] (RFC 9639 / Xiph FLAC).

use std::collections::VecDeque;

use media_audio::{ChannelLayout, SampleFormat, SampleLayout, convert_audio_frame};
use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaType, Packet, PacketFlags, Result,
    StreamId, TimeBase,
};

use crate::bitwriter::BitWriter;
use crate::decoder::DecodedFrame;
use crate::encoder::Encoder;

const DEFAULT_BLOCK_SIZE: usize = 1152;
const MAX_BLOCK_SIZE: usize = 65_535;
const MAX_CHANNELS: u16 = 8;

/// Configuration for [`FlacEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlacEncoderConfig {
    /// Audio sample rate in Hz (e.g. `44_100` or `48_000`).
    pub sample_rate: u32,
    /// Number of audio channels (`1..=8`).
    pub channels: u16,
    /// Samples per channel per encoded FLAC frame (defaults to `1152`).
    pub block_size: usize,
}

impl FlacEncoderConfig {
    /// Creates a 16-bit lossless FLAC encoder configuration.
    pub const fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate,
            channels,
            block_size: DEFAULT_BLOCK_SIZE,
        }
    }
}

/// Native Rust lossless FLAC encoder supporting `CONSTANT`, `FIXED` (orders 0..=4 + Rice),
/// and `VERBATIM` subframes with RFC 9639 CRC-8/CRC-16 checksums.
pub struct FlacEncoder {
    sample_rate: u32,
    channels: usize,
    block_size: usize,
    pending_pcm: Vec<i16>,
    out_packets: VecDeque<Packet>,
    frame_number: u64,
    total_samples: u64,
    min_frame_size: u32,
    max_frame_size: u32,
    flushed: bool,
    time_base: TimeBase,
}

impl FlacEncoder {
    /// Creates a new [`FlacEncoder`] from `config`.
    pub fn new(config: FlacEncoderConfig) -> Result<Self> {
        if config.sample_rate == 0 || config.sample_rate > 655_350 {
            return Err(MediaError::InvalidData(format!(
                "unsupported FLAC sample_rate: {}",
                config.sample_rate
            )));
        }
        if config.channels == 0 || config.channels > MAX_CHANNELS {
            return Err(MediaError::InvalidData(format!(
                "unsupported FLAC channels: {}",
                config.channels
            )));
        }
        let block_size = config.block_size.clamp(16, MAX_BLOCK_SIZE);
        let time_base = TimeBase::new(1, config.sample_rate)?;
        Ok(Self {
            sample_rate: config.sample_rate,
            channels: usize::from(config.channels),
            block_size,
            pending_pcm: Vec::new(),
            out_packets: VecDeque::new(),
            frame_number: 0,
            total_samples: 0,
            min_frame_size: u32::MAX,
            max_frame_size: 0,
            flushed: false,
            time_base,
        })
    }

    /// Creates a [`FlacEncoder`] from container [`CodecParameters`].
    pub fn from_codec_parameters(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Flac {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }
        let au = params.audio.as_ref().ok_or_else(|| {
            MediaError::InvalidData("FLAC encoder requires audio CodecParameters".to_owned())
        })?;
        Self::new(FlacEncoderConfig::new(au.sample_rate, au.channels))
    }

    /// Builds the 34-byte `STREAMINFO` metadata block payload.
    pub fn streaminfo_block(&self) -> [u8; 34] {
        let mut out = [0_u8; 34];
        #[allow(clippy::cast_possible_truncation)]
        let bs_u16 = self.block_size as u16;
        out[0..2].copy_from_slice(&bs_u16.to_be_bytes());
        out[2..4].copy_from_slice(&bs_u16.to_be_bytes());

        let min_fs = if self.min_frame_size == u32::MAX {
            0
        } else {
            self.min_frame_size
        };
        out[4..7].copy_from_slice(&min_fs.to_be_bytes()[1..4]);
        out[7..10].copy_from_slice(&self.max_frame_size.to_be_bytes()[1..4]);

        // 20-bit sample_rate | 3-bit (channels - 1) | 5-bit (bps - 1) | 36-bit total_samples
        let sr = u64::from(self.sample_rate) & 0xFFFFF;
        let ch = ((self.channels as u64).saturating_sub(1)) & 0x07;
        let bps = 15_u64; // 16 - 1
        let total = self.total_samples & 0x000F_FFFF_FFFF;
        let packed = (sr << 44) | (ch << 41) | (bps << 36) | total;
        out[10..18].copy_from_slice(&packed.to_be_bytes());
        // Bytes 18..34 remain zeroed MD5 (optional per RFC 9639).
        out
    }

    /// Builds the 42-byte native `.flac` file header (`"fLaC"` + final `STREAMINFO` block).
    pub fn stream_header(&self) -> [u8; 42] {
        let mut hdr = [0_u8; 42];
        hdr[0..4].copy_from_slice(b"fLaC");
        hdr[4] = 0x80; // is_last = 1, block_type = 0 (STREAMINFO)
        hdr[5..8].copy_from_slice(&34_u32.to_be_bytes()[1..4]);
        hdr[8..42].copy_from_slice(&self.streaminfo_block());
        hdr
    }

    /// Returns the [`CodecParameters`] describing this encoder's output stream.
    pub fn codec_parameters(&self) -> CodecParameters {
        #[allow(clippy::cast_possible_truncation)]
        CodecParameters {
            codec_id: CodecId::Flac,
            media_type: MediaType::Audio,
            bit_rate: None,
            extra_data: self.streaminfo_block().to_vec(),
            video: None,
            audio: Some(AudioParameters {
                sample_rate: self.sample_rate,
                channels: self.channels as u16,
            }),
        }
    }

    fn drain_blocks(&mut self, flush_partial: bool) {
        let needed_samples = self.block_size * self.channels;
        while self.pending_pcm.len() >= needed_samples
            || (flush_partial && !self.pending_pcm.is_empty())
        {
            let take_samples = if self.pending_pcm.len() >= needed_samples {
                self.block_size
            } else {
                self.pending_pcm.len() / self.channels
            };
            if take_samples == 0 {
                break;
            }
            let drain_len = take_samples * self.channels;
            let block: Vec<i16> = self.pending_pcm.drain(..drain_len).collect();
            let pkt_bytes = self.encode_block(&block, take_samples);
            let size_u32 = u32::try_from(pkt_bytes.len()).unwrap_or(u32::MAX);
            self.min_frame_size = self.min_frame_size.min(size_u32);
            self.max_frame_size = self.max_frame_size.max(size_u32);

            let pts = i64::try_from(self.total_samples).unwrap_or(i64::MAX);
            let dur = i64::try_from(take_samples).unwrap_or(i64::MAX);
            self.total_samples = self.total_samples.saturating_add(take_samples as u64);
            self.frame_number = self.frame_number.saturating_add(1);

            let mut pkt = Packet::new(StreamId(0), pkt_bytes, self.time_base);
            pkt.pts = Some(pts);
            pkt.dts = Some(pts);
            pkt.duration = Some(dur);
            pkt.flags = PacketFlags::KEYFRAME;
            self.out_packets.push_back(pkt);
        }
    }

    fn encode_block(&self, interleaved: &[i16], block_samples: usize) -> Vec<u8> {
        let mut bw = BitWriter::new();
        // Frame header: sync (0x3FFE, 14 bits) + reserved (0) + blocking strategy (0 = fixed)
        bw.write_bits(0x3FFE, 14);
        bw.write_bit(false);
        bw.write_bit(false);

        let (bs_code, bs_ext) = block_size_code(block_samples);
        let (sr_code, sr_ext) = sample_rate_code(self.sample_rate);
        bw.write_bits(u32::from(bs_code), 4);
        bw.write_bits(u32::from(sr_code), 4);

        let ch_assign = u32::try_from(self.channels.saturating_sub(1)).unwrap_or(0);
        bw.write_bits(ch_assign, 4);
        bw.write_bits(4, 3); // 16 bits per sample
        bw.write_bit(false); // reserved

        write_utf8_u64(&mut bw, self.frame_number);

        if let Some((val, bits)) = bs_ext {
            bw.write_bits(val, bits);
        }
        if let Some((val, bits)) = sr_ext {
            bw.write_bits(val, bits);
        }

        let header_bytes = bw.clone().into_bytes();
        let crc8 = flac_crc8(&header_bytes);
        bw.write_bits(u32::from(crc8), 8);

        // Encode each channel subframe
        let mut ch_samples = vec![0_i32; block_samples];
        for ch in 0..self.channels {
            for (s, dst) in ch_samples.iter_mut().enumerate() {
                *dst = i32::from(interleaved[s * self.channels + ch]);
            }
            encode_subframe(&mut bw, &ch_samples);
        }

        bw.align_to_byte();
        let frame_without_crc = bw.into_bytes();
        let crc16 = flac_crc16(&frame_without_crc);
        let mut frame = frame_without_crc;
        frame.extend_from_slice(&crc16.to_be_bytes());
        frame
    }
}

impl Encoder for FlacEncoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Flac
    }

    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        let DecodedFrame::Audio(af) = frame else {
            return Err(MediaError::InvalidData(
                "FlacEncoder requires audio frames".to_owned(),
            ));
        };
        if af.num_samples == 0 {
            return Ok(());
        }
        let target_layout = match self.channels {
            1 => ChannelLayout::Mono,
            2 => ChannelLayout::Stereo,
            6 => ChannelLayout::Surround51,
            n => ChannelLayout::Custom(u16::try_from(n).unwrap_or(2)),
        };
        let needs_convert = af.sample_rate != self.sample_rate
            || usize::from(af.channel_layout.channels()) != self.channels
            || af.sample_format != SampleFormat::I16
            || af.sample_layout != SampleLayout::Interleaved;

        if needs_convert {
            let conv = convert_audio_frame(
                af,
                self.sample_rate,
                target_layout,
                SampleFormat::I16,
                SampleLayout::Interleaved,
            )?;
            if let Some(plane) = conv.buffer.plane(0) {
                for bytes in plane.chunks_exact(2) {
                    self.pending_pcm
                        .push(i16::from_ne_bytes([bytes[0], bytes[1]]));
                }
            }
        } else if let Some(plane) = af.buffer.plane(0) {
            for bytes in plane.chunks_exact(2) {
                self.pending_pcm
                    .push(i16::from_ne_bytes([bytes[0], bytes[1]]));
            }
        }

        self.drain_blocks(false);
        Ok(())
    }

    fn receive_packet(&mut self) -> Result<Packet> {
        if let Some(pkt) = self.out_packets.pop_front() {
            return Ok(pkt);
        }
        if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        if !self.flushed {
            self.drain_blocks(true);
            self.flushed = true;
        }
        Ok(())
    }
}

fn encode_subframe(bw: &mut BitWriter, samples: &[i32]) {
    if samples.is_empty() {
        return;
    }
    let first = samples[0];
    if samples.iter().all(|&s| s == first) {
        // CONSTANT subframe
        bw.write_bit(false); // zero pad
        bw.write_bits(0b00_0000, 6);
        bw.write_bit(false); // no wasted bits
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        bw.write_bits(u32::from(first as u16), 16);
        return;
    }

    // Evaluate FIXED predictor orders 0..=4 and pick the one with lowest estimated Rice cost.
    let mut best_order = 0_usize;
    let mut best_k = 0_u8;
    let mut best_bits = usize::MAX;
    let mut residuals = Vec::with_capacity(samples.len());
    let mut best_residuals = Vec::new();

    for order in 0..=4_usize {
        if samples.len() <= order {
            continue;
        }
        residuals.clear();
        compute_fixed_residuals(samples, order, &mut residuals);
        if let Some((k, res_bits)) = best_rice_param(&residuals) {
            let total_bits = order * 16 + 6 + res_bits;
            if total_bits < best_bits {
                best_bits = total_bits;
                best_order = order;
                best_k = k;
                best_residuals.clone_from(&residuals);
            }
        }
    }

    let verbatim_bits = samples.len() * 16;
    if best_bits < verbatim_bits {
        // FIXED subframe
        bw.write_bit(false);
        #[allow(clippy::cast_possible_truncation)]
        bw.write_bits(0b00_1000 | (best_order as u32), 6);
        bw.write_bit(false);
        for &warm in &samples[..best_order] {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            bw.write_bits(u32::from(warm as u16), 16);
        }
        bw.write_bits(0b00, 2); // 4-bit Rice coding method
        bw.write_bits(0, 4); // partition order 0 (single partition)
        bw.write_bits(u32::from(best_k), 4);
        for &res in &best_residuals {
            let u = zigzag_i32(res);
            let q = u >> best_k;
            for _ in 0..q {
                bw.write_bit(false);
            }
            bw.write_bit(true);
            if best_k > 0 {
                bw.write_bits(u & ((1_u32 << best_k) - 1), best_k);
            }
        }
    } else {
        // VERBATIM subframe
        bw.write_bit(false);
        bw.write_bits(0b00_0001, 6);
        bw.write_bit(false);
        for &s in samples {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            bw.write_bits(u32::from(s as u16), 16);
        }
    }
}

fn compute_fixed_residuals(samples: &[i32], order: usize, out: &mut Vec<i32>) {
    for i in order..samples.len() {
        let pred = match order {
            0 => 0,
            1 => samples[i - 1],
            2 => 2 * samples[i - 1] - samples[i - 2],
            3 => 3 * samples[i - 1] - 3 * samples[i - 2] + samples[i - 3],
            _ => 4 * samples[i - 1] - 6 * samples[i - 2] + 4 * samples[i - 3] - samples[i - 4],
        };
        out.push(samples[i] - pred);
    }
}

fn best_rice_param(residuals: &[i32]) -> Option<(u8, usize)> {
    let mut best_k = 0_u8;
    let mut best_bits = usize::MAX;
    for k in 0..=14_u8 {
        let mut bits = 0_usize;
        let mut ok = true;
        for &res in residuals {
            let u = zigzag_i32(res);
            let q = (u >> k) as usize;
            if q > 512 {
                ok = false;
                break;
            }
            bits += q + 1 + usize::from(k);
        }
        if ok && bits < best_bits {
            best_bits = bits;
            best_k = k;
        }
    }
    (best_bits < usize::MAX).then_some((best_k, best_bits))
}

#[inline]
fn zigzag_i32(v: i32) -> u32 {
    if v >= 0 {
        v.unsigned_abs().saturating_mul(2)
    } else {
        v.unsigned_abs().saturating_mul(2).saturating_sub(1)
    }
}

fn block_size_code(bs: usize) -> (u8, Option<(u32, u8)>) {
    match bs {
        192 => (1, None),
        576 => (2, None),
        1152 => (3, None),
        2304 => (4, None),
        4608 => (5, None),
        256 => (8, None),
        512 => (9, None),
        1024 => (10, None),
        2048 => (11, None),
        4096 => (12, None),
        8192 => (13, None),
        16384 => (14, None),
        32768 => (15, None),
        n if n <= 256 => (6, Some((u32::try_from(n - 1).unwrap_or(0), 8))),
        n => (7, Some((u32::try_from(n - 1).unwrap_or(0), 16))),
    }
}

fn sample_rate_code(sr: u32) -> (u8, Option<(u32, u8)>) {
    match sr {
        88_200 => (1, None),
        176_400 => (2, None),
        192_000 => (3, None),
        8_000 => (4, None),
        16_000 => (5, None),
        22_050 => (6, None),
        24_000 => (7, None),
        32_000 => (8, None),
        44_100 => (9, None),
        48_000 => (10, None),
        96_000 => (11, None),
        r if r % 1000 == 0 && r / 1000 <= 255 => (12, Some((r / 1000, 8))),
        r if r <= 65_535 => (13, Some((r, 16))),
        r => (14, Some(((r / 10).min(65_535), 16))),
    }
}

#[allow(clippy::cast_possible_truncation)]
fn write_utf8_u64(bw: &mut BitWriter, v: u64) {
    if v < 0x80 {
        bw.write_bits(v as u32, 8);
    } else if v < 0x800 {
        bw.write_bits(0xC0 | ((v >> 6) as u32 & 0x1F), 8);
        bw.write_bits(0x80 | (v as u32 & 0x3F), 8);
    } else if v < 0x10000 {
        bw.write_bits(0xE0 | ((v >> 12) as u32 & 0x0F), 8);
        bw.write_bits(0x80 | ((v >> 6) as u32 & 0x3F), 8);
        bw.write_bits(0x80 | (v as u32 & 0x3F), 8);
    } else {
        bw.write_bits(0xF0 | ((v >> 18) as u32 & 0x07), 8);
        bw.write_bits(0x80 | ((v >> 12) as u32 & 0x3F), 8);
        bw.write_bits(0x80 | ((v >> 6) as u32 & 0x3F), 8);
        bw.write_bits(0x80 | (v as u32 & 0x3F), 8);
    }
}

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc = 0_u8;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc = 0_u16;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use media_audio::AudioFrame;
    use media_core::FrameInfo;

    use super::*;
    use crate::decoder::Decoder;
    use crate::flac::FlacDecoder;

    #[test]
    fn flac_encoder_roundtrips_constant_and_sine_losslessly_with_flac_decoder() {
        let mut enc = FlacEncoder::new(FlacEncoderConfig::new(48_000, 2)).expect("enc");
        let params = enc.codec_parameters();
        let mut dec = FlacDecoder::new(&params).expect("dec");
        let tb = TimeBase::new(1, 48_000).expect("tb");

        // Frame 1: constant silence (exercises CONSTANT subframe)
        let af1 = AudioFrame::allocate(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::I16,
            SampleLayout::Interleaved,
            1152,
            FrameInfo::new(tb),
        )
        .expect("af1");
        // Frame 2: 440 Hz stereo sine (exercises FIXED + Rice)
        let mut af2 = AudioFrame::allocate(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::I16,
            SampleLayout::Interleaved,
            1152,
            FrameInfo::new(tb),
        )
        .expect("af2");
        if let Some(plane) = af2.buffer.planes_mut().get_mut(0) {
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            for s in 0..1152 {
                let v = ((2.0 * PI * 440.0 * (s as f32) / 48_000.0).sin() * 12000.0).round() as i16;
                let b = v.to_ne_bytes();
                plane[s * 4..s * 4 + 2].copy_from_slice(&b);
                plane[s * 4 + 2..s * 4 + 4].copy_from_slice(&b);
            }
        }
        let orig2 = af2.buffer.plane(0).expect("p").to_vec();
        let orig1 = af1.buffer.plane(0).expect("p1").to_vec();

        enc.send_frame(&DecodedFrame::Audio(af1)).expect("send1");
        enc.send_frame(&DecodedFrame::Audio(af2)).expect("send2");
        enc.flush().expect("flush");

        let mut decoded_bytes = Vec::new();
        while let Ok(pkt) = enc.receive_packet() {
            dec.send_packet(&pkt).expect("dec send");
            while let Ok(DecodedFrame::Audio(out_af)) = dec.receive_frame() {
                decoded_bytes.extend_from_slice(out_af.buffer.plane(0).expect("out p"));
            }
        }

        let mut expected = Vec::new();
        expected.extend_from_slice(&orig1);
        expected.extend_from_slice(&orig2);
        assert_eq!(decoded_bytes, expected, "FLAC roundtrip must be bit-exact");
    }
}

//! Native Rust FLAC audio [`Decoder`] (RFC 9639 / Xiph FLAC).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use std::collections::VecDeque;

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout};
use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, PacketFlags, Result};
use media_io::BitReader;

use crate::decoder::{DecodedFrame, Decoder};

const SAMPLE_RATE_TABLE: [u32; 12] = [
    0, 88_200, 176_400, 192_000, 8_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 96_000,
];

const BPS_TABLE: [u8; 8] = [0, 8, 12, 0, 16, 20, 24, 32];

#[derive(Debug, Clone, Copy)]
struct StreamInfo {
    sample_rate: u32,
    bits_per_sample: u8,
}

/// Native Rust FLAC lossless audio decoder supporting `CONSTANT`, `VERBATIM`, `FIXED`, and `LPC` subframes.
pub struct FlacDecoder {
    stream_info: Option<StreamInfo>,
    pending: VecDeque<AudioFrame>,
    flushed: bool,
}

impl FlacDecoder {
    /// Creates a new [`FlacDecoder`] from [`CodecParameters`], parsing `STREAMINFO` if provided in `extra_data`.
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Flac {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let mut stream_info = parse_stream_info_extra(&params.extra_data);
        if stream_info.is_none() {
            if let Some(ref au) = params.audio {
                if au.sample_rate > 0 && au.channels > 0 {
                    stream_info = Some(StreamInfo {
                        sample_rate: au.sample_rate,
                        bits_per_sample: 16,
                    });
                }
            }
        }

        Ok(Self {
            stream_info,
            pending: VecDeque::new(),
            flushed: false,
        })
    }
}

impl Decoder for FlacDecoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Flac
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        let mut data = packet.data.as_slice();
        if data.starts_with(b"fLaC") {
            if let Some((si, consumed)) = parse_flac_metadata_prefix(data) {
                self.stream_info = Some(si);
                data = &data[consumed..];
            }
        }
        if data.is_empty() {
            return Ok(());
        }

        let pkt_info = FrameInfo {
            pts: packet.pts,
            dts: packet.dts,
            duration: packet.duration,
            time_base: packet.time_base,
            is_keyframe: packet.flags.contains(PacketFlags::KEYFRAME),
        };
        let frame = decode_flac_frame(data, self.stream_info, &pkt_info)?;
        if self.stream_info.is_none() {
            self.stream_info = Some(StreamInfo {
                sample_rate: frame.sample_rate,
                bits_per_sample: match frame.sample_format {
                    SampleFormat::I16 => 16,
                    _ => 24,
                },
            });
        }
        self.pending.push_back(frame);
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        if let Some(frame) = self.pending.pop_front() {
            Ok(DecodedFrame::Audio(frame))
        } else if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.flushed = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.flushed = false;
    }
}

fn parse_stream_info_extra(extra: &[u8]) -> Option<StreamInfo> {
    if extra.starts_with(b"fLaC") {
        return parse_flac_metadata_prefix(extra).map(|(si, _)| si);
    }
    if extra.len() >= 38 && extra[0].trailing_zeros() >= 7 {
        // 4-byte metadata block header + 34-byte STREAMINFO (e.g. MP4 dfLa)
        return parse_raw_stream_info(&extra[4..38]);
    }
    if extra.len() >= 34 {
        return parse_raw_stream_info(&extra[..34]);
    }
    None
}

fn parse_flac_metadata_prefix(data: &[u8]) -> Option<(StreamInfo, usize)> {
    if !data.starts_with(b"fLaC") || data.len() < 8 {
        return None;
    }
    let mut pos = 4_usize;
    let mut si = None;
    loop {
        if pos + 4 > data.len() {
            break;
        }
        let header = data[pos];
        let is_last = (header & 0x80) != 0;
        let block_type = header & 0x7F;
        let len = (usize::from(data[pos + 1]) << 16)
            | (usize::from(data[pos + 2]) << 8)
            | usize::from(data[pos + 3]);
        pos += 4;
        if pos + len > data.len() {
            break;
        }
        if block_type == 0 && len >= 34 {
            si = parse_raw_stream_info(&data[pos..pos + 34]);
        }
        pos += len;
        if is_last {
            break;
        }
    }
    si.map(|s| (s, pos))
}

fn parse_raw_stream_info(buf: &[u8]) -> Option<StreamInfo> {
    if buf.len() < 34 {
        return None;
    }
    let sample_rate =
        (u32::from(buf[10]) << 12) | (u32::from(buf[11]) << 4) | (u32::from(buf[12]) >> 4);
    let bits_per_sample = (((buf[12] & 0x01) << 4) | (buf[13] >> 4)) + 1;
    if sample_rate == 0 {
        return None;
    }
    Some(StreamInfo {
        sample_rate,
        bits_per_sample,
    })
}

#[allow(clippy::too_many_lines)]
fn decode_flac_frame(
    data: &[u8],
    stream_info: Option<StreamInfo>,
    packet_info: &FrameInfo,
) -> Result<AudioFrame> {
    let mut br = BitReader::new(data);
    let sync = br.read_bits(14)?;
    if sync != 0x3FFE {
        return Err(MediaError::InvalidData(format!(
            "invalid FLAC frame sync: 0x{sync:04x}"
        )));
    }
    let reserved = br.read_bits(1)?;
    if reserved != 0 {
        return Err(MediaError::InvalidData(
            "invalid FLAC reserved bit".to_owned(),
        ));
    }
    let _blocking_strategy = br.read_bits(1)?;

    let bs_code = br.read_bits(4)? as u8;
    let sr_code = br.read_bits(4)? as u8;
    let ch_assign = br.read_bits(4)? as u8;
    let sample_size_code = br.read_bits(3)? as u8;
    let _reserved2 = br.read_bits(1)?;

    skip_utf8_uint(&mut br)?;

    let block_size = match bs_code {
        1 => 192_usize,
        2..=5 => 576_usize << (bs_code - 2),
        6 => br.read_bits(8)? as usize + 1,
        7 => br.read_bits(16)? as usize + 1,
        8..=15 => 256_usize << (bs_code - 8),
        _ => {
            return Err(MediaError::InvalidData(
                "reserved FLAC block size".to_owned(),
            ));
        }
    };

    let sample_rate = match sr_code {
        0 => stream_info.map(|s| s.sample_rate).ok_or_else(|| {
            MediaError::InvalidData("FLAC sample rate requires STREAMINFO".to_owned())
        })?,
        1..=11 => SAMPLE_RATE_TABLE[sr_code as usize],
        12 => br.read_bits(8)? * 1000,
        13 => br.read_bits(16)?,
        14 => br.read_bits(16)? * 10,
        _ => {
            return Err(MediaError::InvalidData(
                "invalid FLAC sample rate code".to_owned(),
            ));
        }
    };

    let (channels, is_side_ch) = match ch_assign {
        0..=7 => (ch_assign + 1, false),
        8..=10 => (2, true),
        _ => {
            return Err(MediaError::InvalidData(
                "reserved FLAC channel assignment".to_owned(),
            ));
        }
    };

    let bps = if sample_size_code == 0 {
        stream_info.map_or(16, |s| s.bits_per_sample)
    } else {
        let b = BPS_TABLE[sample_size_code as usize];
        if b == 0 {
            return Err(MediaError::InvalidData(
                "reserved FLAC sample size".to_owned(),
            ));
        }
        b
    };

    // Header CRC-8
    let _crc8 = br.read_bits(8)?;

    let mut ch_samples = vec![vec![0_i32; block_size]; channels as usize];
    for (ch, ch_buf) in ch_samples.iter_mut().enumerate().take(channels as usize) {
        let sub_bps = if is_side_ch
            && ((ch_assign == 8 && ch == 1)
                || (ch_assign == 9 && ch == 0)
                || (ch_assign == 10 && ch == 1))
        {
            bps + 1
        } else {
            bps
        };
        decode_subframe(&mut br, sub_bps, ch_buf)?;
    }

    // Channel decorrelation (RFC 9639 §9.1.4)
    if ch_assign == 8 {
        // Left-Side: ch0 = left, ch1 = side (left - right)
        let (left, side) = ch_samples.split_at_mut(1);
        for (l, s) in left[0].iter().zip(side[0].iter_mut()) {
            *s = l.wrapping_sub(*s);
        }
    } else if ch_assign == 9 {
        // Right-Side: ch0 = side (left - right), ch1 = right
        let (side, right) = ch_samples.split_at_mut(1);
        for (s, r) in side[0].iter_mut().zip(right[0].iter()) {
            *s = s.wrapping_add(*r);
        }
    } else if ch_assign == 10 {
        // Mid-Side: ch0 = mid, ch1 = side
        let (mid, side) = ch_samples.split_at_mut(1);
        for (m, s) in mid[0].iter_mut().zip(side[0].iter_mut()) {
            let mut m2 = *m << 1;
            m2 |= *s & 1;
            let l = (m2 + *s) >> 1;
            let r = (m2 - *s) >> 1;
            *m = l;
            *s = r;
        }
    }

    let layout = match channels {
        1 => ChannelLayout::Mono,
        2 => ChannelLayout::Stereo,
        6 => ChannelLayout::Surround51,
        n => ChannelLayout::Custom(u16::from(n)),
    };

    let out_fmt = if bps <= 16 {
        SampleFormat::I16
    } else {
        SampleFormat::I32
    };
    let mut frame = AudioFrame::allocate(
        sample_rate,
        layout,
        out_fmt,
        SampleLayout::Interleaved,
        block_size,
        *packet_info,
    )?;

    let dst = &mut frame.buffer.planes_mut()[0];
    if out_fmt == SampleFormat::I16 {
        let shift = 16_u8.saturating_sub(bps);
        for i in 0..block_size {
            for (ch, ch_buf) in ch_samples.iter().enumerate() {
                let sample =
                    (ch_buf[i] << shift).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                let off = (i * channels as usize + ch) * 2;
                dst[off..off + 2].copy_from_slice(&sample.to_le_bytes());
            }
        }
    } else {
        let shift = 32_u8.saturating_sub(bps);
        for i in 0..block_size {
            for (ch, ch_buf) in ch_samples.iter().enumerate() {
                let sample = ch_buf[i].wrapping_shl(u32::from(shift));
                let off = (i * channels as usize + ch) * 4;
                dst[off..off + 4].copy_from_slice(&sample.to_le_bytes());
            }
        }
    }

    Ok(frame)
}

fn skip_utf8_uint(br: &mut BitReader<'_>) -> Result<()> {
    let first = br.read_bits(8)? as u8;
    let extra = first.leading_ones();
    if extra == 0 {
        return Ok(());
    }
    if extra > 6 {
        return Err(MediaError::InvalidData(
            "invalid FLAC UTF-8 coded integer".to_owned(),
        ));
    }
    for _ in 1..extra {
        let _ = br.read_bits(8)?;
    }
    Ok(())
}

fn decode_subframe(br: &mut BitReader<'_>, bps: u8, out: &mut [i32]) -> Result<()> {
    let pad = br.read_bits(1)?;
    if pad != 0 {
        return Err(MediaError::InvalidData(
            "invalid FLAC subframe zero-pad bit".to_owned(),
        ));
    }
    let sub_type = br.read_bits(6)? as u8;
    let has_wasted = br.read_bits(1)? != 0;
    let wasted_bits = if has_wasted {
        let mut count = 1_u8;
        while br.read_bits(1)? == 0 {
            count += 1;
            if count >= bps {
                return Err(MediaError::InvalidData(
                    "FLAC wasted bits exceed bps".to_owned(),
                ));
            }
        }
        count
    } else {
        0
    };

    let eff_bps = bps.saturating_sub(wasted_bits).max(1);
    match sub_type {
        0 => {
            let val = read_signed_bits(br, eff_bps)?;
            out.fill(val);
        }
        1 => {
            for slot in out.iter_mut() {
                *slot = read_signed_bits(br, eff_bps)?;
            }
        }
        8..=12 => {
            let order = usize::from(sub_type - 8);
            if order > out.len() {
                return Err(MediaError::InvalidData(
                    "FLAC FIXED order exceeds block size".to_owned(),
                ));
            }
            for slot in out.iter_mut().take(order) {
                *slot = read_signed_bits(br, eff_bps)?;
            }
            decode_residual(br, order, out)?;
            reconstruct_fixed(order, out);
        }
        32..=63 => {
            let order = usize::from(sub_type - 31);
            if order > out.len() {
                return Err(MediaError::InvalidData(
                    "FLAC LPC order exceeds block size".to_owned(),
                ));
            }
            for slot in out.iter_mut().take(order) {
                *slot = read_signed_bits(br, eff_bps)?;
            }
            let precision = br.read_bits(4)? as u8 + 1;
            if precision > 15 {
                return Err(MediaError::InvalidData(
                    "invalid FLAC LPC precision".to_owned(),
                ));
            }
            let qlp_shift = read_signed_bits(br, 5)?;
            let mut coeffs = [0_i64; 32];
            for coeff in coeffs.iter_mut().take(order) {
                *coeff = i64::from(read_signed_bits(br, precision)?);
            }
            decode_residual(br, order, out)?;
            reconstruct_lpc(order, &coeffs[..order], qlp_shift, out);
        }
        _ => {
            return Err(MediaError::InvalidData(format!(
                "unsupported FLAC subframe type {sub_type}"
            )));
        }
    }

    if wasted_bits > 0 {
        for slot in out.iter_mut() {
            *slot = slot.wrapping_shl(u32::from(wasted_bits));
        }
    }
    Ok(())
}

fn decode_residual(br: &mut BitReader<'_>, predictor_order: usize, out: &mut [i32]) -> Result<()> {
    let coding_method = br.read_bits(2)?;
    let param_bits = match coding_method {
        0 => 4_u8,
        1 => 5_u8,
        _ => {
            return Err(MediaError::InvalidData(format!(
                "reserved FLAC residual coding method {coding_method}"
            )));
        }
    };
    let escape_param = (1_u32 << param_bits) - 1;
    let partition_order = br.read_bits(4)? as usize;
    let num_partitions = 1_usize << partition_order;
    let part_len = out.len() >> partition_order;
    if part_len < predictor_order && num_partitions > 0 {
        return Err(MediaError::InvalidData(
            "invalid FLAC Rice partition size".to_owned(),
        ));
    }

    let mut idx = predictor_order;
    for p in 0..num_partitions {
        let samples_in_part = if p == 0 {
            part_len - predictor_order
        } else {
            part_len
        };
        let rice_param = br.read_bits(param_bits)? as u32;
        if rice_param == escape_param {
            let raw_bps = br.read_bits(5)? as u8;
            for _ in 0..samples_in_part {
                out[idx] = if raw_bps == 0 {
                    0
                } else {
                    read_signed_bits(br, raw_bps)?
                };
                idx += 1;
            }
        } else {
            let k = rice_param as u8;
            for _ in 0..samples_in_part {
                let mut q = 0_u32;
                while br.read_bits(1)? == 0 {
                    q = q.saturating_add(1);
                }
                let rem = if k > 0 { br.read_bits(k)? as u32 } else { 0 };
                let folded = (q << k) | rem;
                let signed = ((folded >> 1) as i32) ^ -((folded & 1) as i32);
                out[idx] = signed;
                idx += 1;
            }
        }
    }
    Ok(())
}

fn reconstruct_fixed(order: usize, out: &mut [i32]) {
    match order {
        1 => {
            for i in 1..out.len() {
                out[i] = out[i].wrapping_add(out[i - 1]);
            }
        }
        2 => {
            for i in 2..out.len() {
                let pred = out[i - 1].wrapping_mul(2).wrapping_sub(out[i - 2]);
                out[i] = out[i].wrapping_add(pred);
            }
        }
        3 => {
            for i in 3..out.len() {
                let pred = out[i - 1]
                    .wrapping_mul(3)
                    .wrapping_sub(out[i - 2].wrapping_mul(3))
                    .wrapping_add(out[i - 3]);
                out[i] = out[i].wrapping_add(pred);
            }
        }
        4 => {
            for i in 4..out.len() {
                let pred = out[i - 1]
                    .wrapping_mul(4)
                    .wrapping_sub(out[i - 2].wrapping_mul(6))
                    .wrapping_add(out[i - 3].wrapping_mul(4))
                    .wrapping_sub(out[i - 4]);
                out[i] = out[i].wrapping_add(pred);
            }
        }
        _ => {}
    }
}

fn reconstruct_lpc(order: usize, coeffs: &[i64], qlp_shift: i32, out: &mut [i32]) {
    let shift = qlp_shift.max(0) as u32;
    for i in order..out.len() {
        let mut sum = 0_i64;
        for (j, &c) in coeffs.iter().enumerate() {
            sum += c * i64::from(out[i - 1 - j]);
        }
        out[i] = out[i].wrapping_add((sum >> shift) as i32);
    }
}

fn read_signed_bits(br: &mut BitReader<'_>, bits: u8) -> Result<i32> {
    if bits == 0 {
        return Ok(0);
    }
    let raw = br.read_bits(bits)?;
    let shift = 32 - u32::from(bits);
    Ok(((raw << shift) as i32) >> shift)
}

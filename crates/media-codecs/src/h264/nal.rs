//! H.264 NAL unit headers, RBSP unescaping, Annex-B, and AVCC (`avcC`) parsing.

use media_core::{MediaError, Result};

/// Maximum number of SPS or PPS units accepted from an `avcC` record.
const MAX_PARAM_SETS: usize = 64;

/// H.264 NAL unit type (`nal_unit_type`, ITU-T H.264 Table 7-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NalUnitType {
    /// Coded slice of a non-IDR picture (`1`).
    SliceNonIdr,
    /// Coded slice of an IDR picture (`5`).
    SliceIdr,
    /// Supplemental enhancement information (`6`).
    Sei,
    /// Sequence parameter set (`7`).
    Sps,
    /// Picture parameter set (`8`).
    Pps,
    /// Access unit delimiter (`9`).
    Aud,
    /// End of sequence (`10`).
    EndOfSeq,
    /// End of stream (`11`).
    EndOfStream,
    /// Any other NAL unit type (`0`, `2..=4`, `12..=31`).
    Other(u8),
}

impl NalUnitType {
    /// Converts a 5-bit `nal_unit_type` value.
    pub const fn from_raw(raw: u8) -> Self {
        match raw & 0x1F {
            1 => Self::SliceNonIdr,
            5 => Self::SliceIdr,
            6 => Self::Sei,
            7 => Self::Sps,
            8 => Self::Pps,
            9 => Self::Aud,
            10 => Self::EndOfSeq,
            11 => Self::EndOfStream,
            other => Self::Other(other),
        }
    }
}

/// Parsed 1-byte H.264 NAL unit header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalUnitHeader {
    /// `nal_ref_idc` (0 = non-reference, 1..=3 = reference priority).
    pub nal_ref_idc: u8,
    /// `nal_unit_type`.
    pub unit_type: NalUnitType,
}

impl NalUnitHeader {
    /// Parses the 1-byte NAL header, rejecting a non-zero `forbidden_zero_bit`.
    pub fn parse(byte: u8) -> Result<Self> {
        if (byte & 0x80) != 0 {
            return Err(MediaError::InvalidData(
                "H.264 NAL forbidden_zero_bit is set".to_owned(),
            ));
        }
        Ok(Self {
            nal_ref_idc: (byte >> 5) & 0x03,
            unit_type: NalUnitType::from_raw(byte & 0x1F),
        })
    }
}

/// Removes `0x03` emulation-prevention bytes following `0x00 0x00` sequences
/// (ITU-T H.264 §7.3.1 `nal_unit` -> RBSP).
pub fn remove_emulation_prevention_bytes(nal_payload: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(nal_payload.len());
    let mut zero_count = 0_u8;

    for &b in nal_payload {
        if zero_count >= 2 && b == 0x03 {
            zero_count = 0;
            continue;
        }
        if b == 0x00 {
            zero_count = zero_count.saturating_add(1);
        } else {
            zero_count = 0;
        }
        rbsp.push(b);
    }

    rbsp
}

/// Splits an Annex-B byte stream (`0x000001` / `0x00000001` start codes) into
/// individual NAL unit slices (excluding start codes).
pub fn split_annex_b_nalus(data: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let mut i = 0;
    let mut start: Option<usize> = None;

    while i + 2 < data.len() {
        let is_start3 = data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1;
        let is_start4 = i + 3 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1;

        if is_start3 || is_start4 {
            if let Some(s) = start
                && i > s
            {
                nalus.push(&data[s..i]);
            }
            let sc_len = if is_start4 { 4 } else { 3 };
            i += sc_len;
            start = Some(i);
        } else {
            i += 1;
        }
    }

    if let Some(s) = start
        && s < data.len()
    {
        nalus.push(&data[s..]);
    }

    nalus
}

/// Splits an AVCC length-prefixed packet (from MP4 `mdat`) into individual NAL unit slices.
pub fn split_avcc_nalus(data: &[u8], nal_length_size: u8) -> Result<Vec<&[u8]>> {
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(MediaError::InvalidData(format!(
            "unsupported AVCC nal_length_size: {nal_length_size}"
        )));
    }
    let len_bytes = usize::from(nal_length_size);
    let mut nalus = Vec::new();
    let mut pos = 0;

    while pos < data.len() {
        if pos + len_bytes > data.len() {
            return Err(MediaError::UnexpectedEof);
        }
        let nal_len = match nal_length_size {
            1 => usize::from(data[pos]),
            2 => usize::from(u16::from_be_bytes([data[pos], data[pos + 1]])),
            4 => usize::try_from(u32::from_be_bytes([
                data[pos],
                data[pos + 1],
                data[pos + 2],
                data[pos + 3],
            ]))
            .map_err(|_| MediaError::InvalidData("AVCC NAL length overflows usize".to_owned()))?,
            _ => unreachable!(),
        };
        pos += len_bytes;
        let end = pos.checked_add(nal_len).ok_or(MediaError::UnexpectedEof)?;
        if end > data.len() {
            return Err(MediaError::UnexpectedEof);
        }
        if nal_len > 0 {
            nalus.push(&data[pos..end]);
        }
        pos = end;
    }

    Ok(nalus)
}

/// Parsed ISO 14496-15 `AVCDecoderConfigurationRecord` (`avcC` box in MP4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvccConfig {
    /// `AVCProfileIndication`.
    pub profile_indication: u8,
    /// `profile_compatibility`.
    pub profile_compatibility: u8,
    /// `AVCLevelIndication`.
    pub level_indication: u8,
    /// NAL length prefix size in bytes (`1`, `2`, or `4`).
    pub nal_length_size: u8,
    /// Raw SPS NAL units.
    pub sps: Vec<Vec<u8>>,
    /// Raw PPS NAL units.
    pub pps: Vec<Vec<u8>>,
}

impl AvccConfig {
    /// Parses an `avcC` `extra_data` buffer.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 7 {
            return Err(MediaError::InvalidData("truncated avcC record".to_owned()));
        }
        if data[0] != 1 {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported avcC configurationVersion {}",
                data[0]
            )));
        }

        let profile_indication = data[1];
        let profile_compatibility = data[2];
        let level_indication = data[3];
        let nal_length_size = (data[4] & 0x03) + 1;
        if !matches!(nal_length_size, 1 | 2 | 4) {
            return Err(MediaError::InvalidData(format!(
                "invalid avcC nal_length_size {nal_length_size}"
            )));
        }

        let mut pos = 5;
        let sps_count = usize::from(data[pos] & 0x1F);
        pos += 1;
        if sps_count > MAX_PARAM_SETS {
            return Err(MediaError::InvalidData("too many SPS in avcC".to_owned()));
        }

        let mut sps = Vec::with_capacity(sps_count);
        for _ in 0..sps_count {
            if pos + 2 > data.len() {
                return Err(MediaError::UnexpectedEof);
            }
            let len = usize::from(u16::from_be_bytes([data[pos], data[pos + 1]]));
            pos += 2;
            if pos + len > data.len() {
                return Err(MediaError::UnexpectedEof);
            }
            sps.push(data[pos..pos + len].to_vec());
            pos += len;
        }

        if pos >= data.len() {
            return Err(MediaError::UnexpectedEof);
        }
        let pps_count = usize::from(data[pos]);
        pos += 1;
        if pps_count > MAX_PARAM_SETS {
            return Err(MediaError::InvalidData("too many PPS in avcC".to_owned()));
        }

        let mut pps = Vec::with_capacity(pps_count);
        for _ in 0..pps_count {
            if pos + 2 > data.len() {
                return Err(MediaError::UnexpectedEof);
            }
            let len = usize::from(u16::from_be_bytes([data[pos], data[pos + 1]]));
            pos += 2;
            if pos + len > data.len() {
                return Err(MediaError::UnexpectedEof);
            }
            pps.push(data[pos..pos + len].to_vec());
            pos += len;
        }

        Ok(Self {
            profile_indication,
            profile_compatibility,
            level_indication,
            nal_length_size,
            sps,
            pps,
        })
    }
}

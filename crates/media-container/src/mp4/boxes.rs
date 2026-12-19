//! Bounded ISO BMFF (MP4/MOV) box and sample-table parsers.

use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaType, Metadata, Result,
    VideoParameters,
};
use media_io::{ByteReader, MediaSource};

use crate::mp4::fragment::{ParsedMvex, parse_mvex};

/// Maximum number of samples per track accepted from `stsz` / `stts` / `stco`
/// to prevent unbounded memory allocation on malformed files.
pub const MAX_SAMPLES_PER_TRACK: usize = 10_000_000;

/// Maximum single sample table or `extra_data` box payload (16 MiB).
const MAX_METADATA_BOX_BYTES: usize = 16 * 1024 * 1024;

/// Parsed ISO BMFF box header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxHeader {
    /// Four-character box type code.
    pub fourcc: [u8; 4],
    /// Total box size in bytes (including header), or `None` if `size == 0` (to EOF).
    pub size: Option<u64>,
    /// Header size in bytes (8 or 16).
    pub header_size: u64,
    /// Byte offset of the box start in the source.
    pub offset: u64,
}

impl BoxHeader {
    /// Returns the byte offset where the box payload begins.
    pub const fn payload_offset(&self) -> u64 {
        self.offset + self.header_size
    }

    /// Returns the payload size in bytes, if total box size is known.
    pub fn payload_size(&self) -> Option<u64> {
        self.size.map(|s| s.saturating_sub(self.header_size))
    }

    /// Returns the byte offset immediately after this box, if size is known.
    pub fn end_offset(&self) -> Option<u64> {
        self.size.and_then(|s| self.offset.checked_add(s))
    }
}

/// Reads the next box header at the current position of `reader`.
///
/// Returns `Ok(None)` on clean EOF at a box boundary.
pub fn read_box_header<S: MediaSource>(reader: &mut ByteReader<S>) -> Result<Option<BoxHeader>> {
    let offset = reader.inner_mut().position()?;
    if let Some(total_len) = reader.inner_mut().len()
        && offset >= total_len
    {
        return Ok(None);
    }

    let size32 = match reader.read_u32_be() {
        Ok(v) => v,
        Err(MediaError::UnexpectedEof) => return Ok(None),
        Err(e) => return Err(e),
    };
    let fourcc = reader.read_fourcc()?;

    let (size, header_size) = if size32 == 1 {
        let large = reader.read_u64_be()?;
        if large < 16 {
            return Err(MediaError::InvalidData(format!(
                "invalid 64-bit box size {large} (< 16)"
            )));
        }
        (Some(large), 16)
    } else if size32 == 0 {
        let len = reader.inner_mut().len();
        (len.map(|total| total.saturating_sub(offset)), 8)
    } else {
        let s = u64::from(size32);
        if s < 8 {
            return Err(MediaError::InvalidData(format!(
                "invalid 32-bit box size {s} (< 8)"
            )));
        }
        (Some(s), 8)
    };

    Ok(Some(BoxHeader {
        fourcc,
        size,
        header_size,
        offset,
    }))
}

#[derive(Debug, Default)]
pub(crate) struct SttsEntry {
    pub sample_count: u32,
    pub sample_delta: u32,
}

#[derive(Debug, Default)]
pub(crate) struct CttsEntry {
    pub sample_count: u32,
    pub sample_offset: i32,
}

#[derive(Debug, Default)]
pub(crate) struct StscEntry {
    pub first_chunk: u32,
    pub samples_per_chunk: u32,
}

#[derive(Debug)]
pub(crate) struct ParsedTrack {
    pub track_id: u32,
    pub media_type: MediaType,
    pub timescale: u32,
    pub duration: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub codec: Option<CodecParameters>,
    pub stts: Vec<SttsEntry>,
    pub ctts: Vec<CttsEntry>,
    pub stsc: Vec<StscEntry>,
    pub uniform_sample_size: u32,
    pub sample_sizes: Vec<u32>,
    pub chunk_offsets: Vec<u64>,
    pub sync_samples: Option<Vec<u32>>,
    pub metadata: Metadata,
}

impl Default for ParsedTrack {
    fn default() -> Self {
        Self {
            track_id: 0,
            media_type: MediaType::Unknown,
            timescale: 1,
            duration: None,
            width: 0,
            height: 0,
            codec: None,
            stts: Vec::new(),
            ctts: Vec::new(),
            stsc: Vec::new(),
            uniform_sample_size: 0,
            sample_sizes: Vec::new(),
            chunk_offsets: Vec::new(),
            sync_samples: None,
            metadata: Metadata::new(),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct ParsedMoov {
    pub timescale: u32,
    pub duration: Option<u64>,
    pub tracks: Vec<ParsedTrack>,
    pub mvex: Option<ParsedMvex>,
}

pub(crate) fn parse_ftyp<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<[u8; 4]> {
    let pos = reader.inner_mut().position()?;
    if end.saturating_sub(pos) < 8 {
        return Err(MediaError::InvalidData("truncated ftyp box".to_owned()));
    }
    let major_brand = reader.read_fourcc()?;
    let _minor_version = reader.read_u32_be()?;
    reader.inner_mut().seek_to(end)?;
    Ok(major_brand)
}

pub(crate) fn parse_moov<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: u64,
) -> Result<ParsedMoov> {
    let mut moov = ParsedMoov::default();

    while reader.inner_mut().position()? < end {
        let Some(hdr) = read_box_header(reader)? else {
            break;
        };
        let box_end = hdr.end_offset().unwrap_or(end).min(end);
        if box_end < hdr.payload_offset() {
            return Err(MediaError::InvalidData(
                "malformed box inside moov".to_owned(),
            ));
        }

        match &hdr.fourcc {
            b"mvhd" => {
                let (ts, dur) = parse_mvhd(reader, box_end)?;
                moov.timescale = ts;
                moov.duration = dur;
            }
            b"trak" => {
                let track = parse_trak(reader, box_end)?;
                moov.tracks.push(track);
            }
            b"mvex" => {
                moov.mvex = Some(parse_mvex(reader, box_end)?);
            }
            _ => {}
        }

        reader.inner_mut().seek_to(box_end)?;
    }

    Ok(moov)
}

fn parse_mvhd<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<(u32, Option<u64>)> {
    let version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let (timescale, duration) = if version == 1 {
        let _creation = reader.read_u64_be()?;
        let _mod = reader.read_u64_be()?;
        let ts = reader.read_u32_be()?;
        let dur = reader.read_u64_be()?;
        (ts, Some(dur))
    } else {
        let _creation = reader.read_u32_be()?;
        let _mod = reader.read_u32_be()?;
        let ts = reader.read_u32_be()?;
        let dur = u64::from(reader.read_u32_be()?);
        (ts, Some(dur))
    };
    let _ = end;
    Ok((timescale.max(1), duration))
}

fn parse_trak<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<ParsedTrack> {
    let mut track = ParsedTrack {
        media_type: MediaType::Unknown,
        timescale: 1,
        ..Default::default()
    };

    while reader.inner_mut().position()? < end {
        let Some(hdr) = read_box_header(reader)? else {
            break;
        };
        let box_end = hdr.end_offset().unwrap_or(end).min(end);
        match &hdr.fourcc {
            b"tkhd" => parse_tkhd(reader, &mut track)?,
            b"mdia" => parse_mdia(reader, box_end, &mut track)?,
            _ => {}
        }
        reader.inner_mut().seek_to(box_end)?;
    }

    Ok(track)
}

fn parse_tkhd<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    if version == 1 {
        let _creation = reader.read_u64_be()?;
        let _mod = reader.read_u64_be()?;
        track.track_id = reader.read_u32_be()?;
        let _reserved = reader.read_u32_be()?;
        let _dur = reader.read_u64_be()?;
    } else {
        let _creation = reader.read_u32_be()?;
        let _mod = reader.read_u32_be()?;
        track.track_id = reader.read_u32_be()?;
        let _reserved = reader.read_u32_be()?;
        let _dur = reader.read_u32_be()?;
    }
    // Skip reserved(8), layer(2), alternate_group(2), volume(2), reserved(2), matrix(36) = 52 bytes
    reader.inner_mut().skip(52)?;
    let width_16_16 = reader.read_u32_be()?;
    let height_16_16 = reader.read_u32_be()?;
    track.width = width_16_16 >> 16;
    track.height = height_16_16 >> 16;
    Ok(())
}

fn parse_mdia<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: u64,
    track: &mut ParsedTrack,
) -> Result<()> {
    while reader.inner_mut().position()? < end {
        let Some(hdr) = read_box_header(reader)? else {
            break;
        };
        let box_end = hdr.end_offset().unwrap_or(end).min(end);
        match &hdr.fourcc {
            b"mdhd" => parse_mdhd(reader, track)?,
            b"hdlr" => parse_hdlr(reader, track)?,
            b"minf" => parse_minf(reader, box_end, track)?,
            _ => {}
        }
        reader.inner_mut().seek_to(box_end)?;
    }
    Ok(())
}

fn parse_mdhd<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    if version == 1 {
        let _creation = reader.read_u64_be()?;
        let _mod = reader.read_u64_be()?;
        track.timescale = reader.read_u32_be()?.max(1);
        track.duration = Some(reader.read_u64_be()?);
    } else {
        let _creation = reader.read_u32_be()?;
        let _mod = reader.read_u32_be()?;
        track.timescale = reader.read_u32_be()?.max(1);
        track.duration = Some(u64::from(reader.read_u32_be()?));
    }
    Ok(())
}

fn parse_hdlr<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let _version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let _pre_defined = reader.read_u32_be()?;
    let handler_type = reader.read_fourcc()?;
    track.media_type = match &handler_type {
        b"vide" => MediaType::Video,
        b"soun" => MediaType::Audio,
        b"sbtl" | b"text" | b"subt" => MediaType::Subtitle,
        b"tmcd" | b"meta" => MediaType::Data,
        _ => MediaType::Unknown,
    };
    Ok(())
}

fn parse_minf<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: u64,
    track: &mut ParsedTrack,
) -> Result<()> {
    while reader.inner_mut().position()? < end {
        let Some(hdr) = read_box_header(reader)? else {
            break;
        };
        let box_end = hdr.end_offset().unwrap_or(end).min(end);
        if &hdr.fourcc == b"stbl" {
            parse_stbl(reader, box_end, track)?;
        }
        reader.inner_mut().seek_to(box_end)?;
    }
    Ok(())
}

fn parse_stbl<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: u64,
    track: &mut ParsedTrack,
) -> Result<()> {
    while reader.inner_mut().position()? < end {
        let Some(hdr) = read_box_header(reader)? else {
            break;
        };
        let box_end = hdr.end_offset().unwrap_or(end).min(end);
        match &hdr.fourcc {
            b"stsd" => parse_stsd(reader, box_end, track)?,
            b"stts" => parse_stts(reader, track)?,
            b"ctts" => parse_ctts(reader, track)?,
            b"stsc" => parse_stsc(reader, track)?,
            b"stsz" => parse_stsz(reader, track)?,
            b"stco" => parse_stco(reader, track)?,
            b"co64" => parse_co64(reader, track)?,
            b"stss" => parse_stss(reader, track)?,
            _ => {}
        }
        reader.inner_mut().seek_to(box_end)?;
    }
    Ok(())
}

fn parse_stsd<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: u64,
    track: &mut ParsedTrack,
) -> Result<()> {
    let _version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let entry_count = reader.read_u32_be()?;
    if entry_count == 0 || reader.inner_mut().position()? >= end {
        return Ok(());
    }

    let Some(entry_hdr) = read_box_header(reader)? else {
        return Ok(());
    };
    let entry_end = entry_hdr.end_offset().unwrap_or(end).min(end);

    let codec_id = match &entry_hdr.fourcc {
        b"avc1" | b"avc3" => CodecId::H264,
        b"hev1" | b"hvc1" => CodecId::H265,
        b"av01" => CodecId::Av1,
        b"vp09" => CodecId::Vp9,
        b"mp4a" => CodecId::Aac,
        b"Opus" => CodecId::Opus,
        b"fLaC" => CodecId::Flac,
        b"alac" => CodecId::Alac,
        b"lpcm" | b"sowt" | b"twos" => CodecId::Pcm,
        other => CodecId::Unknown(String::from_utf8_lossy(other).into_owned()),
    };

    let mut params = CodecParameters::new(codec_id);
    params.media_type = track.media_type;

    // SampleEntry common header: 6 reserved + 2 data_reference_index = 8 bytes
    reader.inner_mut().skip(8)?;

    match track.media_type {
        MediaType::Video => {
            // VisualSampleEntry: 16 bytes pre_defined/reserved + width(2) + height(2) +
            // horizres(4) + vertres(4) + reserved(4) + frame_count(2) + compressorname(32) +
            // depth(2) + pre_defined(2) = 70 bytes
            reader.inner_mut().skip(16)?;
            let w = u32::from(reader.read_u16_be()?);
            let h = u32::from(reader.read_u16_be()?);
            if w > 0 && h > 0 {
                track.width = w;
                track.height = h;
            }
            reader.inner_mut().skip(50)?;
            params.video = Some(VideoParameters {
                width: track.width,
                height: track.height,
                frame_rate: None,
            });

            while reader.inner_mut().position()? + 8 <= entry_end {
                let Some(child) = read_box_header(reader)? else {
                    break;
                };
                let child_end = child.end_offset().unwrap_or(entry_end).min(entry_end);
                if matches!(&child.fourcc, b"avcC" | b"hvcC")
                    && let Some(payload_len) = child.payload_size()
                {
                    let len = usize::try_from(payload_len).map_err(|_| {
                        MediaError::InvalidData("codec config box size overflows usize".to_owned())
                    })?;
                    params.extra_data = reader.read_vec_bounded(len, MAX_METADATA_BOX_BYTES)?;
                }
                reader.inner_mut().seek_to(child_end)?;
            }
        }
        MediaType::Audio => {
            // AudioSampleEntry: version(2) + revision(2) + vendor(4) + channel_count(2) +
            // sample_size(2) + pre_defined(2) + reserved(2) + sample_rate_16_16(4) = 20 bytes
            let version = reader.read_u16_be()?;
            reader.inner_mut().skip(6)?;
            let channels = reader.read_u16_be()?;
            let _sample_size = reader.read_u16_be()?;
            reader.inner_mut().skip(4)?;
            let sample_rate_16_16 = reader.read_u32_be()?;
            let sample_rate = sample_rate_16_16 >> 16;
            params.audio = Some(AudioParameters {
                sample_rate,
                channels,
            });

            match version {
                1 => reader.inner_mut().skip(16)?,
                2 => reader.inner_mut().skip(36)?,
                _ => {}
            }

            while reader.inner_mut().position()? + 8 <= entry_end {
                let Some(child) = read_box_header(reader)? else {
                    break;
                };
                let child_end = child.end_offset().unwrap_or(entry_end).min(entry_end);
                if (&child.fourcc == b"esds" || &child.fourcc == b"alac")
                    && let Some(payload_len) = child.payload_size()
                {
                    let len = usize::try_from(payload_len).map_err(|_| {
                        MediaError::InvalidData("audio config box size overflows usize".to_owned())
                    })?;
                    let payload = reader.read_vec_bounded(len, MAX_METADATA_BOX_BYTES)?;
                    if &child.fourcc == b"alac" {
                        params.extra_data = payload;
                    } else if let Some(asc) = parse_esds_audio_specific_config(&payload) {
                        params.extra_data = asc;
                    }
                }
                reader.inner_mut().seek_to(child_end)?;
            }
        }
        _ => {}
    }

    track.codec = Some(params);
    reader.inner_mut().seek_to(entry_end)?;
    Ok(())
}

fn check_table_count(count: u32, label: &str) -> Result<usize> {
    let n = usize::try_from(count)
        .map_err(|_| MediaError::InvalidData(format!("{label} count overflows usize")))?;
    if n > MAX_SAMPLES_PER_TRACK {
        return Err(MediaError::InvalidData(format!(
            "{label} entry count {n} exceeds limit {MAX_SAMPLES_PER_TRACK}"
        )));
    }
    Ok(n)
}

fn parse_stts<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let _version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let count = check_table_count(reader.read_u32_be()?, "stts")?;
    track.stts.reserve(count);
    for _ in 0..count {
        track.stts.push(SttsEntry {
            sample_count: reader.read_u32_be()?,
            sample_delta: reader.read_u32_be()?,
        });
    }
    Ok(())
}

fn parse_ctts<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let count = check_table_count(reader.read_u32_be()?, "ctts")?;
    track.ctts.reserve(count);
    for _ in 0..count {
        let sample_count = reader.read_u32_be()?;
        let sample_offset = if version == 1 {
            reader.read_i32_be()?
        } else {
            i32::try_from(reader.read_u32_be()?)
                .map_err(|_| MediaError::InvalidData("ctts v0 offset overflows i32".to_owned()))?
        };
        track.ctts.push(CttsEntry {
            sample_count,
            sample_offset,
        });
    }
    Ok(())
}

fn parse_stsc<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let _version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let count = check_table_count(reader.read_u32_be()?, "stsc")?;
    track.stsc.reserve(count);
    for _ in 0..count {
        let first_chunk = reader.read_u32_be()?;
        let samples_per_chunk = reader.read_u32_be()?;
        let _sample_description_index = reader.read_u32_be()?;
        track.stsc.push(StscEntry {
            first_chunk,
            samples_per_chunk,
        });
    }
    Ok(())
}

fn parse_stsz<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let _version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    track.uniform_sample_size = reader.read_u32_be()?;
    let count = check_table_count(reader.read_u32_be()?, "stsz")?;
    if track.uniform_sample_size == 0 {
        track.sample_sizes.reserve(count);
        for _ in 0..count {
            track.sample_sizes.push(reader.read_u32_be()?);
        }
    } else {
        track.sample_sizes = vec![track.uniform_sample_size; count];
    }
    Ok(())
}

fn parse_stco<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let _version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let count = check_table_count(reader.read_u32_be()?, "stco")?;
    track.chunk_offsets.reserve(count);
    for _ in 0..count {
        track.chunk_offsets.push(u64::from(reader.read_u32_be()?));
    }
    Ok(())
}

fn parse_co64<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let _version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let count = check_table_count(reader.read_u32_be()?, "co64")?;
    track.chunk_offsets.reserve(count);
    for _ in 0..count {
        track.chunk_offsets.push(reader.read_u64_be()?);
    }
    Ok(())
}

fn parse_stss<S: MediaSource>(reader: &mut ByteReader<S>, track: &mut ParsedTrack) -> Result<()> {
    let _version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let count = check_table_count(reader.read_u32_be()?, "stss")?;
    let mut sync = Vec::with_capacity(count);
    for _ in 0..count {
        sync.push(reader.read_u32_be()?);
    }
    track.sync_samples = Some(sync);
    Ok(())
}

fn read_esds_descr_header(data: &[u8], pos: &mut usize) -> Option<(u8, usize)> {
    let tag = *data.get(*pos)?;
    *pos += 1;
    let mut len = 0_usize;
    for _ in 0..4 {
        let byte = *data.get(*pos)?;
        *pos += 1;
        len = (len << 7) | usize::from(byte & 0x7F);
        if (byte & 0x80) == 0 {
            return Some((tag, len));
        }
    }
    Some((tag, len))
}

fn parse_esds_audio_specific_config(payload: &[u8]) -> Option<Vec<u8>> {
    if payload.len() < 4 {
        return None;
    }
    let mut pos = 4; // Skip FullBox version (1) + flags (3)
    while pos < payload.len() {
        let (tag, len) = read_esds_descr_header(payload, &mut pos)?;
        let end = pos.saturating_add(len).min(payload.len());
        if tag == 0x03 {
            // ES_Descriptor: ES_ID(2) + flags(1)
            if pos + 3 > end {
                return None;
            }
            let flags = payload[pos + 2];
            pos += 3;
            if (flags & 0x80) != 0 {
                pos = pos.saturating_add(2);
            }
            if (flags & 0x40) != 0 {
                let url_len = usize::from(*payload.get(pos)?);
                pos = pos.saturating_add(1 + url_len);
            }
            if (flags & 0x20) != 0 {
                pos = pos.saturating_add(2);
            }
            while pos < end {
                let (sub_tag, sub_len) = read_esds_descr_header(payload, &mut pos)?;
                let sub_end = pos.saturating_add(sub_len).min(end);
                if sub_tag == 0x04 {
                    // DecoderConfigDescriptor: 13-byte fixed header before sub-descriptors
                    if pos + 13 > sub_end {
                        return None;
                    }
                    pos += 13;
                    while pos < sub_end {
                        let (dsi_tag, dsi_len) = read_esds_descr_header(payload, &mut pos)?;
                        let dsi_end = pos.saturating_add(dsi_len).min(sub_end);
                        if dsi_tag == 0x05 {
                            return Some(payload[pos..dsi_end].to_vec());
                        }
                        pos = dsi_end;
                    }
                    return None;
                }
                pos = sub_end;
            }
            return None;
        }
        pos = end;
    }
    None
}

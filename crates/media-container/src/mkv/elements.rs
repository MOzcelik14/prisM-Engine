//! Matroska / `WebM` EBML element IDs, container parsers, codec mapping, and block lacing.

use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaType, Rational, Result,
    VideoParameters,
};
use media_io::{ByteReader, MediaSource};

use crate::mkv::ebml::{
    MAX_METADATA_BYTES, MAX_PACKET_BYTES, read_element_header, read_float, read_signed_vint_i64,
    read_string, read_uint, read_vint_u64,
};

pub(crate) const ID_EBML: u32 = 0x1A45_DFA3;
pub(crate) const ID_DOC_TYPE: u32 = 0x4282;
pub(crate) const ID_SEGMENT: u32 = 0x1853_8067;

pub(crate) const ID_SEEK_HEAD: u32 = 0x114D_9B74;
pub(crate) const ID_INFO: u32 = 0x1549_A966;
pub(crate) const ID_TRACKS: u32 = 0x1654_AE6B;
pub(crate) const ID_CUES: u32 = 0x1C53_BB6B;
pub(crate) const ID_CLUSTER: u32 = 0x1F43_B675;
pub(crate) const ID_TAGS: u32 = 0x1254_C367;
pub(crate) const ID_CHAPTERS: u32 = 0x1043_A770;
pub(crate) const ID_ATTACHMENTS: u32 = 0x1941_A469;

const ID_TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const ID_DURATION: u32 = 0x4489;

const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_DEFAULT_DURATION: u32 = 0x0023_E383;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQ: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;
const ID_BIT_DEPTH: u32 = 0x6264;

pub(crate) const ID_CLUSTER_TIMESTAMP: u32 = 0xE7;
pub(crate) const ID_SIMPLE_BLOCK: u32 = 0xA3;
pub(crate) const ID_BLOCK_GROUP: u32 = 0xA0;
pub(crate) const ID_BLOCK: u32 = 0xA1;
pub(crate) const ID_BLOCK_DURATION: u32 = 0x9B;
pub(crate) const ID_REFERENCE_BLOCK: u32 = 0xFB;

/// Returns `true` if `id` is a top-level child of `Segment` (used to bound unknown-size elements).
pub(crate) const fn is_segment_top_level(id: u32) -> bool {
    matches!(
        id,
        ID_SEEK_HEAD
            | ID_INFO
            | ID_TRACKS
            | ID_CUES
            | ID_CLUSTER
            | ID_TAGS
            | ID_CHAPTERS
            | ID_ATTACHMENTS
    )
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedEbmlHeader {
    pub doc_type: String,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ParsedInfo {
    pub timestamp_scale_ns: u64,
    pub duration_ticks: Option<f64>,
}

impl Default for ParsedInfo {
    fn default() -> Self {
        Self {
            timestamp_scale_ns: 1_000_000,
            duration_ticks: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedMkvTrack {
    pub track_number: u64,
    pub media_type: MediaType,
    pub codec_id_str: String,
    pub codec_private: Vec<u8>,
    pub default_duration_ns: Option<u64>,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub sampling_freq: f64,
    pub channels: u16,
    pub bit_depth: u8,
}

impl Default for ParsedMkvTrack {
    fn default() -> Self {
        Self {
            track_number: 0,
            media_type: MediaType::Unknown,
            codec_id_str: String::new(),
            codec_private: Vec::new(),
            default_duration_ns: None,
            pixel_width: 0,
            pixel_height: 0,
            sampling_freq: 0.0,
            channels: 0,
            bit_depth: 16,
        }
    }
}

pub(crate) fn parse_ebml_header<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: Option<u64>,
) -> Result<ParsedEbmlHeader> {
    let mut parsed = ParsedEbmlHeader {
        doc_type: "matroska".to_owned(),
    };
    while let Some(hdr) = read_element_header(reader, end)? {
        if hdr.id == ID_SEGMENT {
            reader.inner_mut().seek_to(hdr.header_offset)?;
            break;
        }
        let child_end = hdr.end_offset().ok_or_else(|| {
            MediaError::InvalidData("unknown-size element inside EBML header".to_owned())
        })?;
        if hdr.id == ID_DOC_TYPE {
            parsed.doc_type = read_string(reader, hdr.size.unwrap_or(0))?;
        }
        reader.inner_mut().seek_to(child_end)?;
    }
    Ok(parsed)
}

pub(crate) fn parse_info<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: Option<u64>,
) -> Result<ParsedInfo> {
    let mut info = ParsedInfo::default();
    while let Some(hdr) = read_element_header(reader, end)? {
        if end.is_none() && is_segment_top_level(hdr.id) {
            reader.inner_mut().seek_to(hdr.header_offset)?;
            break;
        }
        let child_end = hdr.end_offset().ok_or_else(|| {
            MediaError::InvalidData("unknown-size scalar inside Segment/Info".to_owned())
        })?;
        let sz = hdr.size.unwrap_or(0);
        match hdr.id {
            ID_TIMESTAMP_SCALE => {
                let scale = read_uint(reader, sz)?;
                if scale > 0 {
                    info.timestamp_scale_ns = scale;
                }
            }
            ID_DURATION => {
                let dur = read_float(reader, sz)?;
                if dur.is_finite() && dur >= 0.0 {
                    info.duration_ticks = Some(dur);
                }
            }
            _ => {}
        }
        reader.inner_mut().seek_to(child_end)?;
    }
    Ok(info)
}

pub(crate) fn parse_tracks<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: Option<u64>,
) -> Result<Vec<ParsedMkvTrack>> {
    let mut tracks = Vec::new();
    while let Some(hdr) = read_element_header(reader, end)? {
        if end.is_none() && is_segment_top_level(hdr.id) {
            reader.inner_mut().seek_to(hdr.header_offset)?;
            break;
        }
        let child_end = hdr.end_offset();
        if hdr.id == ID_TRACK_ENTRY {
            tracks.push(parse_track_entry(
                reader,
                child_end.or(end),
                child_end.is_none(),
            )?);
        } else {
            let next = child_end.ok_or_else(|| {
                MediaError::InvalidData("unknown-size non-TrackEntry inside Tracks".to_owned())
            })?;
            reader.inner_mut().seek_to(next)?;
        }
    }
    Ok(tracks)
}

fn parse_track_entry<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: Option<u64>,
    unknown_self: bool,
) -> Result<ParsedMkvTrack> {
    let mut track = ParsedMkvTrack::default();
    while let Some(hdr) = read_element_header(reader, end)? {
        if unknown_self && (hdr.id == ID_TRACK_ENTRY || is_segment_top_level(hdr.id)) {
            reader.inner_mut().seek_to(hdr.header_offset)?;
            break;
        }
        let child_end = hdr.end_offset().ok_or_else(|| {
            MediaError::InvalidData("unknown-size element inside TrackEntry".to_owned())
        })?;
        let sz = hdr.size.unwrap_or(0);
        match hdr.id {
            ID_TRACK_NUMBER => track.track_number = read_uint(reader, sz)?,
            ID_TRACK_TYPE => {
                track.media_type = match read_uint(reader, sz)? {
                    1 => MediaType::Video,
                    2 => MediaType::Audio,
                    17 => MediaType::Subtitle,
                    _ => MediaType::Unknown,
                };
            }
            ID_DEFAULT_DURATION => {
                let ns = read_uint(reader, sz)?;
                if ns > 0 {
                    track.default_duration_ns = Some(ns);
                }
            }
            ID_CODEC_ID => track.codec_id_str = read_string(reader, sz)?,
            ID_CODEC_PRIVATE => {
                let len = usize::try_from(sz).map_err(|_| {
                    MediaError::InvalidData("CodecPrivate length overflows usize".to_owned())
                })?;
                track.codec_private = reader.read_vec_bounded(len, MAX_METADATA_BYTES)?;
            }
            ID_VIDEO => parse_video_settings(reader, child_end, &mut track)?,
            ID_AUDIO => parse_audio_settings(reader, child_end, &mut track)?,
            _ => {}
        }
        reader.inner_mut().seek_to(child_end)?;
    }
    Ok(track)
}

fn parse_video_settings<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: u64,
    track: &mut ParsedMkvTrack,
) -> Result<()> {
    while let Some(hdr) = read_element_header(reader, Some(end))? {
        let child_end = hdr.end_offset().unwrap_or(end).min(end);
        let sz = hdr.size.unwrap_or(0);
        match hdr.id {
            ID_PIXEL_WIDTH => {
                track.pixel_width = u32::try_from(read_uint(reader, sz)?).unwrap_or(0);
            }
            ID_PIXEL_HEIGHT => {
                track.pixel_height = u32::try_from(read_uint(reader, sz)?).unwrap_or(0);
            }
            _ => {}
        }
        reader.inner_mut().seek_to(child_end)?;
    }
    Ok(())
}

fn parse_audio_settings<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: u64,
    track: &mut ParsedMkvTrack,
) -> Result<()> {
    if track.sampling_freq == 0.0 {
        track.sampling_freq = 8000.0;
    }
    if track.channels == 0 {
        track.channels = 1;
    }
    while let Some(hdr) = read_element_header(reader, Some(end))? {
        let child_end = hdr.end_offset().unwrap_or(end).min(end);
        let sz = hdr.size.unwrap_or(0);
        match hdr.id {
            ID_SAMPLING_FREQ => track.sampling_freq = read_float(reader, sz)?,
            ID_CHANNELS => {
                track.channels = u16::try_from(read_uint(reader, sz)?).unwrap_or(0);
            }
            ID_BIT_DEPTH => {
                track.bit_depth = u8::try_from(read_uint(reader, sz)?).unwrap_or(16);
            }
            _ => {}
        }
        reader.inner_mut().seek_to(child_end)?;
    }
    Ok(())
}

/// Converts a parsed Matroska track descriptor into container-independent [`CodecParameters`].
pub(crate) fn map_codec_parameters(track: &ParsedMkvTrack) -> CodecParameters {
    let codec_id = match track.codec_id_str.as_str() {
        "V_MPEG4/ISO/AVC" => CodecId::H264,
        "V_MPEGH/ISO/HEVC" => CodecId::H265,
        "V_VP9" => CodecId::Vp9,
        "V_AV1" => CodecId::Av1,
        s if s == "A_AAC" || s.starts_with("A_AAC/") => CodecId::Aac,
        "A_OPUS" => CodecId::Opus,
        "A_FLAC" => CodecId::Flac,
        "A_VORBIS" => CodecId::Vorbis,
        "A_ALAC" => CodecId::Alac,
        "A_MPEG/L3" => CodecId::Mp3,
        "A_PCM/INT/LIT" | "A_PCM/INT/BIG" | "A_PCM/FLOAT/IEEE" => CodecId::Pcm,
        other => CodecId::Unknown(other.to_owned()),
    };

    let mut params = CodecParameters::new(codec_id.clone());
    if track.media_type != MediaType::Unknown {
        params.media_type = track.media_type;
    }

    if codec_id == CodecId::Pcm && track.codec_private.is_empty() {
        let fmt_tag = match (track.codec_id_str.as_str(), track.bit_depth) {
            ("A_PCM/FLOAT/IEEE", _) => 3_u8,
            (_, 8) => 0_u8,
            (_, 32) => 2_u8,
            _ => 1_u8,
        };
        params.extra_data = vec![fmt_tag];
    } else {
        params.extra_data.clone_from(&track.codec_private);
    }

    if track.pixel_width > 0 && track.pixel_height > 0 {
        let frame_rate = track.default_duration_ns.and_then(|ns| {
            let g = gcd_u64(1_000_000_000, ns);
            let num = u32::try_from(1_000_000_000 / g).ok()?;
            let den = u32::try_from(ns / g).ok()?;
            Rational::new(num, den).ok()
        });
        params.video = Some(VideoParameters {
            width: track.pixel_width,
            height: track.pixel_height,
            frame_rate,
        });
    }

    if track.sampling_freq.is_finite() && track.sampling_freq > 0.0 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let sr = track.sampling_freq.round().clamp(1.0, f64::from(u32::MAX)) as u32;
        params.audio = Some(AudioParameters {
            sample_rate: sr,
            channels: track.channels.max(1),
        });
    }

    params
}

/// Parsed Matroska `Block` or `SimpleBlock` header and frame slices.
#[derive(Debug, Clone)]
pub(crate) struct ParsedBlock {
    pub track_number: u64,
    pub rel_ts: i16,
    pub flags: u8,
    pub frames: Vec<(u64, u32)>,
}

/// Parses a Matroska `Block` / `SimpleBlock` header and lacing table directly from `reader`
/// without reading compressed frame payloads into memory.
pub(crate) fn parse_block_frames<S: MediaSource>(
    reader: &mut ByteReader<S>,
    block_end: u64,
) -> Result<ParsedBlock> {
    let (track_number, _) = read_vint_u64(reader)?;
    let rel_ts = reader.read_i16_be()?;
    let flags = reader.read_u8()?;

    let lacing = (flags >> 1) & 0x03;
    let header_end = reader.inner_mut().position()?;
    if header_end > block_end {
        return Err(MediaError::InvalidData(
            "truncated Matroska block header".to_owned(),
        ));
    }

    let frames = match lacing {
        0 => {
            let size_u64 = block_end - header_end;
            let size = u32::try_from(size_u64)
                .map_err(|_| MediaError::InvalidData("block frame exceeds u32".to_owned()))?;
            if size as usize > MAX_PACKET_BYTES {
                return Err(MediaError::InvalidData(
                    "block frame exceeds MAX_PACKET_BYTES".to_owned(),
                ));
            }
            vec![(header_end, size)]
        }
        1 => parse_xiph_lacing(reader, block_end)?,
        2 => parse_fixed_lacing(reader, block_end)?,
        3 => parse_ebml_lacing(reader, block_end)?,
        _ => unreachable!(),
    };

    Ok(ParsedBlock {
        track_number,
        rel_ts,
        flags,
        frames,
    })
}

fn parse_xiph_lacing<S: MediaSource>(
    reader: &mut ByteReader<S>,
    block_end: u64,
) -> Result<Vec<(u64, u32)>> {
    let count = usize::from(reader.read_u8()?) + 1;
    let mut explicit_sizes = Vec::with_capacity(count.saturating_sub(1));
    for _ in 0..count.saturating_sub(1) {
        let mut sz = 0_u64;
        loop {
            if reader.inner_mut().position()? >= block_end {
                return Err(MediaError::InvalidData(
                    "truncated Xiph lacing table".to_owned(),
                ));
            }
            let b = reader.read_u8()?;
            sz = sz
                .checked_add(u64::from(b))
                .ok_or_else(|| MediaError::InvalidData("Xiph lace size overflow".to_owned()))?;
            if b < 255 {
                break;
            }
        }
        explicit_sizes.push(sz);
    }
    build_laced_slices(reader.inner_mut().position()?, block_end, &explicit_sizes)
}

fn parse_fixed_lacing<S: MediaSource>(
    reader: &mut ByteReader<S>,
    block_end: u64,
) -> Result<Vec<(u64, u32)>> {
    let count = usize::from(reader.read_u8()?) + 1;
    let payload_start = reader.inner_mut().position()?;
    if payload_start > block_end {
        return Err(MediaError::InvalidData(
            "truncated fixed lacing header".to_owned(),
        ));
    }
    let total = block_end - payload_start;
    let count_u64 = u64::try_from(count).unwrap_or(1);
    if total % count_u64 != 0 {
        return Err(MediaError::InvalidData(
            "fixed lacing payload size not divisible by frame count".to_owned(),
        ));
    }
    let each = total / count_u64;
    let each_u32 = u32::try_from(each)
        .map_err(|_| MediaError::InvalidData("fixed laced frame exceeds u32".to_owned()))?;
    if each_u32 as usize > MAX_PACKET_BYTES {
        return Err(MediaError::InvalidData(
            "fixed laced frame exceeds MAX_PACKET_BYTES".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count_u64 {
        out.push((payload_start + i * each, each_u32));
    }
    Ok(out)
}

fn parse_ebml_lacing<S: MediaSource>(
    reader: &mut ByteReader<S>,
    block_end: u64,
) -> Result<Vec<(u64, u32)>> {
    let count = usize::from(reader.read_u8()?) + 1;
    let mut explicit_sizes = Vec::with_capacity(count.saturating_sub(1));
    if count > 1 {
        let (first_sz, _) = read_vint_u64(reader)?;
        let mut cur = i64::try_from(first_sz)
            .map_err(|_| MediaError::InvalidData("EBML lace size overflow".to_owned()))?;
        explicit_sizes.push(first_sz);
        for _ in 1..count.saturating_sub(1) {
            let delta = read_signed_vint_i64(reader)?;
            cur = cur
                .checked_add(delta)
                .ok_or_else(|| MediaError::InvalidData("EBML lace delta overflow".to_owned()))?;
            let next_sz = u64::try_from(cur).map_err(|_| {
                MediaError::InvalidData("negative EBML laced frame size".to_owned())
            })?;
            explicit_sizes.push(next_sz);
        }
    }
    build_laced_slices(reader.inner_mut().position()?, block_end, &explicit_sizes)
}

fn build_laced_slices(
    payload_start: u64,
    block_end: u64,
    explicit_sizes: &[u64],
) -> Result<Vec<(u64, u32)>> {
    if payload_start > block_end {
        return Err(MediaError::InvalidData(
            "Matroska lacing header exceeds block bounds".to_owned(),
        ));
    }
    let mut off = payload_start;
    let mut out = Vec::with_capacity(explicit_sizes.len() + 1);
    for &sz in explicit_sizes {
        let end = off
            .checked_add(sz)
            .ok_or_else(|| MediaError::InvalidData("laced frame offset overflow".to_owned()))?;
        if end > block_end {
            return Err(MediaError::InvalidData(
                "laced frame exceeds block bounds".to_owned(),
            ));
        }
        let sz_u32 = u32::try_from(sz)
            .map_err(|_| MediaError::InvalidData("laced frame size exceeds u32".to_owned()))?;
        if sz_u32 as usize > MAX_PACKET_BYTES {
            return Err(MediaError::InvalidData(
                "laced frame exceeds MAX_PACKET_BYTES".to_owned(),
            ));
        }
        out.push((off, sz_u32));
        off = end;
    }

    let tail_sz = block_end - off;
    let tail_u32 = u32::try_from(tail_sz)
        .map_err(|_| MediaError::InvalidData("final laced frame size exceeds u32".to_owned()))?;
    if tail_u32 as usize > MAX_PACKET_BYTES {
        return Err(MediaError::InvalidData(
            "final laced frame exceeds MAX_PACKET_BYTES".to_owned(),
        ));
    }
    out.push((off, tail_u32));
    Ok(out)
}

pub(crate) const fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

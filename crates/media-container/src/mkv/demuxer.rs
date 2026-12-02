//! Matroska / `WebM` ([`MkvDemuxer`]) [`Demuxer`] implementation.

use std::collections::HashMap;
use std::time::Duration;

use media_core::{
    MediaError, MediaInfo, Metadata, Packet, PacketFlags, Result, Stream, StreamId, TimeBase,
    Timestamp,
};
use media_io::{ByteReader, MediaSource};

use crate::demuxer::{Demuxer, SeekMode};
use crate::mkv::ebml::{MAX_PACKET_BYTES, MAX_PACKETS_PER_FILE, read_element_header, read_uint};
use crate::mkv::elements::{
    ID_BLOCK, ID_BLOCK_DURATION, ID_BLOCK_GROUP, ID_CLUSTER, ID_CLUSTER_TIMESTAMP, ID_EBML,
    ID_INFO, ID_REFERENCE_BLOCK, ID_SEGMENT, ID_SIMPLE_BLOCK, ID_TRACKS, ParsedBlock, ParsedInfo,
    ParsedMkvTrack, gcd_u64, is_segment_top_level, map_codec_parameters, parse_block_frames,
    parse_ebml_header, parse_info, parse_tracks,
};

#[derive(Debug, Clone)]
struct RawBlock {
    track_number: u64,
    cluster_ts: i64,
    rel_ts: i16,
    sub_index: usize,
    sub_count: usize,
    offset: u64,
    size: u32,
    block_duration: Option<i64>,
    is_keyframe: bool,
}

#[derive(Debug, Clone)]
struct IndexedPacket {
    stream_id: StreamId,
    offset: u64,
    size: u32,
    pts: i64,
    duration: Option<i64>,
    is_keyframe: bool,
}

/// Matroska (`.mkv`) and `WebM` (`.webm`) container demuxer with cluster packet
/// indexing and keyframe seeking.
pub struct MkvDemuxer<S> {
    reader: ByteReader<S>,
    format_name: &'static str,
    media_info: MediaInfo,
    time_base: TimeBase,
    packets: Vec<IndexedPacket>,
    cursor: usize,
}

impl<S: MediaSource> MkvDemuxer<S> {
    /// Opens a seekable Matroska or `WebM` source, parses EBML `Info` and `Tracks`,
    /// and indexes all `Cluster` block frames.
    pub fn open(source: S) -> Result<Self> {
        if !source.is_seekable() {
            return Err(MediaError::UnsupportedFormat(
                "MKV/WebM demuxer requires a seekable MediaSource".to_owned(),
            ));
        }

        let mut reader = ByteReader::new(source);
        reader.inner_mut().seek_to(0)?;

        let ebml_hdr = read_element_header(&mut reader, None)?.ok_or_else(|| {
            MediaError::InvalidData("empty input while reading EBML header".to_owned())
        })?;
        if ebml_hdr.id != ID_EBML {
            return Err(MediaError::InvalidData(format!(
                "expected EBML header ID 0x1A45DFA3, got 0x{:08X}",
                ebml_hdr.id
            )));
        }
        let parsed_ebml = parse_ebml_header(&mut reader, ebml_hdr.end_offset())?;
        if let Some(ebml_end) = ebml_hdr.end_offset() {
            reader.inner_mut().seek_to(ebml_end)?;
        }
        let format_name = if parsed_ebml.doc_type.eq_ignore_ascii_case("webm") {
            "webm"
        } else {
            "matroska"
        };

        let seg_hdr = find_segment_header(&mut reader)?;
        let seg_end = seg_hdr.end_offset().or_else(|| reader.inner_mut().len());

        let (info, parsed_tracks, raw_blocks) = parse_segment_children(&mut reader, seg_end)?;
        let time_base = time_base_from_scale_ns(info.timestamp_scale_ns)?;
        let packets = build_indexed_packets(&parsed_tracks, raw_blocks, info.timestamp_scale_ns)?;

        let container_duration = compute_duration(&info, &packets, time_base);
        let streams = build_streams(&parsed_tracks, &packets, time_base)?;

        Ok(Self {
            reader,
            format_name,
            media_info: MediaInfo {
                format_name: format_name.to_owned(),
                duration: container_duration,
                streams,
                metadata: Metadata::new(),
            },
            time_base,
            packets,
            cursor: 0,
        })
    }
}

fn build_indexed_packets(
    parsed_tracks: &[ParsedMkvTrack],
    raw_blocks: Vec<RawBlock>,
    timestamp_scale_ns: u64,
) -> Result<Vec<IndexedPacket>> {
    let mut track_map = HashMap::with_capacity(parsed_tracks.len());
    for (idx, trk) in parsed_tracks.iter().enumerate() {
        let sid = StreamId(u32::try_from(trk.track_number).map_err(|_| {
            MediaError::InvalidData("MKV track_number overflows u32 StreamId".to_owned())
        })?);
        let default_ticks = trk.default_duration_ns.and_then(|ns| {
            i64::try_from(ns / timestamp_scale_ns.max(1))
                .ok()
                .filter(|&v| v > 0)
        });
        track_map.insert(trk.track_number, (idx, sid, default_ticks));
    }

    let mut packets = Vec::with_capacity(raw_blocks.len());
    for raw in raw_blocks {
        let Some(&(_, stream_id, default_ticks)) = track_map.get(&raw.track_number) else {
            continue;
        };
        let per_frame_dur = raw
            .block_duration
            .map(|d| d / i64::try_from(raw.sub_count.max(1)).unwrap_or(1))
            .or(default_ticks);
        let sub_offset = i64::try_from(raw.sub_index)
            .unwrap_or(0)
            .saturating_mul(per_frame_dur.unwrap_or(0));
        let pts = raw
            .cluster_ts
            .saturating_add(i64::from(raw.rel_ts))
            .saturating_add(sub_offset);

        packets.push(IndexedPacket {
            stream_id,
            offset: raw.offset,
            size: raw.size,
            pts,
            duration: per_frame_dur,
            is_keyframe: raw.is_keyframe,
        });
    }
    Ok(packets)
}

impl<S: MediaSource> Demuxer for MkvDemuxer<S> {
    fn format_name(&self) -> &str {
        self.format_name
    }

    fn media_info(&self) -> &MediaInfo {
        &self.media_info
    }

    fn next_packet(&mut self) -> Result<Packet> {
        let idx = self.cursor;
        let Some(entry) = self.packets.get(idx).cloned() else {
            return Err(MediaError::EndOfStream);
        };
        let size = usize::try_from(entry.size)
            .map_err(|_| MediaError::InvalidData("MKV packet size overflows usize".to_owned()))?;
        self.reader.inner_mut().seek_to(entry.offset)?;
        let data = self.reader.read_vec_bounded(size, MAX_PACKET_BYTES)?;
        self.cursor += 1;

        let mut pkt = Packet::new(entry.stream_id, data, self.time_base);
        pkt.pts = Some(entry.pts);
        pkt.duration = entry.duration;
        pkt.pos = Some(entry.offset);
        if entry.is_keyframe {
            pkt.flags = pkt.flags.union(PacketFlags::KEYFRAME);
        }
        Ok(pkt)
    }

    fn seek(&mut self, stream_id: StreamId, timestamp: Timestamp, mode: SeekMode) -> Result<()> {
        if !self.media_info.streams.iter().any(|s| s.id == stream_id) {
            return Err(MediaError::StreamNotFound(stream_id));
        }

        let target_ticks = timestamp
            .rescale_to(self.time_base)
            .ok_or_else(|| {
                MediaError::InvalidTimestamp("MKV seek timestamp rescale overflow".to_owned())
            })?
            .value;

        let chosen = match mode {
            SeekMode::KeyframeBefore => {
                let mut candidate = None;
                for (idx, pkt) in self.packets.iter().enumerate() {
                    if pkt.stream_id == stream_id && pkt.is_keyframe && pkt.pts <= target_ticks {
                        candidate = Some(idx);
                    }
                }
                candidate.unwrap_or_else(|| {
                    self.packets
                        .iter()
                        .position(|p| p.stream_id == stream_id && p.is_keyframe)
                        .unwrap_or(0)
                })
            }
            SeekMode::KeyframeAfter => self
                .packets
                .iter()
                .position(|p| p.stream_id == stream_id && p.is_keyframe && p.pts >= target_ticks)
                .unwrap_or(self.packets.len()),
        };

        self.cursor = chosen;
        Ok(())
    }
}

fn find_segment_header<S: MediaSource>(
    reader: &mut ByteReader<S>,
) -> Result<crate::mkv::ebml::EbmlHeader> {
    while let Some(hdr) = read_element_header(reader, None)? {
        if hdr.id == ID_SEGMENT {
            return Ok(hdr);
        }
        let end = hdr.end_offset().ok_or_else(|| {
            MediaError::InvalidData("unknown-size top-level element before Segment".to_owned())
        })?;
        reader.inner_mut().seek_to(end)?;
    }
    Err(MediaError::InvalidData(
        "MKV/WebM container missing top-level Segment element".to_owned(),
    ))
}

fn parse_segment_children<S: MediaSource>(
    reader: &mut ByteReader<S>,
    seg_end: Option<u64>,
) -> Result<(ParsedInfo, Vec<ParsedMkvTrack>, Vec<RawBlock>)> {
    let mut info = ParsedInfo::default();
    let mut tracks = Vec::new();
    let mut raw_blocks = Vec::new();

    while let Some(hdr) = read_element_header(reader, seg_end)? {
        let child_end = hdr.end_offset();
        match hdr.id {
            ID_INFO => info = parse_info(reader, child_end)?,
            ID_TRACKS => tracks = parse_tracks(reader, child_end)?,
            ID_CLUSTER => parse_cluster(reader, child_end, &mut raw_blocks)?,
            _ => {
                let Some(next) = child_end else {
                    break;
                };
                reader.inner_mut().seek_to(next)?;
                continue;
            }
        }
        if let Some(next) = child_end {
            reader.inner_mut().seek_to(next)?;
        }
    }

    Ok((info, tracks, raw_blocks))
}

fn parse_cluster<S: MediaSource>(
    reader: &mut ByteReader<S>,
    cluster_end: Option<u64>,
    raw_blocks: &mut Vec<RawBlock>,
) -> Result<()> {
    let mut cluster_ts: i64 = 0;

    while let Some(hdr) = read_element_header(reader, cluster_end)? {
        if cluster_end.is_none() && is_segment_top_level(hdr.id) {
            reader.inner_mut().seek_to(hdr.header_offset)?;
            break;
        }
        let child_end = hdr.end_offset().ok_or_else(|| {
            MediaError::InvalidData("unknown-size child inside MKV Cluster".to_owned())
        })?;
        match hdr.id {
            ID_CLUSTER_TIMESTAMP => {
                let ts = read_uint(reader, hdr.size.unwrap_or(0))?;
                cluster_ts = i64::try_from(ts).map_err(|_| {
                    MediaError::InvalidTimestamp("cluster timestamp overflows i64".to_owned())
                })?;
            }
            ID_SIMPLE_BLOCK => {
                let block = parse_block_frames(reader, child_end)?;
                let is_keyframe = (block.flags & 0x80) != 0;
                push_raw_frames(
                    raw_blocks,
                    block.track_number,
                    cluster_ts,
                    block.rel_ts,
                    None,
                    is_keyframe,
                    &block.frames,
                )?;
            }
            ID_BLOCK_GROUP => parse_block_group(reader, child_end, cluster_ts, raw_blocks)?,
            _ => {}
        }
        reader.inner_mut().seek_to(child_end)?;
    }

    Ok(())
}

fn parse_block_group<S: MediaSource>(
    reader: &mut ByteReader<S>,
    group_end: u64,
    cluster_ts: i64,
    raw_blocks: &mut Vec<RawBlock>,
) -> Result<()> {
    let mut has_reference = false;
    let mut block_duration: Option<i64> = None;
    let mut parsed_block: Option<ParsedBlock> = None;

    while let Some(hdr) = read_element_header(reader, Some(group_end))? {
        let child_end = hdr.end_offset().unwrap_or(group_end).min(group_end);
        let sz = hdr.size.unwrap_or(0);
        match hdr.id {
            ID_BLOCK => {
                parsed_block = Some(parse_block_frames(reader, child_end)?);
            }
            ID_BLOCK_DURATION => {
                let d = read_uint(reader, sz)?;
                block_duration = Some(i64::try_from(d).map_err(|_| {
                    MediaError::InvalidTimestamp("BlockDuration overflows i64".to_owned())
                })?);
            }
            ID_REFERENCE_BLOCK => {
                has_reference = true;
            }
            _ => {}
        }
        reader.inner_mut().seek_to(child_end)?;
    }

    if let Some(block) = parsed_block {
        push_raw_frames(
            raw_blocks,
            block.track_number,
            cluster_ts,
            block.rel_ts,
            block_duration,
            !has_reference,
            &block.frames,
        )?;
    }

    Ok(())
}

fn push_raw_frames(
    raw_blocks: &mut Vec<RawBlock>,
    track_number: u64,
    cluster_ts: i64,
    rel_ts: i16,
    block_duration: Option<i64>,
    is_keyframe: bool,
    frames: &[(u64, u32)],
) -> Result<()> {
    if raw_blocks.len().saturating_add(frames.len()) > MAX_PACKETS_PER_FILE {
        return Err(MediaError::InvalidData(format!(
            "MKV packet count exceeds limit {MAX_PACKETS_PER_FILE}"
        )));
    }
    let sub_count = frames.len();
    for (sub_index, &(offset, size)) in frames.iter().enumerate() {
        raw_blocks.push(RawBlock {
            track_number,
            cluster_ts,
            rel_ts,
            sub_index,
            sub_count,
            offset,
            size,
            block_duration,
            is_keyframe,
        });
    }
    Ok(())
}

fn time_base_from_scale_ns(scale_ns: u64) -> Result<TimeBase> {
    let scale = scale_ns.max(1);
    let g = gcd_u64(scale, 1_000_000_000);
    let n = scale / g;
    let d = 1_000_000_000 / g;
    if let (Ok(num), Ok(den)) = (u32::try_from(n), u32::try_from(d)) {
        return TimeBase::new(num.max(1), den.max(1));
    }
    TimeBase::new(1, 1000)
}

fn compute_duration(
    info: &ParsedInfo,
    packets: &[IndexedPacket],
    time_base: TimeBase,
) -> Option<Duration> {
    if let Some(ticks) = info.duration_ticks {
        #[allow(clippy::cast_precision_loss)]
        let secs = ticks * (info.timestamp_scale_ns as f64) / 1_000_000_000.0;
        if secs.is_finite() && secs > 0.0 {
            if let Ok(dur) = Duration::try_from_secs_f64(secs) {
                return Some(dur);
            }
        }
    }
    let min_pts = packets.iter().map(|p| p.pts).min()?;
    let max_end = packets
        .iter()
        .map(|p| p.pts.saturating_add(p.duration.unwrap_or(0)))
        .max()?;
    let span = max_end.saturating_sub(min_pts);
    if span > 0 {
        Timestamp::new(span, time_base).as_duration()
    } else {
        None
    }
}

fn build_streams(
    parsed_tracks: &[ParsedMkvTrack],
    packets: &[IndexedPacket],
    time_base: TimeBase,
) -> Result<Vec<Stream>> {
    let mut streams = Vec::with_capacity(parsed_tracks.len());
    for (index, trk) in parsed_tracks.iter().enumerate() {
        let id = StreamId(u32::try_from(trk.track_number).map_err(|_| {
            MediaError::InvalidData("MKV track_number overflows u32 StreamId".to_owned())
        })?);
        let mut min_pts: Option<i64> = None;
        let mut max_end: Option<i64> = None;
        for pkt in packets.iter().filter(|p| p.stream_id == id) {
            min_pts = Some(min_pts.map_or(pkt.pts, |cur| cur.min(pkt.pts)));
            let end = pkt.pts.saturating_add(pkt.duration.unwrap_or(0));
            max_end = Some(max_end.map_or(end, |cur| cur.max(end)));
        }
        let duration = match (min_pts, max_end) {
            (Some(s), Some(e)) if e > s => Some(e - s),
            _ => None,
        };
        streams.push(Stream {
            id,
            index,
            media_type: trk.media_type,
            codec: map_codec_parameters(trk),
            time_base,
            duration,
            start_time: min_pts,
            metadata: Metadata::new(),
        });
    }
    Ok(streams)
}

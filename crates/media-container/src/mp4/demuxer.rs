//! MP4/MOV [`Demuxer`] implementation and sample-table indexer.

use std::collections::{HashMap, HashSet};

use media_core::{
    CodecId, CodecParameters, MediaError, MediaInfo, MediaType, Metadata, Packet, PacketFlags,
    Result, Stream, StreamId, TimeBase, Timestamp,
};
use media_io::{ByteReader, MediaSource};

use crate::demuxer::{Demuxer, SeekMode};
use crate::mp4::boxes::{
    MAX_SAMPLES_PER_TRACK, ParsedMoov, ParsedTrack, parse_ftyp, parse_moov, read_box_header,
};
use crate::mp4::fragment::{ParsedMoof, ParsedTrex, parse_moof};

/// Maximum single compressed packet payload (64 MiB) to guard against malformed `stsz`.
const MAX_PACKET_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
struct SampleEntry {
    offset: u64,
    size: u32,
    dts: i64,
    pts: i64,
    duration: u32,
    is_keyframe: bool,
}

#[derive(Debug)]
struct TrackState {
    stream_id: StreamId,
    time_base: TimeBase,
    samples: Vec<SampleEntry>,
    cursor: usize,
}

/// ISO BMFF (MP4/MOV) demuxer with in-memory sample indexing and keyframe seeking.
pub struct Mp4Demuxer<S> {
    reader: ByteReader<S>,
    format_name: &'static str,
    media_info: MediaInfo,
    tracks: Vec<TrackState>,
}

impl<S: MediaSource> Mp4Demuxer<S> {
    /// Opens an MP4/MOV media source, parses its `moov` metadata, and builds
    /// the per-track sample index.
    pub fn open(source: S) -> Result<Self> {
        if !source.is_seekable() {
            return Err(MediaError::UnsupportedFormat(
                "MP4/MOV demuxer requires a seekable MediaSource".to_owned(),
            ));
        }

        let mut reader = ByteReader::new(source);
        reader.inner_mut().seek_to(0)?;

        let mut format_name: &'static str = "mp4";
        let mut parsed_moov: Option<ParsedMoov> = None;
        let mut moofs: Vec<ParsedMoof> = Vec::new();

        while let Some(hdr) = read_box_header(&mut reader)? {
            let Some(box_end) = hdr.end_offset() else {
                return Err(MediaError::InvalidData(
                    "unbounded top-level box without known source length".to_owned(),
                ));
            };
            if let Some(total_len) = reader.inner_mut().len()
                && box_end > total_len
            {
                return Err(MediaError::UnexpectedEof);
            }

            match &hdr.fourcc {
                b"ftyp" => {
                    let brand = parse_ftyp(&mut reader, box_end)?;
                    if &brand == b"qt  " {
                        format_name = "mov";
                    }
                }
                b"moov" => {
                    parsed_moov = Some(parse_moov(&mut reader, box_end)?);
                }
                b"moof" => {
                    moofs.push(parse_moof(&mut reader, hdr.offset, box_end)?);
                }
                _ => {}
            }

            reader.inner_mut().seek_to(box_end)?;
        }

        let mut moov = parsed_moov
            .ok_or_else(|| MediaError::InvalidData("MP4/MOV missing moov box".to_owned()))?;
        let mvex = moov.mvex.take();
        let moov_timescale = moov.timescale.max(1);
        let moov_duration = moov.duration;

        let mut streams = Vec::with_capacity(moov.tracks.len());
        let mut tracks = Vec::with_capacity(moov.tracks.len());

        for (index, parsed) in moov.tracks.into_iter().enumerate() {
            let id = StreamId(parsed.track_id);
            let time_base = TimeBase::new(1, parsed.timescale.max(1))?;
            let duration = parsed.duration.and_then(|d| i64::try_from(d).ok());
            let codec = parsed
                .codec
                .clone()
                .unwrap_or_else(|| CodecParameters::new(CodecId::Unknown("unknown".to_owned())));

            let samples = build_sample_index(&parsed)?;

            streams.push(Stream {
                id,
                index,
                media_type: parsed.media_type,
                codec,
                time_base,
                duration,
                start_time: samples.first().map(|s| s.pts),
                metadata: parsed.metadata,
            });

            tracks.push(TrackState {
                stream_id: id,
                time_base,
                samples,
                cursor: 0,
            });
        }

        index_moof_fragments(&moofs, mvex.as_ref(), &mut tracks, &streams)?;

        let container_duration = finalize_durations(
            &mut streams,
            &tracks,
            moov_timescale,
            moov_duration,
            mvex.as_ref().and_then(|m| m.fragment_duration),
        );

        let media_info = MediaInfo {
            format_name: format_name.to_owned(),
            duration: container_duration,
            streams,
            metadata: Metadata::new(),
        };

        Ok(Self {
            reader,
            format_name,
            media_info,
            tracks,
        })
    }

    fn next_track_index(&self) -> Option<usize> {
        let mut best: Option<(usize, i128)> = None;
        for (idx, track) in self.tracks.iter().enumerate() {
            let Some(sample) = track.samples.get(track.cursor) else {
                continue;
            };
            let dts_ns = dts_in_nanos(sample.dts, track.time_base);
            match best {
                None => best = Some((idx, dts_ns)),
                Some((_, best_ns)) if dts_ns < best_ns => best = Some((idx, dts_ns)),
                _ => {}
            }
        }
        best.map(|(idx, _)| idx)
    }
}

impl<S: MediaSource> Demuxer for Mp4Demuxer<S> {
    fn format_name(&self) -> &str {
        self.format_name
    }

    fn media_info(&self) -> &MediaInfo {
        &self.media_info
    }

    fn next_packet(&mut self) -> Result<Packet> {
        let track_idx = self.next_track_index().ok_or(MediaError::EndOfStream)?;
        let (stream_id, time_base, sample) = {
            let track = &self.tracks[track_idx];
            (
                track.stream_id,
                track.time_base,
                track.samples[track.cursor].clone(),
            )
        };

        let size = usize::try_from(sample.size)
            .map_err(|_| MediaError::InvalidData("sample size overflows usize".to_owned()))?;
        self.reader.inner_mut().seek_to(sample.offset)?;
        let data = self.reader.read_vec_bounded(size, MAX_PACKET_BYTES)?;

        self.tracks[track_idx].cursor += 1;

        let mut pkt = Packet::new(stream_id, data, time_base);
        pkt.pts = Some(sample.pts);
        pkt.dts = Some(sample.dts);
        pkt.duration = Some(i64::from(sample.duration));
        pkt.pos = Some(sample.offset);
        if sample.is_keyframe {
            pkt.flags = pkt.flags.union(PacketFlags::KEYFRAME);
        }
        Ok(pkt)
    }

    fn seek(&mut self, stream_id: StreamId, timestamp: Timestamp, mode: SeekMode) -> Result<()> {
        let target_idx = self
            .tracks
            .iter()
            .position(|t| t.stream_id == stream_id)
            .ok_or(MediaError::StreamNotFound(stream_id))?;

        let target_tb = self.tracks[target_idx].time_base;
        let target_ticks = timestamp
            .rescale_to(target_tb)
            .ok_or_else(|| {
                MediaError::InvalidTimestamp("seek timestamp rescale overflow".to_owned())
            })?
            .value;

        let samples = &self.tracks[target_idx].samples;
        if samples.is_empty() {
            self.tracks[target_idx].cursor = 0;
            return Ok(());
        }

        let chosen_sample_idx = match mode {
            SeekMode::KeyframeBefore => {
                let mut candidate = None;
                for (i, s) in samples.iter().enumerate() {
                    if s.is_keyframe && s.pts <= target_ticks {
                        candidate = Some(i);
                    }
                }
                candidate.unwrap_or_else(|| samples.iter().position(|s| s.is_keyframe).unwrap_or(0))
            }
            SeekMode::KeyframeAfter => samples
                .iter()
                .position(|s| s.is_keyframe && s.pts >= target_ticks)
                .unwrap_or(samples.len()),
        };

        let anchor_ns = samples
            .get(chosen_sample_idx)
            .map(|s| dts_in_nanos(s.pts, target_tb));

        self.tracks[target_idx].cursor = chosen_sample_idx;

        if let Some(anchor) = anchor_ns {
            for (idx, track) in self.tracks.iter_mut().enumerate() {
                if idx == target_idx {
                    continue;
                }
                let tb = track.time_base;
                track.cursor = track
                    .samples
                    .iter()
                    .position(|s| dts_in_nanos(s.pts, tb) >= anchor)
                    .unwrap_or(track.samples.len());
            }
        }

        Ok(())
    }
}

fn dts_in_nanos(ticks: i64, tb: TimeBase) -> i128 {
    i128::from(ticks) * 1_000_000_000_i128 * i128::from(tb.num()) / i128::from(tb.den())
}

fn build_sample_index(track: &ParsedTrack) -> Result<Vec<SampleEntry>> {
    let sample_count = track.sample_sizes.len();
    if sample_count == 0 {
        return Ok(Vec::new());
    }
    if sample_count > MAX_SAMPLES_PER_TRACK {
        return Err(MediaError::InvalidData(format!(
            "track sample count {sample_count} exceeds limit {MAX_SAMPLES_PER_TRACK}"
        )));
    }

    let dts_list = expand_dts(track, sample_count)?;
    let pts_list = expand_pts(track, &dts_list, sample_count)?;
    let offsets = expand_offsets(track, sample_count)?;

    let sync_set: Option<HashSet<u32>> = track
        .sync_samples
        .as_ref()
        .map(|v| v.iter().copied().collect());

    let mut samples = Vec::with_capacity(sample_count);
    for i in 0..sample_count {
        let sample_num = u32::try_from(i + 1).unwrap_or(u32::MAX);
        let is_keyframe = sync_set
            .as_ref()
            .is_none_or(|set| set.contains(&sample_num));
        samples.push(SampleEntry {
            offset: offsets[i],
            size: track.sample_sizes[i],
            dts: dts_list[i].0,
            pts: pts_list[i],
            duration: dts_list[i].1,
            is_keyframe,
        });
    }

    Ok(samples)
}

fn expand_dts(track: &ParsedTrack, sample_count: usize) -> Result<Vec<(i64, u32)>> {
    let mut dts_list = Vec::with_capacity(sample_count);
    let mut cur_dts: i64 = 0;
    for entry in &track.stts {
        for _ in 0..entry.sample_count {
            if dts_list.len() >= sample_count {
                break;
            }
            dts_list.push((cur_dts, entry.sample_delta));
            cur_dts = cur_dts
                .checked_add(i64::from(entry.sample_delta))
                .ok_or_else(|| MediaError::InvalidTimestamp("DTS overflow in stts".to_owned()))?;
        }
    }
    while dts_list.len() < sample_count {
        dts_list.push((cur_dts, 0));
    }
    Ok(dts_list)
}

fn expand_pts(
    track: &ParsedTrack,
    dts_list: &[(i64, u32)],
    sample_count: usize,
) -> Result<Vec<i64>> {
    let mut pts_list = Vec::with_capacity(sample_count);
    if track.ctts.is_empty() {
        for &(dts, _) in dts_list {
            pts_list.push(dts);
        }
        return Ok(pts_list);
    }
    for entry in &track.ctts {
        for _ in 0..entry.sample_count {
            let idx = pts_list.len();
            if idx >= sample_count {
                break;
            }
            let pts = dts_list[idx]
                .0
                .checked_add(i64::from(entry.sample_offset))
                .ok_or_else(|| MediaError::InvalidTimestamp("PTS overflow in ctts".to_owned()))?;
            pts_list.push(pts);
        }
    }
    while pts_list.len() < sample_count {
        let idx = pts_list.len();
        pts_list.push(dts_list[idx].0);
    }
    Ok(pts_list)
}

fn expand_offsets(track: &ParsedTrack, sample_count: usize) -> Result<Vec<u64>> {
    let mut offsets = Vec::with_capacity(sample_count);
    if !track.chunk_offsets.is_empty() && !track.stsc.is_empty() {
        let total_chunks = track.chunk_offsets.len();
        for (stsc_idx, entry) in track.stsc.iter().enumerate() {
            let start_chunk = entry.first_chunk.saturating_sub(1) as usize;
            let end_chunk = track
                .stsc
                .get(stsc_idx + 1)
                .map_or(total_chunks, |next| {
                    next.first_chunk.saturating_sub(1) as usize
                })
                .min(total_chunks);

            for chunk_idx in start_chunk..end_chunk {
                let mut offset = track.chunk_offsets[chunk_idx];
                for _ in 0..entry.samples_per_chunk {
                    let sample_idx = offsets.len();
                    if sample_idx >= sample_count {
                        break;
                    }
                    offsets.push(offset);
                    offset = offset
                        .checked_add(u64::from(track.sample_sizes[sample_idx]))
                        .ok_or_else(|| {
                            MediaError::InvalidData("sample byte offset overflow".to_owned())
                        })?;
                }
            }
        }
    }
    if offsets.len() < sample_count {
        return Err(MediaError::InvalidData(format!(
            "incomplete chunk/sample mapping: {} offsets for {} samples",
            offsets.len(),
            sample_count
        )));
    }
    Ok(offsets)
}

fn index_moof_fragments(
    moofs: &[ParsedMoof],
    mvex: Option<&crate::mp4::fragment::ParsedMvex>,
    tracks: &mut [TrackState],
    streams: &[Stream],
) -> Result<()> {
    let trex_map: HashMap<u32, ParsedTrex> = mvex
        .map(|m| m.trex.iter().map(|t| (t.track_id, *t)).collect())
        .unwrap_or_default();
    let mut cur_dts: Vec<i64> = tracks
        .iter()
        .map(|t| {
            t.samples
                .last()
                .map_or(0, |s| s.dts.saturating_add(i64::from(s.duration)))
        })
        .collect();
    for moof in moofs {
        append_moof_samples(moof, tracks, streams, &trex_map, &mut cur_dts)?;
    }
    Ok(())
}

fn append_moof_samples(
    moof: &ParsedMoof,
    tracks: &mut [TrackState],
    streams: &[Stream],
    trex_map: &HashMap<u32, ParsedTrex>,
    cur_dts: &mut [i64],
) -> Result<()> {
    let mut prev_traf_end: Option<u64> = None;

    for traf in &moof.trafs {
        let Some(tfhd) = &traf.tfhd else {
            continue;
        };
        let Some(track_idx) = tracks
            .iter()
            .position(|t| t.stream_id == StreamId(tfhd.track_id))
        else {
            continue;
        };

        let base_offset = tfhd.base_data_offset.unwrap_or_else(|| {
            if tfhd.default_base_is_moof {
                moof.offset
            } else {
                prev_traf_end.unwrap_or(moof.offset)
            }
        });
        if let Some(tfdt) = traf.base_media_decode_time {
            cur_dts[track_idx] = i64::try_from(tfdt)
                .map_err(|_| MediaError::InvalidTimestamp("tfdt overflow".to_owned()))?;
        }
        let trex = trex_map.get(&tfhd.track_id);
        let is_video = streams[track_idx].media_type == MediaType::Video;
        let mut run_offset = base_offset;

        for trun in &traf.truns {
            let new_len = tracks[track_idx]
                .samples
                .len()
                .saturating_add(trun.samples.len());
            if new_len > MAX_SAMPLES_PER_TRACK {
                return Err(MediaError::InvalidData(format!(
                    "fragmented track sample count {new_len} exceeds limit {MAX_SAMPLES_PER_TRACK}"
                )));
            }

            let mut sample_offset = if let Some(rel) = trun.data_offset {
                base_offset
                    .checked_add_signed(i64::from(rel))
                    .ok_or_else(|| {
                        MediaError::InvalidData("trun data_offset underflow/overflow".to_owned())
                    })?
            } else {
                run_offset
            };

            for (i, entry) in trun.samples.iter().enumerate() {
                let duration = entry
                    .duration
                    .or(tfhd.default_sample_duration)
                    .or_else(|| trex.map(|t| t.default_sample_duration))
                    .unwrap_or(0);
                let size = entry
                    .size
                    .or(tfhd.default_sample_size)
                    .or_else(|| trex.map(|t| t.default_sample_size))
                    .unwrap_or(0);
                let flags = entry
                    .flags
                    .or(if i == 0 {
                        trun.first_sample_flags
                    } else {
                        None
                    })
                    .or(tfhd.default_sample_flags)
                    .or_else(|| trex.map(|t| t.default_sample_flags))
                    .unwrap_or(0);
                let is_keyframe = if is_video {
                    (flags & 0x0001_0000) == 0 && ((flags >> 24) & 0x3) != 1
                } else {
                    (flags & 0x0001_0000) == 0
                };
                let dts = cur_dts[track_idx];
                let pts = dts
                    .checked_add(entry.cts_offset.unwrap_or(0))
                    .ok_or_else(|| {
                        MediaError::InvalidTimestamp("PTS overflow in trun".to_owned())
                    })?;

                tracks[track_idx].samples.push(SampleEntry {
                    offset: sample_offset,
                    size,
                    dts,
                    pts,
                    duration,
                    is_keyframe,
                });

                sample_offset = sample_offset.checked_add(u64::from(size)).ok_or_else(|| {
                    MediaError::InvalidData("fragment sample offset overflow".to_owned())
                })?;
                cur_dts[track_idx] = dts.checked_add(i64::from(duration)).ok_or_else(|| {
                    MediaError::InvalidTimestamp("DTS overflow in trun".to_owned())
                })?;
            }
            run_offset = sample_offset;
        }
        prev_traf_end = Some(run_offset);
    }

    Ok(())
}

fn finalize_durations(
    streams: &mut [Stream],
    tracks: &[TrackState],
    moov_timescale: u32,
    moov_duration: Option<u64>,
    mehd_duration: Option<u64>,
) -> Option<std::time::Duration> {
    for (stream, track) in streams.iter_mut().zip(tracks.iter()) {
        if stream.start_time.is_none() {
            stream.start_time = track.samples.first().map(|s| s.pts);
        }
        if stream.duration.is_none_or(|d| d <= 0) {
            if let (Some(first), Some(last)) = (track.samples.first(), track.samples.last()) {
                let span = last
                    .dts
                    .saturating_add(i64::from(last.duration))
                    .saturating_sub(first.dts);
                if span > 0 {
                    stream.duration = Some(span);
                }
            }
        }
    }

    let moov_tb = TimeBase::new(1, moov_timescale).ok()?;
    let to_dur = |d: u64| {
        if d == 0 {
            return None;
        }
        Timestamp::new(i64::try_from(d).ok()?, moov_tb).as_duration()
    };

    moov_duration
        .and_then(to_dur)
        .or_else(|| mehd_duration.and_then(to_dur))
        .or_else(|| {
            streams
                .iter()
                .filter_map(|s| {
                    let dur = s.duration.filter(|&d| d > 0)?;
                    Timestamp::new(dur, s.time_base).as_duration()
                })
                .max()
        })
}

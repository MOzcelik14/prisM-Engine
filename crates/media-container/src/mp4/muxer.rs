//! ISO Base Media File Format (ISO BMFF / MP4) [`Muxer`] implementation.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use media_core::{CodecId, MediaError, MediaType, Packet, Result, Stream, StreamId, TimeBase};

use crate::muxer::Muxer;

const MOVIE_TIMESCALE: u32 = 1_000;
const FASTSTART_MEM_LIMIT: usize = 16 * 1024 * 1024;
static FASTSTART_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

enum MdatStaging {
    Direct,
    Memory(Vec<u8>),
    TempFile { file: File, path: PathBuf },
}

impl Drop for MdatStaging {
    fn drop(&mut self) {
        if let Self::TempFile { path, .. } = self {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl MdatStaging {
    fn write_bytes(&mut self, data: &[u8]) -> Result<()> {
        match self {
            Self::Direct => Ok(()),
            Self::Memory(buf) => {
                if buf.len().saturating_add(data.len()) > FASTSTART_MEM_LIMIT {
                    let seq = FASTSTART_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                    let path = std::env::temp_dir().join(format!(
                        "prism_mp4_faststart_{}_{}.tmp",
                        std::process::id(),
                        seq
                    ));
                    let mut file = OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true)
                        .open(&path)?;
                    file.write_all(buf)?;
                    file.write_all(data)?;
                    *self = Self::TempFile { file, path };
                } else {
                    buf.extend_from_slice(data);
                }
                Ok(())
            }
            Self::TempFile { file, .. } => {
                file.write_all(data)?;
                Ok(())
            }
        }
    }

    fn copy_to<W: Write>(&mut self, writer: &mut W) -> Result<()> {
        match self {
            Self::Direct => Ok(()),
            Self::Memory(buf) => {
                writer.write_all(buf)?;
                buf.clear();
                buf.shrink_to_fit();
                Ok(())
            }
            Self::TempFile { file, path } => {
                file.flush()?;
                file.seek(SeekFrom::Start(0))?;
                let mut reader = BufReader::new(file);
                std::io::copy(&mut reader, writer)?;
                let p = std::mem::take(path);
                *self = Self::Direct;
                let _ = std::fs::remove_file(p);
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MuxerState {
    Init,
    Writing,
    Finalized,
}

#[derive(Debug, Clone)]
struct MuxSample {
    offset: u64,
    size: u32,
    dts: Option<i64>,
    pts: Option<i64>,
    duration: Option<i64>,
    is_keyframe: bool,
}

#[derive(Debug)]
struct MuxTrack {
    track_id: u32,
    stream: Stream,
    time_base: TimeBase,
    timescale: u32,
    samples: Vec<MuxSample>,
}

/// ISO BMFF (`.mp4`) muxer writing progressive `ftyp` + `mdat` + `moov` or
/// web-optimized fast-start `ftyp` + `moov` + `mdat` containers
/// with B-frame `ctts` v1 composition offsets, `stss` keyframe tables, and 64-bit offsets.
pub struct Mp4Muxer<W> {
    writer: W,
    state: MuxerState,
    faststart: bool,
    staging: MdatStaging,
    mdat_offset: u64,
    mdat_end: u64,
    tracks: Vec<MuxTrack>,
    stream_to_track: HashMap<StreamId, usize>,
}

impl<W> Mp4Muxer<W> {
    /// Creates a new progressive MP4 muxer wrapping `writer`.
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            state: MuxerState::Init,
            faststart: false,
            staging: MdatStaging::Direct,
            mdat_offset: 0,
            mdat_end: 0,
            tracks: Vec::new(),
            stream_to_track: HashMap::new(),
        }
    }

    /// Creates a new fast-start (`moov`-before-`mdat`) MP4 muxer wrapping `writer`.
    pub fn new_faststart(writer: W) -> Self {
        Self::new(writer).with_faststart(true)
    }

    /// Enables or disables fast-start (`moov`-before-`mdat`) layout before `write_header`.
    #[must_use]
    pub fn with_faststart(mut self, faststart: bool) -> Self {
        if self.state == MuxerState::Init {
            self.faststart = faststart;
        }
        self
    }

    /// Returns `true` if fast-start (`moov`-before-`mdat`) layout is enabled.
    pub fn is_faststart(&self) -> bool {
        self.faststart
    }

    /// Consumes the muxer and returns the underlying writer.
    pub fn into_inner(self) -> W {
        self.writer
    }
}

impl<W: Write + Seek + Send> Muxer for Mp4Muxer<W> {
    fn format_name(&self) -> &'static str {
        "mp4"
    }

    fn add_stream(&mut self, stream: &Stream) -> Result<StreamId> {
        if self.state != MuxerState::Init {
            return Err(MediaError::InvalidData(
                "cannot add MP4 stream after write_header".to_owned(),
            ));
        }

        let track_idx = self.tracks.len();
        let track_id = u32::try_from(track_idx + 1)
            .map_err(|_| MediaError::InvalidData("too many MP4 tracks".to_owned()))?;
        let assigned_id = StreamId(track_id);

        let timescale = if stream.time_base.num() == 1 {
            stream.time_base.den().max(1)
        } else {
            90_000
        };
        let time_base = TimeBase::new(1, timescale)?;

        let mut stored = stream.clone();
        stored.id = assigned_id;
        stored.index = track_idx;
        stored.time_base = time_base;

        self.tracks.push(MuxTrack {
            track_id,
            stream: stored,
            time_base,
            timescale,
            samples: Vec::new(),
        });
        self.stream_to_track.insert(assigned_id, track_idx);
        Ok(assigned_id)
    }

    fn write_header(&mut self) -> Result<()> {
        if self.state != MuxerState::Init {
            return Err(MediaError::InvalidData(
                "MP4 write_header called in invalid state".to_owned(),
            ));
        }
        if self.tracks.is_empty() {
            return Err(MediaError::InvalidData(
                "cannot write MP4 header with zero streams".to_owned(),
            ));
        }

        let mut ftyp_payload = Vec::with_capacity(24);
        ftyp_payload.extend_from_slice(b"isom");
        ftyp_payload.extend_from_slice(&0x0000_0200_u32.to_be_bytes());
        ftyp_payload.extend_from_slice(b"isom");
        ftyp_payload.extend_from_slice(b"iso2");
        ftyp_payload.extend_from_slice(b"avc1");
        ftyp_payload.extend_from_slice(b"mp41");
        let ftyp = make_box(*b"ftyp", &ftyp_payload);
        self.writer.write_all(&ftyp)?;

        self.mdat_offset = self.writer.stream_position()?;
        if self.faststart {
            self.staging = MdatStaging::Memory(Vec::new());
            self.mdat_end = 0;
        } else {
            // 64-bit extended size mdat header patched in finalize().
            self.writer.write_all(&1_u32.to_be_bytes())?;
            self.writer.write_all(b"mdat")?;
            self.writer.write_all(&0_u64.to_be_bytes())?;
            self.mdat_end = self.mdat_offset + 16;
        }
        self.state = MuxerState::Writing;
        Ok(())
    }

    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.state != MuxerState::Writing {
            return Err(MediaError::InvalidData(
                "MP4 write_packet called outside Writing state".to_owned(),
            ));
        }

        let &track_idx = self
            .stream_to_track
            .get(&packet.stream_id)
            .ok_or(MediaError::StreamNotFound(packet.stream_id))?;

        let size = u32::try_from(packet.data.len())
            .map_err(|_| MediaError::InvalidData("MP4 packet size exceeds u32".to_owned()))?;
        let offset = self.mdat_end;
        if self.faststart {
            self.staging.write_bytes(&packet.data)?;
        } else {
            self.writer.write_all(&packet.data)?;
        }
        self.mdat_end = self
            .mdat_end
            .checked_add(u64::from(size))
            .ok_or_else(|| MediaError::InvalidData("MP4 mdat offset overflow".to_owned()))?;

        let target_tb = self.tracks[track_idx].time_base;
        let rescale = |opt: Option<i64>| -> Result<Option<i64>> {
            match opt {
                Some(v) => TimeBase::rescale(v, packet.time_base, target_tb)
                    .map(Some)
                    .ok_or_else(|| {
                        MediaError::InvalidTimestamp(
                            "MP4 mux timestamp rescale overflow".to_owned(),
                        )
                    }),
                None => Ok(None),
            }
        };

        self.tracks[track_idx].samples.push(MuxSample {
            offset,
            size,
            dts: rescale(packet.dts)?,
            pts: rescale(packet.pts)?,
            duration: rescale(packet.duration)?,
            is_keyframe: packet.is_keyframe(),
        });
        Ok(())
    }

    fn finalize(&mut self) -> Result<()> {
        if self.state != MuxerState::Writing {
            return Err(MediaError::InvalidData(
                "MP4 finalize called before write_header or already finalized".to_owned(),
            ));
        }

        if self.faststart {
            let payload_len = self.mdat_end;
            let rel_offsets: Vec<Vec<u64>> = self
                .tracks
                .iter()
                .map(|t| t.samples.iter().map(|s| s.offset).collect())
                .collect();

            let mut moov_len = u64::try_from(build_moov(&self.tracks)?.len())
                .map_err(|_| MediaError::InvalidData("MP4 moov size overflow".to_owned()))?;
            let mut moov = Vec::new();
            for _ in 0..3 {
                let mdat_payload_base = self
                    .mdat_offset
                    .checked_add(moov_len)
                    .and_then(|v| v.checked_add(16))
                    .ok_or_else(|| {
                        MediaError::InvalidData("MP4 faststart offset overflow".to_owned())
                    })?;
                for (track, rels) in self.tracks.iter_mut().zip(rel_offsets.iter()) {
                    for (sample, &rel) in track.samples.iter_mut().zip(rels.iter()) {
                        sample.offset = mdat_payload_base.checked_add(rel).ok_or_else(|| {
                            MediaError::InvalidData("MP4 sample offset overflow".to_owned())
                        })?;
                    }
                }
                moov = build_moov(&self.tracks)?;
                let next_len = u64::try_from(moov.len())
                    .map_err(|_| MediaError::InvalidData("MP4 moov size overflow".to_owned()))?;
                if next_len == moov_len {
                    break;
                }
                moov_len = next_len;
            }

            let mdat_total = 16_u64
                .checked_add(payload_len)
                .ok_or_else(|| MediaError::InvalidData("MP4 mdat size overflow".to_owned()))?;
            self.writer.write_all(&moov)?;
            self.writer.write_all(&1_u32.to_be_bytes())?;
            self.writer.write_all(b"mdat")?;
            self.writer.write_all(&mdat_total.to_be_bytes())?;
            self.staging.copy_to(&mut self.writer)?;
            self.writer.flush()?;
            self.state = MuxerState::Finalized;
            return Ok(());
        }

        let mdat_size = self.mdat_end.saturating_sub(self.mdat_offset);
        self.writer.seek(SeekFrom::Start(self.mdat_offset + 8))?;
        self.writer.write_all(&mdat_size.to_be_bytes())?;

        self.writer.seek(SeekFrom::Start(self.mdat_end))?;
        let moov = build_moov(&self.tracks)?;
        self.writer.write_all(&moov)?;
        self.writer.flush()?;
        self.state = MuxerState::Finalized;
        Ok(())
    }
}

fn make_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = u32::try_from(8 + payload.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.extend_from_slice(payload);
    out
}

fn make_full_box(fourcc: [u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(4 + payload.len());
    full.push(version);
    full.extend_from_slice(&flags.to_be_bytes()[1..4]);
    full.extend_from_slice(payload);
    make_box(fourcc, &full)
}

fn resolve_track_timing(samples: &[MuxSample], timescale: u32) -> (Vec<u32>, Vec<i32>, u64) {
    let n = samples.len();
    if n == 0 {
        return (Vec::new(), Vec::new(), 0);
    }

    let fallback_delta = infer_fallback_delta(samples, timescale);
    let all_have_dts = samples.iter().all(|s| s.dts.is_some());

    let mut dts_list = Vec::with_capacity(n);
    let mut deltas = Vec::with_capacity(n);

    if all_have_dts {
        let base_dts = samples[0].dts.unwrap_or(0);
        for s in samples {
            dts_list.push(s.dts.unwrap_or(base_dts).saturating_sub(base_dts));
        }
        for i in 0..n {
            let delta = if i + 1 < n {
                dts_list[i + 1].saturating_sub(dts_list[i]).max(0)
            } else {
                samples[i]
                    .duration
                    .filter(|&d| d > 0)
                    .or_else(|| deltas.last().map(|&d| i64::from(d)))
                    .unwrap_or(i64::from(fallback_delta))
            };
            deltas.push(u32::try_from(delta).unwrap_or(fallback_delta));
        }
    } else {
        let mut cur_dts = 0_i64;
        for s in samples {
            let d = s
                .duration
                .filter(|&v| v > 0)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(fallback_delta);
            dts_list.push(cur_dts);
            deltas.push(d);
            cur_dts = cur_dts.saturating_add(i64::from(d));
        }
    }

    let mut cts_offsets = Vec::with_capacity(n);
    for (s, &dts) in samples.iter().zip(dts_list.iter()) {
        let pts = s.pts.unwrap_or(dts);
        let diff = pts.saturating_sub(dts);
        cts_offsets.push(i32::try_from(diff).unwrap_or(0));
    }

    let total_dur: u64 = deltas.iter().map(|&d| u64::from(d)).sum();
    (deltas, cts_offsets, total_dur)
}

fn infer_fallback_delta(samples: &[MuxSample], timescale: u32) -> u32 {
    if let Some(d) = samples.iter().filter_map(|s| s.duration).find(|&d| d > 0) {
        if let Ok(v) = u32::try_from(d) {
            return v;
        }
    }
    let mut pts_vals: Vec<i64> = samples.iter().filter_map(|s| s.pts).collect();
    pts_vals.sort_unstable();
    pts_vals.dedup();
    if let Some(min_pos) = pts_vals
        .windows(2)
        .filter_map(|w| {
            let diff = w[1].saturating_sub(w[0]);
            if diff > 0 { Some(diff) } else { None }
        })
        .min()
    {
        if let Ok(v) = u32::try_from(min_pos) {
            return v;
        }
    }
    (timescale / 25).max(1)
}

fn build_moov(tracks: &[MuxTrack]) -> Result<Vec<u8>> {
    let mut trak_boxes = Vec::with_capacity(tracks.len());
    let mut max_movie_dur = 0_u64;

    for track in tracks {
        let (trak, dur_ms) = build_trak(track, MOVIE_TIMESCALE)?;
        trak_boxes.push(trak);
        max_movie_dur = max_movie_dur.max(dur_ms);
    }

    let next_track_id = u32::try_from(tracks.len() + 1).unwrap_or(u32::MAX);
    let mvhd = build_mvhd(MOVIE_TIMESCALE, max_movie_dur, next_track_id);

    let mut moov_p = Vec::new();
    moov_p.extend_from_slice(&mvhd);
    for t in &trak_boxes {
        moov_p.extend_from_slice(t);
    }
    Ok(make_box(*b"moov", &moov_p))
}

fn build_mvhd(timescale: u32, duration: u64, next_track_id: u32) -> Vec<u8> {
    let use_v1 = duration > u64::from(u32::MAX);
    let mut p = Vec::new();
    if use_v1 {
        p.extend_from_slice(&0_u64.to_be_bytes());
        p.extend_from_slice(&0_u64.to_be_bytes());
        p.extend_from_slice(&timescale.to_be_bytes());
        p.extend_from_slice(&duration.to_be_bytes());
    } else {
        p.extend_from_slice(&0_u32.to_be_bytes());
        p.extend_from_slice(&0_u32.to_be_bytes());
        p.extend_from_slice(&timescale.to_be_bytes());
        p.extend_from_slice(&(u32::try_from(duration).unwrap_or(u32::MAX)).to_be_bytes());
    }
    p.extend_from_slice(&0x0001_0000_u32.to_be_bytes()); // rate 1.0
    p.extend_from_slice(&0x0100_u16.to_be_bytes()); // volume 1.0
    p.extend_from_slice(&[0_u8; 10]); // reserved
    write_identity_matrix(&mut p);
    p.extend_from_slice(&[0_u8; 24]); // pre_defined
    p.extend_from_slice(&next_track_id.to_be_bytes());
    make_full_box(*b"mvhd", u8::from(use_v1), 0, &p)
}

fn build_trak(track: &MuxTrack, movie_timescale: u32) -> Result<(Vec<u8>, u64)> {
    let (deltas, cts_offsets, track_dur) = resolve_track_timing(&track.samples, track.timescale);
    let dur_movie = if track.timescale > 0 {
        u64::try_from(
            u128::from(track_dur) * u128::from(movie_timescale) / u128::from(track.timescale),
        )
        .unwrap_or(u64::MAX)
    } else {
        track_dur
    };

    let tkhd = build_tkhd(track, dur_movie);
    let mdhd = build_mdhd(track.timescale, track_dur);
    let hdlr = build_hdlr(track.stream.media_type);
    let stbl = build_stbl(track, &deltas, &cts_offsets)?;

    let mut dinf_url = Vec::new();
    let dref_entry = make_full_box(*b"url ", 0, 1, &dinf_url);
    dinf_url.extend_from_slice(&1_u32.to_be_bytes());
    dinf_url.extend_from_slice(&dref_entry);
    let dinf = make_box(*b"dinf", &make_full_box(*b"dref", 0, 0, &dinf_url));

    let media_hdr = match track.stream.media_type {
        MediaType::Video => make_full_box(*b"vmhd", 0, 1, &[0_u8; 8]),
        MediaType::Audio => make_full_box(*b"smhd", 0, 0, &[0_u8; 4]),
        _ => make_full_box(*b"nmhd", 0, 0, &[]),
    };

    let mut minf_p = Vec::new();
    minf_p.extend_from_slice(&media_hdr);
    minf_p.extend_from_slice(&dinf);
    minf_p.extend_from_slice(&stbl);
    let minf = make_box(*b"minf", &minf_p);

    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&mdhd);
    mdia_p.extend_from_slice(&hdlr);
    mdia_p.extend_from_slice(&minf);
    let mdia = make_box(*b"mdia", &mdia_p);

    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd);
    trak_p.extend_from_slice(&mdia);
    Ok((make_box(*b"trak", &trak_p), dur_movie))
}

fn build_tkhd(track: &MuxTrack, dur_movie: u64) -> Vec<u8> {
    let use_v1 = dur_movie > u64::from(u32::MAX);
    let mut p = Vec::new();
    if use_v1 {
        p.extend_from_slice(&0_u64.to_be_bytes());
        p.extend_from_slice(&0_u64.to_be_bytes());
        p.extend_from_slice(&track.track_id.to_be_bytes());
        p.extend_from_slice(&0_u32.to_be_bytes());
        p.extend_from_slice(&dur_movie.to_be_bytes());
    } else {
        p.extend_from_slice(&0_u32.to_be_bytes());
        p.extend_from_slice(&0_u32.to_be_bytes());
        p.extend_from_slice(&track.track_id.to_be_bytes());
        p.extend_from_slice(&0_u32.to_be_bytes());
        p.extend_from_slice(&(u32::try_from(dur_movie).unwrap_or(u32::MAX)).to_be_bytes());
    }
    p.extend_from_slice(&[0_u8; 8]); // reserved
    p.extend_from_slice(&0_u16.to_be_bytes()); // layer
    p.extend_from_slice(&0_u16.to_be_bytes()); // alternate_group
    let vol: u16 = if track.stream.media_type == MediaType::Audio {
        0x0100
    } else {
        0
    };
    p.extend_from_slice(&vol.to_be_bytes());
    p.extend_from_slice(&0_u16.to_be_bytes()); // reserved
    write_identity_matrix(&mut p);

    let (w, h) = track
        .stream
        .codec
        .video
        .as_ref()
        .map_or((0, 0), |v| (v.width, v.height));
    p.extend_from_slice(&(w << 16).to_be_bytes());
    p.extend_from_slice(&(h << 16).to_be_bytes());
    make_full_box(*b"tkhd", u8::from(use_v1), 3, &p)
}

fn build_mdhd(timescale: u32, duration: u64) -> Vec<u8> {
    let use_v1 = duration > u64::from(u32::MAX);
    let mut p = Vec::new();
    if use_v1 {
        p.extend_from_slice(&0_u64.to_be_bytes());
        p.extend_from_slice(&0_u64.to_be_bytes());
        p.extend_from_slice(&timescale.to_be_bytes());
        p.extend_from_slice(&duration.to_be_bytes());
    } else {
        p.extend_from_slice(&0_u32.to_be_bytes());
        p.extend_from_slice(&0_u32.to_be_bytes());
        p.extend_from_slice(&timescale.to_be_bytes());
        p.extend_from_slice(&(u32::try_from(duration).unwrap_or(u32::MAX)).to_be_bytes());
    }
    p.extend_from_slice(&0x55C4_u16.to_be_bytes()); // "und" language
    p.extend_from_slice(&0_u16.to_be_bytes());
    make_full_box(*b"mdhd", u8::from(use_v1), 0, &p)
}

fn build_hdlr(media_type: MediaType) -> Vec<u8> {
    let (handler, name): ([u8; 4], &[u8]) = match media_type {
        MediaType::Video => (*b"vide", b"VideoHandler\0"),
        MediaType::Audio => (*b"soun", b"SoundHandler\0"),
        MediaType::Subtitle => (*b"sbtl", b"SubtitleHandler\0"),
        _ => (*b"meta", b"DataHandler\0"),
    };
    let mut p = Vec::new();
    p.extend_from_slice(&0_u32.to_be_bytes()); // pre_defined
    p.extend_from_slice(&handler);
    p.extend_from_slice(&[0_u8; 12]); // reserved
    p.extend_from_slice(name);
    make_full_box(*b"hdlr", 0, 0, &p)
}

fn build_stbl(track: &MuxTrack, deltas: &[u32], cts_offsets: &[i32]) -> Result<Vec<u8>> {
    let mut stbl_p = Vec::new();
    stbl_p.extend_from_slice(&build_stsd(&track.stream)?);
    stbl_p.extend_from_slice(&build_stts(deltas));
    if let Some(ctts) = build_ctts(cts_offsets) {
        stbl_p.extend_from_slice(&ctts);
    }
    if let Some(stss) = build_stss(&track.samples, track.stream.media_type == MediaType::Video) {
        stbl_p.extend_from_slice(&stss);
    }
    stbl_p.extend_from_slice(&build_stsc(track.samples.len()));
    stbl_p.extend_from_slice(&build_stsz(&track.samples));
    stbl_p.extend_from_slice(&build_stco_or_co64(&track.samples));
    Ok(make_box(*b"stbl", &stbl_p))
}

fn build_stsd(stream: &Stream) -> Result<Vec<u8>> {
    let entry = match stream.media_type {
        MediaType::Video => build_video_sample_entry(stream)?,
        MediaType::Audio => build_audio_sample_entry(stream)?,
        _ => {
            return Err(MediaError::UnsupportedFormat(format!(
                "MP4 muxer unsupported stream media type {:?}",
                stream.media_type
            )));
        }
    };
    let mut p = Vec::new();
    p.extend_from_slice(&1_u32.to_be_bytes());
    p.extend_from_slice(&entry);
    Ok(make_full_box(*b"stsd", 0, 0, &p))
}

fn build_video_sample_entry(stream: &Stream) -> Result<Vec<u8>> {
    let (fourcc, cfg_tag) = match &stream.codec.codec_id {
        CodecId::H264 => (*b"avc1", Some(*b"avcC")),
        CodecId::H265 => (*b"hvc1", Some(*b"hvcC")),
        CodecId::Vp9 => (*b"vp09", Some(*b"vpcC")),
        CodecId::Av1 => (*b"av01", Some(*b"av1C")),
        other => {
            return Err(MediaError::UnsupportedCodec(other.clone()));
        }
    };

    let (w, h) = stream
        .codec
        .video
        .as_ref()
        .map_or((0, 0), |v| (v.width, v.height));
    let w16 = u16::try_from(w).unwrap_or(u16::MAX);
    let h16 = u16::try_from(h).unwrap_or(u16::MAX);

    let mut p = Vec::new();
    p.extend_from_slice(&[0_u8; 6]); // reserved
    p.extend_from_slice(&1_u16.to_be_bytes()); // data_reference_index
    p.extend_from_slice(&[0_u8; 16]); // pre_defined + reserved
    p.extend_from_slice(&w16.to_be_bytes());
    p.extend_from_slice(&h16.to_be_bytes());
    p.extend_from_slice(&0x0048_0000_u32.to_be_bytes()); // horizresolution 72 dpi
    p.extend_from_slice(&0x0048_0000_u32.to_be_bytes()); // vertresolution 72 dpi
    p.extend_from_slice(&0_u32.to_be_bytes()); // reserved
    p.extend_from_slice(&1_u16.to_be_bytes()); // frame_count
    p.extend_from_slice(&[0_u8; 32]); // compressorname
    p.extend_from_slice(&0x0018_u16.to_be_bytes()); // depth 24-bit
    p.extend_from_slice(&(-1_i16).to_be_bytes()); // pre_defined

    if let Some(tag) = cfg_tag {
        if !stream.codec.extra_data.is_empty() {
            p.extend_from_slice(&make_box(tag, &stream.codec.extra_data));
        }
    }

    Ok(make_box(fourcc, &p))
}

fn build_audio_sample_entry(stream: &Stream) -> Result<Vec<u8>> {
    let fourcc = match &stream.codec.codec_id {
        CodecId::Aac => *b"mp4a",
        CodecId::Opus => *b"Opus",
        CodecId::Flac => *b"fLaC",
        CodecId::Pcm => *b"sowt",
        other => {
            return Err(MediaError::UnsupportedCodec(other.clone()));
        }
    };

    let (sample_rate, channels) = stream
        .codec
        .audio
        .as_ref()
        .map_or((48_000, 2), |a| (a.sample_rate, a.channels));

    let mut p = Vec::new();
    p.extend_from_slice(&[0_u8; 6]); // reserved
    p.extend_from_slice(&1_u16.to_be_bytes()); // data_reference_index
    p.extend_from_slice(&[0_u8; 8]); // version(2) + revision(2) + vendor(4)
    p.extend_from_slice(&channels.to_be_bytes());
    p.extend_from_slice(&16_u16.to_be_bytes()); // sample_size
    p.extend_from_slice(&0_u32.to_be_bytes()); // pre_defined + reserved
    p.extend_from_slice(&(sample_rate << 16).to_be_bytes());

    if stream.codec.codec_id == CodecId::Aac {
        p.extend_from_slice(&build_esds(&stream.codec.extra_data));
    }

    Ok(make_box(fourcc, &p))
}

fn write_mp4_descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    let len = body.len();
    let mut len_bytes = [0_u8; 4];
    let len_count = if len < 128 {
        len_bytes[0] = u8::try_from(len).unwrap_or(0);
        1
    } else {
        let mut v = len;
        let mut tmp = [0_u8; 4];
        let mut count = 0_usize;
        while count < 4 {
            tmp[count] = u8::try_from(v & 0x7F).unwrap_or(0);
            v >>= 7;
            count += 1;
            if v == 0 {
                break;
            }
        }
        for i in 0..count {
            let b = tmp[count - 1 - i];
            len_bytes[i] = if i + 1 < count { b | 0x80 } else { b };
        }
        count
    };

    let mut out = Vec::with_capacity(1 + len_count + body.len());
    out.push(tag);
    out.extend_from_slice(&len_bytes[..len_count]);
    out.extend_from_slice(body);
    out
}

fn build_esds(asc: &[u8]) -> Vec<u8> {
    let mut dcd_body = Vec::with_capacity(15 + asc.len());
    dcd_body.push(0x40); // objectTypeIndication = MPEG-4 Audio
    dcd_body.push(0x15); // streamType = AudioStream | reserved=1
    dcd_body.extend_from_slice(&[0_u8; 3]); // bufferSizeDB
    dcd_body.extend_from_slice(&0_u32.to_be_bytes()); // maxBitrate
    dcd_body.extend_from_slice(&0_u32.to_be_bytes()); // avgBitrate
    if !asc.is_empty() {
        dcd_body.extend_from_slice(&write_mp4_descriptor(0x05, asc));
    }
    let dcd = write_mp4_descriptor(0x04, &dcd_body);
    let sl = write_mp4_descriptor(0x06, &[0x02]);

    let mut es_body = Vec::with_capacity(3 + dcd.len() + sl.len());
    es_body.extend_from_slice(&[0x00, 0x01, 0x00]); // ES_ID=1, flags=0
    es_body.extend_from_slice(&dcd);
    es_body.extend_from_slice(&sl);
    make_full_box(*b"esds", 0, 0, &write_mp4_descriptor(0x03, &es_body))
}

fn build_stts(deltas: &[u32]) -> Vec<u8> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in deltas {
        if let Some(last) = runs.last_mut() {
            if last.1 == d {
                last.0 += 1;
                continue;
            }
        }
        runs.push((1, d));
    }
    let mut p = Vec::with_capacity(4 + runs.len() * 8);
    p.extend_from_slice(&(u32::try_from(runs.len()).unwrap_or(0)).to_be_bytes());
    for (cnt, delta) in runs {
        p.extend_from_slice(&cnt.to_be_bytes());
        p.extend_from_slice(&delta.to_be_bytes());
    }
    make_full_box(*b"stts", 0, 0, &p)
}

fn build_ctts(offsets: &[i32]) -> Option<Vec<u8>> {
    if offsets.iter().all(|&o| o == 0) {
        return None;
    }
    let mut runs: Vec<(u32, i32)> = Vec::new();
    for &off in offsets {
        if let Some(last) = runs.last_mut() {
            if last.1 == off {
                last.0 += 1;
                continue;
            }
        }
        runs.push((1, off));
    }
    let mut p = Vec::with_capacity(4 + runs.len() * 8);
    p.extend_from_slice(&(u32::try_from(runs.len()).unwrap_or(0)).to_be_bytes());
    for (cnt, off) in runs {
        p.extend_from_slice(&cnt.to_be_bytes());
        p.extend_from_slice(&off.to_be_bytes());
    }
    Some(make_full_box(*b"ctts", 1, 0, &p))
}

fn build_stss(samples: &[MuxSample], is_video: bool) -> Option<Vec<u8>> {
    if !is_video || samples.iter().all(|s| s.is_keyframe) {
        return None;
    }
    let keys: Vec<u32> = samples
        .iter()
        .enumerate()
        .filter(|(_, s)| s.is_keyframe)
        .filter_map(|(i, _)| u32::try_from(i + 1).ok())
        .collect();
    if keys.is_empty() {
        return None;
    }
    let mut p = Vec::with_capacity(4 + keys.len() * 4);
    p.extend_from_slice(&(u32::try_from(keys.len()).unwrap_or(0)).to_be_bytes());
    for k in keys {
        p.extend_from_slice(&k.to_be_bytes());
    }
    Some(make_full_box(*b"stss", 0, 0, &p))
}

fn build_stsc(sample_count: usize) -> Vec<u8> {
    if sample_count == 0 {
        return make_full_box(*b"stsc", 0, 0, &0_u32.to_be_bytes());
    }
    let mut p = Vec::with_capacity(16);
    p.extend_from_slice(&1_u32.to_be_bytes());
    p.extend_from_slice(&1_u32.to_be_bytes()); // first_chunk
    p.extend_from_slice(&1_u32.to_be_bytes()); // samples_per_chunk
    p.extend_from_slice(&1_u32.to_be_bytes()); // sample_description_index
    make_full_box(*b"stsc", 0, 0, &p)
}

fn build_stsz(samples: &[MuxSample]) -> Vec<u8> {
    let mut p = Vec::with_capacity(8 + samples.len() * 4);
    p.extend_from_slice(&0_u32.to_be_bytes());
    p.extend_from_slice(&(u32::try_from(samples.len()).unwrap_or(0)).to_be_bytes());
    for s in samples {
        p.extend_from_slice(&s.size.to_be_bytes());
    }
    make_full_box(*b"stsz", 0, 0, &p)
}

fn build_stco_or_co64(samples: &[MuxSample]) -> Vec<u8> {
    let fits_32 = samples.iter().all(|s| u32::try_from(s.offset).is_ok());
    if fits_32 {
        let mut p = Vec::with_capacity(4 + samples.len() * 4);
        p.extend_from_slice(&(u32::try_from(samples.len()).unwrap_or(0)).to_be_bytes());
        for s in samples {
            p.extend_from_slice(&(u32::try_from(s.offset).unwrap_or(u32::MAX)).to_be_bytes());
        }
        make_full_box(*b"stco", 0, 0, &p)
    } else {
        let mut p = Vec::with_capacity(4 + samples.len() * 8);
        p.extend_from_slice(&(u32::try_from(samples.len()).unwrap_or(0)).to_be_bytes());
        for s in samples {
            p.extend_from_slice(&s.offset.to_be_bytes());
        }
        make_full_box(*b"co64", 0, 0, &p)
    }
}

fn write_identity_matrix(out: &mut Vec<u8>) {
    for val in [0x0001_0000_u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        out.extend_from_slice(&val.to_be_bytes());
    }
}

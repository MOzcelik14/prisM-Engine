//! Matroska (`.mkv`) EBML [`Muxer`] implementation.

use std::collections::HashMap;
use std::io::{Seek, SeekFrom, Write};

use media_core::{
    CodecId, MediaError, MediaType, Packet, PacketFlags, Result, Stream, StreamId, TimeBase,
    Timestamp,
};

use crate::mkv::elements::{
    ID_CLUSTER, ID_CLUSTER_TIMESTAMP, ID_CUES, ID_EBML, ID_INFO, ID_SEGMENT, ID_SIMPLE_BLOCK,
    ID_TRACKS,
};
use crate::muxer::Muxer;

const ID_EBML_VERSION: u32 = 0x4286;
const ID_EBML_READ_VERSION: u32 = 0x42F7;
const ID_EBML_MAX_ID_LENGTH: u32 = 0x42F2;
const ID_EBML_MAX_SIZE_LENGTH: u32 = 0x42F3;
const ID_DOC_TYPE: u32 = 0x4282;
const ID_DOC_TYPE_VERSION: u32 = 0x4287;
const ID_DOC_TYPE_READ_VERSION: u32 = 0x4285;

const ID_TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const ID_MUXING_APP: u32 = 0x4D80;
const ID_WRITING_APP: u32 = 0x5741;
const ID_DURATION: u32 = 0x4489;

const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_UID: u32 = 0x73C5;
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

const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_TRACK: u32 = 0xF7;
const ID_CUE_CLUSTER_POSITION: u32 = 0xF1;

const MAX_CLUSTER_SPAN_MS: i64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EbmlProfile {
    Matroska,
    Webm,
}

impl EbmlProfile {
    const fn doc_type(self) -> &'static str {
        match self {
            Self::Matroska => "matroska",
            Self::Webm => "webm",
        }
    }

    const fn format_name(self) -> &'static str {
        match self {
            Self::Matroska => "matroska",
            Self::Webm => "webm",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CueEntry {
    time_ms: u64,
    track_number: u64,
    cluster_rel_pos: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MkvMuxerState {
    Init,
    Writing,
    Finalized,
}

#[derive(Debug)]
struct MkvMuxTrack {
    track_number: u64,
    stream: Stream,
}

/// Matroska (`.mkv`) muxer writing EBML headers, `Info`, `Tracks`, `Cluster` `SimpleBlock`s, and `Cues`.
pub struct MkvMuxer<W> {
    writer: W,
    profile: EbmlProfile,
    state: MkvMuxerState,
    tracks: Vec<MkvMuxTrack>,
    stream_map: HashMap<StreamId, usize>,
    segment_size_offset: u64,
    segment_data_offset: u64,
    duration_value_offset: u64,
    cluster_ts_ms: Option<i64>,
    cluster_cue_track: Option<u64>,
    cluster_buf: Vec<u8>,
    cues: Vec<CueEntry>,
    max_end_ms: i64,
    last_pts_ms: Vec<i64>,
}

/// `WebM` (`.webm`) muxer writing EBML (`DocType = "webm"`), `Info`, `Tracks` (`V_AV1`/`V_VP9`, `A_OPUS`/`A_VORBIS`), `Cluster` `SimpleBlock`s, and `Cues`.
pub struct WebmMuxer<W>(MkvMuxer<W>);

impl<W: Write + Seek + Send> WebmMuxer<W> {
    /// Creates a new `WebM` muxer writing into `writer`.
    pub fn new(writer: W) -> Self {
        Self(MkvMuxer::with_profile(writer, EbmlProfile::Webm))
    }
}

impl<W: Write + Seek + Send> Muxer for WebmMuxer<W> {
    fn format_name(&self) -> &str {
        self.0.format_name()
    }

    fn add_stream(&mut self, stream: &Stream) -> Result<StreamId> {
        self.0.add_stream(stream)
    }

    fn write_header(&mut self) -> Result<()> {
        self.0.write_header()
    }

    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        self.0.write_packet(packet)
    }

    fn finalize(&mut self) -> Result<()> {
        self.0.finalize()
    }
}

impl<W: Write + Seek + Send> MkvMuxer<W> {
    /// Creates a new Matroska muxer writing into `writer`.
    pub fn new(writer: W) -> Self {
        Self::with_profile(writer, EbmlProfile::Matroska)
    }

    fn with_profile(writer: W, profile: EbmlProfile) -> Self {
        Self {
            writer,
            profile,
            state: MkvMuxerState::Init,
            tracks: Vec::new(),
            stream_map: HashMap::new(),
            segment_size_offset: 0,
            segment_data_offset: 0,
            duration_value_offset: 0,
            cluster_ts_ms: None,
            cluster_cue_track: None,
            cluster_buf: Vec::new(),
            cues: Vec::new(),
            max_end_ms: 0,
            last_pts_ms: Vec::new(),
        }
    }

    fn flush_cluster(&mut self) -> Result<()> {
        let Some(ts_ms) = self.cluster_ts_ms.take() else {
            return Ok(());
        };
        let cue_track = self.cluster_cue_track.take();
        if self.cluster_buf.is_empty() {
            return Ok(());
        }

        let cluster_pos = self.writer.stream_position()?;
        if let Some(track_number) = cue_track {
            self.cues.push(CueEntry {
                time_ms: u64::try_from(ts_ms.max(0)).unwrap_or(0),
                track_number,
                cluster_rel_pos: cluster_pos.saturating_sub(self.segment_data_offset),
            });
        }

        let mut payload = Vec::with_capacity(16 + self.cluster_buf.len());
        write_ebml_uint_elem(
            &mut payload,
            ID_CLUSTER_TIMESTAMP,
            u64::try_from(ts_ms.max(0)).unwrap_or(0),
        );
        payload.extend_from_slice(&self.cluster_buf);
        self.cluster_buf.clear();

        let mut elem = Vec::with_capacity(12 + payload.len());
        write_ebml_id(&mut elem, ID_CLUSTER);
        write_vint_size(&mut elem, payload.len() as u64);
        elem.extend_from_slice(&payload);
        self.writer.write_all(&elem)?;
        Ok(())
    }
}

impl<W: Write + Seek + Send> Muxer for MkvMuxer<W> {
    fn format_name(&self) -> &'static str {
        self.profile.format_name()
    }

    fn add_stream(&mut self, stream: &Stream) -> Result<StreamId> {
        if self.state != MkvMuxerState::Init {
            return Err(MediaError::InvalidData(
                "cannot add MKV/WebM stream after header was written".to_owned(),
            ));
        }
        let _ = map_codec_id(self.profile, &stream.codec)?;
        let idx = self.tracks.len();
        let track_number = u64::try_from(idx + 1)
            .map_err(|_| MediaError::InvalidData("track count overflow".to_owned()))?;
        let assigned_id = StreamId(u32::try_from(track_number).unwrap_or(u32::MAX));

        let mut cloned = stream.clone();
        cloned.id = assigned_id;
        cloned.index = idx;

        self.tracks.push(MkvMuxTrack {
            track_number,
            stream: cloned,
        });
        self.stream_map.insert(stream.id, idx);
        self.stream_map.insert(assigned_id, idx);
        self.last_pts_ms.push(0);
        Ok(assigned_id)
    }

    fn write_header(&mut self) -> Result<()> {
        if self.state != MkvMuxerState::Init {
            return Err(MediaError::InvalidData(
                "MKV header already written".to_owned(),
            ));
        }
        if self.tracks.is_empty() {
            return Err(MediaError::InvalidData(
                "cannot write MKV header with no streams".to_owned(),
            ));
        }

        // 1. EBML header
        let mut ebml_body = Vec::new();
        write_ebml_uint_elem(&mut ebml_body, ID_EBML_VERSION, 1);
        write_ebml_uint_elem(&mut ebml_body, ID_EBML_READ_VERSION, 1);
        write_ebml_uint_elem(&mut ebml_body, ID_EBML_MAX_ID_LENGTH, 4);
        write_ebml_uint_elem(&mut ebml_body, ID_EBML_MAX_SIZE_LENGTH, 8);
        write_ebml_str_elem(&mut ebml_body, ID_DOC_TYPE, self.profile.doc_type());
        write_ebml_uint_elem(&mut ebml_body, ID_DOC_TYPE_VERSION, 4);
        write_ebml_uint_elem(&mut ebml_body, ID_DOC_TYPE_READ_VERSION, 2);
        let mut ebml_hdr = Vec::with_capacity(8 + ebml_body.len());
        write_ebml_id(&mut ebml_hdr, ID_EBML);
        write_vint_size(&mut ebml_hdr, ebml_body.len() as u64);
        ebml_hdr.extend_from_slice(&ebml_body);
        self.writer.write_all(&ebml_hdr)?;

        // 2. Segment header (8-byte VINT size placeholder)
        let mut seg_hdr = Vec::with_capacity(12);
        write_ebml_id(&mut seg_hdr, ID_SEGMENT);
        self.segment_size_offset =
            self.writer.stream_position()? + u64::try_from(seg_hdr.len()).unwrap_or(0);
        seg_hdr.extend_from_slice(&encode_vint_8(0));
        self.writer.write_all(&seg_hdr)?;
        self.segment_data_offset = self.writer.stream_position()?;

        // 3. Info
        let mut info_body = Vec::new();
        write_ebml_uint_elem(&mut info_body, ID_TIMESTAMP_SCALE, 1_000_000);
        write_ebml_str_elem(&mut info_body, ID_MUXING_APP, "prisM. Engine");
        write_ebml_str_elem(&mut info_body, ID_WRITING_APP, "prisM. Engine");
        let dur_rel_off = {
            write_ebml_id(&mut info_body, ID_DURATION);
            write_vint_size(&mut info_body, 8);
            let off = info_body.len();
            info_body.extend_from_slice(&0.0_f64.to_be_bytes());
            off
        };
        let mut info_elem = Vec::with_capacity(8 + info_body.len());
        write_ebml_id(&mut info_elem, ID_INFO);
        write_vint_size(&mut info_elem, info_body.len() as u64);
        let info_hdr_len = info_elem.len();
        info_elem.extend_from_slice(&info_body);
        let info_start = self.writer.stream_position()?;
        self.duration_value_offset =
            info_start + u64::try_from(info_hdr_len + dur_rel_off).unwrap_or(0);
        self.writer.write_all(&info_elem)?;

        // 4. Tracks
        let mut tracks_body = Vec::new();
        for track in &self.tracks {
            let entry = build_track_entry(self.profile, track)?;
            write_ebml_id(&mut tracks_body, ID_TRACK_ENTRY);
            write_vint_size(&mut tracks_body, entry.len() as u64);
            tracks_body.extend_from_slice(&entry);
        }
        let mut tracks_elem = Vec::with_capacity(8 + tracks_body.len());
        write_ebml_id(&mut tracks_elem, ID_TRACKS);
        write_vint_size(&mut tracks_elem, tracks_body.len() as u64);
        tracks_elem.extend_from_slice(&tracks_body);
        self.writer.write_all(&tracks_elem)?;

        self.state = MkvMuxerState::Writing;
        Ok(())
    }

    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.state != MkvMuxerState::Writing {
            return Err(MediaError::InvalidData(
                "MKV muxer is not in writing state".to_owned(),
            ));
        }
        let &track_idx = self.stream_map.get(&packet.stream_id).ok_or_else(|| {
            MediaError::InvalidData(format!("unknown MKV stream id {}", packet.stream_id.0))
        })?;

        let ms_tb = TimeBase::new(1, 1_000)?;
        let pts_ms = match packet.pts.or(packet.dts) {
            Some(ts) => Timestamp::new(ts, packet.time_base)
                .rescale_to(ms_tb)
                .map_or(self.last_pts_ms[track_idx], |t| t.value.max(0)),
            None => self.last_pts_ms[track_idx],
        };
        let dur_ms = packet
            .duration
            .and_then(|d| Timestamp::new(d.max(0), packet.time_base).rescale_to(ms_tb))
            .map_or(0, |t| t.value.max(0));
        self.last_pts_ms[track_idx] = pts_ms.saturating_add(dur_ms);
        self.max_end_ms = self.max_end_ms.max(self.last_pts_ms[track_idx]);

        let is_video = self.tracks[track_idx].stream.media_type == MediaType::Video;
        let is_keyframe = packet.flags.contains(PacketFlags::KEYFRAME);
        let need_new_cluster = match self.cluster_ts_ms {
            None => true,
            Some(c_ts) => {
                pts_ms < c_ts
                    || (pts_ms - c_ts) >= MAX_CLUSTER_SPAN_MS
                    || (pts_ms - c_ts) > i64::from(i16::MAX)
                    || (is_video && is_keyframe && !self.cluster_buf.is_empty())
            }
        };

        if need_new_cluster {
            self.flush_cluster()?;
            self.cluster_ts_ms = Some(pts_ms);
            let has_video = self
                .tracks
                .iter()
                .any(|t| t.stream.media_type == MediaType::Video);
            if is_keyframe && (is_video || !has_video) {
                self.cluster_cue_track = Some(self.tracks[track_idx].track_number);
            }
        } else if self.cluster_cue_track.is_none() && is_video && is_keyframe {
            self.cluster_cue_track = Some(self.tracks[track_idx].track_number);
        }

        let c_ts = self.cluster_ts_ms.unwrap_or(pts_ms);
        let rel_ts = i16::try_from((pts_ms - c_ts).clamp(i64::from(i16::MIN), i64::from(i16::MAX)))
            .unwrap_or(0);
        let track_num = self.tracks[track_idx].track_number;

        let mut sb_payload = Vec::with_capacity(4 + packet.data.len());
        write_vint_size(&mut sb_payload, track_num);
        sb_payload.extend_from_slice(&rel_ts.to_be_bytes());
        sb_payload.push(if is_keyframe { 0x80 } else { 0x00 });
        sb_payload.extend_from_slice(&packet.data);

        write_ebml_id(&mut self.cluster_buf, ID_SIMPLE_BLOCK);
        write_vint_size(&mut self.cluster_buf, sb_payload.len() as u64);
        self.cluster_buf.extend_from_slice(&sb_payload);
        Ok(())
    }

    fn finalize(&mut self) -> Result<()> {
        if self.state == MkvMuxerState::Finalized {
            return Ok(());
        }
        if self.state != MkvMuxerState::Writing {
            return Err(MediaError::InvalidData(
                "cannot finalize MKV muxer before write_header".to_owned(),
            ));
        }

        self.flush_cluster()?;
        if !self.cues.is_empty() {
            let mut cues_body = Vec::new();
            for cue in &self.cues {
                let mut pos_body = Vec::new();
                write_ebml_uint_elem(&mut pos_body, ID_CUE_TRACK, cue.track_number);
                write_ebml_uint_elem(&mut pos_body, ID_CUE_CLUSTER_POSITION, cue.cluster_rel_pos);

                let mut point_body = Vec::new();
                write_ebml_uint_elem(&mut point_body, ID_CUE_TIME, cue.time_ms);
                write_ebml_bytes_elem(&mut point_body, ID_CUE_TRACK_POSITIONS, &pos_body);

                write_ebml_bytes_elem(&mut cues_body, ID_CUE_POINT, &point_body);
            }
            let mut cues_elem = Vec::with_capacity(8 + cues_body.len());
            write_ebml_id(&mut cues_elem, ID_CUES);
            write_vint_size(&mut cues_elem, cues_body.len() as u64);
            cues_elem.extend_from_slice(&cues_body);
            self.writer.write_all(&cues_elem)?;
        }
        let seg_end = self.writer.stream_position()?;
        let seg_payload_len = seg_end.saturating_sub(self.segment_data_offset);

        self.writer
            .seek(SeekFrom::Start(self.segment_size_offset))?;
        self.writer.write_all(&encode_vint_8(seg_payload_len))?;

        #[allow(clippy::cast_precision_loss)]
        let dur_ms_f64 = self.max_end_ms.max(0) as f64;
        self.writer
            .seek(SeekFrom::Start(self.duration_value_offset))?;
        self.writer.write_all(&dur_ms_f64.to_be_bytes())?;
        self.writer.flush()?;

        self.state = MkvMuxerState::Finalized;
        Ok(())
    }
}

fn map_codec_id(profile: EbmlProfile, codec: &media_core::CodecParameters) -> Result<&'static str> {
    match profile {
        EbmlProfile::Webm => match &codec.codec_id {
            CodecId::Vp9 => Ok("V_VP9"),
            CodecId::Av1 => Ok("V_AV1"),
            CodecId::Opus => Ok("A_OPUS"),
            CodecId::Vorbis => Ok("A_VORBIS"),
            other => Err(MediaError::UnsupportedCodec(other.clone())),
        },
        EbmlProfile::Matroska => match &codec.codec_id {
            CodecId::H264 => Ok("V_MPEG4/ISO/AVC"),
            CodecId::H265 => Ok("V_MPEGH/ISO/HEVC"),
            CodecId::Vp9 => Ok("V_VP9"),
            CodecId::Av1 => Ok("V_AV1"),
            CodecId::Aac => Ok("A_AAC"),
            CodecId::Opus => Ok("A_OPUS"),
            CodecId::Flac => Ok("A_FLAC"),
            CodecId::Vorbis => Ok("A_VORBIS"),
            CodecId::Alac => Ok("A_ALAC"),
            CodecId::Mp3 => Ok("A_MPEG/L3"),
            CodecId::Pcm => {
                if codec.extra_data.first() == Some(&3) {
                    Ok("A_PCM/FLOAT/IEEE")
                } else {
                    Ok("A_PCM/INT/LIT")
                }
            }
            other @ CodecId::Unknown(_) => Err(MediaError::UnsupportedCodec(other.clone())),
        },
    }
}

fn build_track_entry(profile: EbmlProfile, track: &MkvMuxTrack) -> Result<Vec<u8>> {
    let codec_str = map_codec_id(profile, &track.stream.codec)?;
    let track_type = match track.stream.media_type {
        MediaType::Video => 1_u64,
        MediaType::Audio => 2_u64,
        _ => {
            return Err(MediaError::UnsupportedFormat(
                "MKV muxer supports only video and audio tracks".to_owned(),
            ));
        }
    };

    let mut out = Vec::new();
    write_ebml_uint_elem(&mut out, ID_TRACK_NUMBER, track.track_number);
    write_ebml_uint_elem(&mut out, ID_TRACK_UID, track.track_number);
    write_ebml_uint_elem(&mut out, ID_TRACK_TYPE, track_type);
    write_ebml_str_elem(&mut out, ID_CODEC_ID, codec_str);

    if !track.stream.codec.extra_data.is_empty() {
        write_ebml_bytes_elem(&mut out, ID_CODEC_PRIVATE, &track.stream.codec.extra_data);
    }

    if let Some(vp) = &track.stream.codec.video {
        if let Some(fps) = vp.frame_rate
            && fps.num > 0
            && fps.den > 0
        {
            let ns = (u64::from(fps.den) * 1_000_000_000) / u64::from(fps.num);
            write_ebml_uint_elem(&mut out, ID_DEFAULT_DURATION, ns);
        }
        let mut v_body = Vec::new();
        write_ebml_uint_elem(&mut v_body, ID_PIXEL_WIDTH, u64::from(vp.width));
        write_ebml_uint_elem(&mut v_body, ID_PIXEL_HEIGHT, u64::from(vp.height));
        write_ebml_bytes_elem(&mut out, ID_VIDEO, &v_body);
    }

    if let Some(ap) = &track.stream.codec.audio {
        let mut a_body = Vec::new();
        write_ebml_f64_elem(&mut a_body, ID_SAMPLING_FREQ, f64::from(ap.sample_rate));
        write_ebml_uint_elem(&mut a_body, ID_CHANNELS, u64::from(ap.channels.max(1)));
        let bits = match track.stream.codec.extra_data.first().copied() {
            Some(0) => 8_u64,
            Some(2 | 3) => 32_u64,
            Some(4) => 24_u64,
            _ => 16_u64,
        };
        write_ebml_uint_elem(&mut a_body, ID_BIT_DEPTH, bits);
        write_ebml_bytes_elem(&mut out, ID_AUDIO, &a_body);
    }

    Ok(out)
}

fn write_ebml_id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(3);
    out.extend_from_slice(&bytes[start..]);
}

fn encode_vint_8(val: u64) -> [u8; 8] {
    let mut b = val.to_be_bytes();
    b[0] |= 0x01;
    b
}

fn write_vint_size(out: &mut Vec<u8>, val: u64) {
    if val < 0x7F {
        out.push(u8::try_from(val).unwrap_or(0) | 0x80);
    } else if val < 0x3FFF {
        let v = u16::try_from(val).unwrap_or(0) | 0x4000;
        out.extend_from_slice(&v.to_be_bytes());
    } else if val < 0x1F_FFFF {
        let v = u32::try_from(val).unwrap_or(0) | 0x20_0000;
        out.extend_from_slice(&v.to_be_bytes()[1..]);
    } else if val < 0x0FFF_FFFF {
        let v = u32::try_from(val).unwrap_or(0) | 0x1000_0000;
        out.extend_from_slice(&v.to_be_bytes());
    } else {
        out.extend_from_slice(&encode_vint_8(val));
    }
}

fn write_ebml_uint_elem(out: &mut Vec<u8>, id: u32, val: u64) {
    write_ebml_id(out, id);
    if val == 0 {
        write_vint_size(out, 1);
        out.push(0);
        return;
    }
    let bytes = val.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    let len = 8 - start;
    write_vint_size(out, len as u64);
    out.extend_from_slice(&bytes[start..]);
}

fn write_ebml_f64_elem(out: &mut Vec<u8>, id: u32, val: f64) {
    write_ebml_id(out, id);
    write_vint_size(out, 8);
    out.extend_from_slice(&val.to_be_bytes());
}

fn write_ebml_str_elem(out: &mut Vec<u8>, id: u32, s: &str) {
    write_ebml_bytes_elem(out, id, s.as_bytes());
}

fn write_ebml_bytes_elem(out: &mut Vec<u8>, id: u32, data: &[u8]) {
    write_ebml_id(out, id);
    write_vint_size(out, data.len() as u64);
    out.extend_from_slice(data);
}

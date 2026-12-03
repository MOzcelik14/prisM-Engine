//! Raw MP3 (MPEG-1/2/2.5 Audio Layer III) container demuxer with `ID3v2` skip.

use std::marker::PhantomData;
use std::time::Duration;

use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaInfo, MediaType, Metadata, Packet,
    PacketFlags, Result, Stream, StreamId, TimeBase, Timestamp,
};
use media_io::MediaSource;

use crate::demuxer::{Demuxer, SeekMode};

const MPEG1_BITRATES: [u32; 16] = [
    0, 32_000, 40_000, 48_000, 56_000, 64_000, 80_000, 96_000, 112_000, 128_000, 160_000, 192_000,
    224_000, 256_000, 320_000, 0,
];
const MPEG2_BITRATES: [u32; 16] = [
    0, 8_000, 16_000, 24_000, 32_000, 40_000, 48_000, 56_000, 64_000, 80_000, 96_000, 112_000,
    128_000, 144_000, 160_000, 0,
];

/// Demuxer for raw `.mp3` (MPEG Audio Layer III) streams.
pub struct Mp3Demuxer<S: MediaSource> {
    info: MediaInfo,
    raw: Vec<u8>,
    frames: Vec<(u64, usize, usize)>, // (pts_samples, start_off, end_off)
    frame_idx: usize,
    stream_id: StreamId,
    time_base: TimeBase,
    _marker: PhantomData<fn() -> S>,
}

impl<S: MediaSource> Mp3Demuxer<S> {
    /// Opens an MP3 stream from `source`, skipping any `ID3v2` tag and indexing frames.
    pub fn open(mut source: S) -> Result<Self> {
        if !source.is_seekable() {
            return Err(MediaError::UnsupportedFormat(
                "MP3 demuxer requires a seekable MediaSource".to_owned(),
            ));
        }

        source.seek_to(0)?;
        let mut raw = Vec::new();
        let mut chunk = [0_u8; 8192];
        loop {
            match source.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => return Err(MediaError::from(err)),
            }
        }

        let mut pos = skip_id3v2(&raw);
        let mut frames = Vec::new();
        let mut first_sr = None;
        let mut first_ch = None;
        let mut pts_acc = 0_u64;

        while pos + 4 <= raw.len() {
            if let Some(hdr) = parse_mp3_frame_header(&raw[pos..pos + 4]) {
                let end = pos + hdr.frame_size;
                if end <= raw.len() {
                    if first_sr.is_none() {
                        first_sr = Some(hdr.sample_rate);
                        first_ch = Some(hdr.channels);
                    }
                    frames.push((pts_acc, pos, end));
                    pts_acc += u64::from(hdr.samples_per_frame);
                    pos = end;
                    continue;
                }
                break;
            }
            pos += 1;
        }

        let (Some(sample_rate), Some(channels)) = (first_sr, first_ch) else {
            return Err(MediaError::InvalidData(
                "no valid MP3 frames found".to_owned(),
            ));
        };

        let nanos = u64::try_from((u128::from(pts_acc) * 1_000_000_000) / u128::from(sample_rate))
            .unwrap_or(u64::MAX);
        let duration = Duration::from_nanos(nanos);
        let time_base = TimeBase::new(1, sample_rate)?;
        let stream_id = StreamId(1);

        let stream = Stream {
            id: stream_id,
            index: 0,
            media_type: MediaType::Audio,
            codec: CodecParameters {
                media_type: MediaType::Audio,
                codec_id: CodecId::Mp3,
                extra_data: Vec::new(),
                bit_rate: None,
                video: None,
                audio: Some(AudioParameters {
                    sample_rate,
                    channels,
                }),
            },
            time_base,
            duration: Some(i64::try_from(pts_acc).unwrap_or(i64::MAX)),
            start_time: Some(0),
            metadata: Metadata::default(),
        };

        Ok(Self {
            info: MediaInfo {
                format_name: "mp3".to_owned(),
                duration: Some(duration),
                streams: vec![stream],
                metadata: Metadata::default(),
            },
            raw,
            frames,
            frame_idx: 0,
            stream_id,
            time_base,
            _marker: PhantomData,
        })
    }
}

impl<S: MediaSource> Demuxer for Mp3Demuxer<S> {
    fn format_name(&self) -> &'static str {
        "mp3"
    }

    fn media_info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Packet> {
        let Some(&(pts, start, end)) = self.frames.get(self.frame_idx) else {
            return Err(MediaError::EndOfStream);
        };
        self.frame_idx += 1;
        let next_pts = self
            .frames
            .get(self.frame_idx)
            .map_or(pts, |&(np, _, _)| np);
        let dur = next_pts.saturating_sub(pts);

        Ok(Packet {
            stream_id: self.stream_id,
            data: self.raw[start..end].to_vec(),
            pts: Some(i64::try_from(pts).unwrap_or(i64::MAX)),
            dts: Some(i64::try_from(pts).unwrap_or(i64::MAX)),
            duration: (dur > 0).then(|| i64::try_from(dur).unwrap_or(i64::MAX)),
            time_base: self.time_base,
            flags: PacketFlags::KEYFRAME,
            pos: Some(start as u64),
        })
    }

    fn seek(&mut self, stream_id: StreamId, timestamp: Timestamp, mode: SeekMode) -> Result<()> {
        if stream_id != self.stream_id {
            return Err(MediaError::InvalidData("unknown MP3 stream id".to_owned()));
        }
        let target = u64::try_from(
            timestamp
                .rescale_to(self.time_base)
                .map_or(0, |t| t.value.max(0)),
        )
        .unwrap_or(0);

        let idx = self.frames.partition_point(|&(pts, _, _)| pts <= target);
        self.frame_idx = match mode {
            SeekMode::KeyframeBefore => idx.saturating_sub(1),
            SeekMode::KeyframeAfter => idx.min(self.frames.len()),
        };
        Ok(())
    }
}

pub(crate) struct Mp3FrameHeader {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) samples_per_frame: u32,
    pub(crate) frame_size: usize,
}

fn skip_id3v2(raw: &[u8]) -> usize {
    if raw.len() >= 10 && &raw[0..3] == b"ID3" {
        let size = (usize::from(raw[6] & 0x7F) << 21)
            | (usize::from(raw[7] & 0x7F) << 14)
            | (usize::from(raw[8] & 0x7F) << 7)
            | usize::from(raw[9] & 0x7F);
        let total = 10 + size;
        if total <= raw.len() {
            return total;
        }
    }
    0
}

pub(crate) fn parse_mp3_frame_header(hdr: &[u8]) -> Option<Mp3FrameHeader> {
    if hdr.len() < 4 || hdr[0] != 0xFF || (hdr[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version_id = (hdr[1] >> 3) & 0x03;
    let layer = (hdr[1] >> 1) & 0x03;
    if version_id == 1 || layer != 1 {
        // Require Layer III (layer == 1) and non-reserved version.
        return None;
    }
    let bitrate_idx = usize::from(hdr[2] >> 4);
    let sr_idx = usize::from((hdr[2] >> 2) & 0x03);
    let padding = u32::from((hdr[2] >> 1) & 0x01);
    let channel_mode = (hdr[3] >> 6) & 0x03;
    if sr_idx == 3 {
        return None;
    }

    let base_sr: u32 = match sr_idx {
        0 => 44_100,
        1 => 48_000,
        2 => 32_000,
        _ => return None,
    };
    let sample_rate = match version_id {
        3 => base_sr,     // MPEG-1
        2 => base_sr / 2, // MPEG-2
        0 => base_sr / 4, // MPEG-2.5
        _ => return None,
    };
    let bitrate = if version_id == 3 {
        MPEG1_BITRATES[bitrate_idx]
    } else {
        MPEG2_BITRATES[bitrate_idx]
    };
    if bitrate == 0 {
        return None;
    }

    let samples_per_frame = if version_id == 3 { 1152 } else { 576 };
    let frame_size =
        usize::try_from(((samples_per_frame / 8) * bitrate) / sample_rate + padding).unwrap_or(0);
    if frame_size < 4 {
        return None;
    }
    let channels = if channel_mode == 3 { 1 } else { 2 };

    Some(Mp3FrameHeader {
        sample_rate,
        channels,
        samples_per_frame,
        frame_size,
    })
}

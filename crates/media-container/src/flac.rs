//! Native `.flac` (`fLaC`) container demuxer.

use std::marker::PhantomData;
use std::time::Duration;

use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaInfo, MediaType, Metadata, Packet,
    PacketFlags, Result, Stream, StreamId, TimeBase, Timestamp,
};
use media_io::MediaSource;

use crate::demuxer::{Demuxer, SeekMode};

/// Demuxer for raw `.flac` (`fLaC`) audio streams.
pub struct FlacDemuxer<S: MediaSource> {
    info: MediaInfo,
    frames: Vec<(u64, usize, usize)>, // (pts_samples, start_off, end_off)
    buf: Vec<u8>,
    frame_idx: usize,
    stream_id: StreamId,
    time_base: TimeBase,
    _marker: PhantomData<fn() -> S>,
}

impl<S: MediaSource> FlacDemuxer<S> {
    /// Opens a `.flac` stream from `source`, parsing `STREAMINFO` and indexing frames.
    #[allow(clippy::too_many_lines)]
    pub fn open(mut source: S) -> Result<Self> {
        if !source.is_seekable() {
            return Err(MediaError::UnsupportedFormat(
                "FLAC demuxer requires a seekable MediaSource".to_owned(),
            ));
        }

        source.seek_to(0)?;
        let mut magic = [0_u8; 4];
        read_exact_src(&mut source, &mut magic)?;
        if &magic != b"fLaC" {
            return Err(MediaError::InvalidData(
                "missing fLaC magic bytes".to_owned(),
            ));
        }

        let mut stream_info_raw = Vec::new();
        loop {
            let mut blk_hdr = [0_u8; 4];
            read_exact_src(&mut source, &mut blk_hdr)?;
            let is_last = (blk_hdr[0] & 0x80) != 0;
            let blk_type = blk_hdr[0] & 0x7F;
            let len = (usize::from(blk_hdr[1]) << 16)
                | (usize::from(blk_hdr[2]) << 8)
                | usize::from(blk_hdr[3]);
            if len > 16 * 1024 * 1024 {
                return Err(MediaError::InvalidData(
                    "FLAC metadata block too large".to_owned(),
                ));
            }
            if blk_type == 0 && len >= 34 {
                let mut si = vec![0_u8; len];
                read_exact_src(&mut source, &mut si)?;
                stream_info_raw = si[..34].to_vec();
            } else {
                let pos = source.position()?;
                source.seek_to(pos.saturating_add(len as u64))?;
            }
            if is_last {
                break;
            }
        }

        if stream_info_raw.len() < 34 {
            return Err(MediaError::InvalidData(
                "FLAC missing STREAMINFO block".to_owned(),
            ));
        }

        let sample_rate = (u32::from(stream_info_raw[10]) << 12)
            | (u32::from(stream_info_raw[11]) << 4)
            | (u32::from(stream_info_raw[12]) >> 4);
        let channels = u16::from(((stream_info_raw[12] >> 1) & 0x07) + 1);
        let total_samples = (u64::from(stream_info_raw[13] & 0x0F) << 32)
            | (u64::from(stream_info_raw[14]) << 24)
            | (u64::from(stream_info_raw[15]) << 16)
            | (u64::from(stream_info_raw[16]) << 8)
            | u64::from(stream_info_raw[17]);

        if sample_rate == 0 || channels == 0 {
            return Err(MediaError::InvalidData(
                "invalid FLAC STREAMINFO".to_owned(),
            ));
        }

        let mut buf = Vec::new();
        let mut chunk = [0_u8; 8192];
        loop {
            match source.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => return Err(MediaError::from(err)),
            }
        }

        let frames = index_flac_frames(&buf, sample_rate);
        let duration = if total_samples > 0 {
            let nanos = u64::try_from(
                (u128::from(total_samples) * 1_000_000_000) / u128::from(sample_rate),
            )
            .unwrap_or(u64::MAX);
            Some(Duration::from_nanos(nanos))
        } else {
            None
        };
        let time_base = TimeBase::new(1, sample_rate)?;
        let stream_id = StreamId(1);

        let stream = Stream {
            id: stream_id,
            index: 0,
            media_type: MediaType::Audio,
            codec: CodecParameters {
                media_type: MediaType::Audio,
                codec_id: CodecId::Flac,
                extra_data: stream_info_raw,
                bit_rate: None,
                video: None,
                audio: Some(AudioParameters {
                    sample_rate,
                    channels,
                }),
            },
            time_base,
            duration: (total_samples > 0).then(|| i64::try_from(total_samples).unwrap_or(i64::MAX)),
            start_time: Some(0),
            metadata: Metadata::default(),
        };

        Ok(Self {
            info: MediaInfo {
                format_name: "flac".to_owned(),
                duration,
                streams: vec![stream],
                metadata: Metadata::default(),
            },
            frames,
            buf,
            frame_idx: 0,
            stream_id,
            time_base,
            _marker: PhantomData,
        })
    }
}

impl<S: MediaSource> Demuxer for FlacDemuxer<S> {
    fn format_name(&self) -> &'static str {
        "flac"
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
            data: self.buf[start..end].to_vec(),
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
            return Err(MediaError::InvalidData("unknown FLAC stream id".to_owned()));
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

fn index_flac_frames(buf: &[u8], default_sr: u32) -> Vec<(u64, usize, usize)> {
    let mut starts: Vec<(usize, u64)> = Vec::new();
    let mut i = 0_usize;
    let mut pts_acc = 0_u64;

    while i + 6 < buf.len() {
        if buf[i] == 0xFF && (buf[i + 1] & 0xFE) == 0xF8 {
            if let Some((hdr_len, block_size)) =
                parse_valid_flac_frame_header(&buf[i..], default_sr)
            {
                if starts
                    .last()
                    .is_none_or(|&(s, _)| crc16_flac(&buf[s..i]) == 0)
                {
                    starts.push((i, pts_acc));
                    pts_acc += block_size as u64;
                    i += hdr_len;
                    continue;
                }
            }
        }
        i += 1;
    }

    let mut frames = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (start, pts) = starts[idx];
        let end = starts.get(idx + 1).map_or(buf.len(), |&(s, _)| s);
        if end > start {
            frames.push((pts, start, end));
        }
    }
    let _ = default_sr;
    frames
}

fn parse_valid_flac_frame_header(slice: &[u8], _default_sr: u32) -> Option<(usize, usize)> {
    if slice.len() < 6 {
        return None;
    }
    let bs_code = slice[2] >> 4;
    let sr_code = slice[2] & 0x0F;
    let ch_assign = slice[3] >> 4;
    let sample_size_code = (slice[3] >> 1) & 0x07;
    if bs_code == 0
        || sr_code == 15
        || ch_assign > 10
        || sample_size_code == 3
        || sample_size_code == 7
        || (slice[3] & 1) != 0
    {
        return None;
    }

    let mut pos = 4_usize;
    let first = *slice.get(pos)?;
    let extra = first.leading_ones() as usize;
    if extra > 6 {
        return None;
    }
    pos += if extra == 0 { 1 } else { extra };

    let block_size = match bs_code {
        1 => 192,
        2..=5 => 576 << (bs_code - 2),
        6 => {
            let v = usize::from(*slice.get(pos)?) + 1;
            pos += 1;
            v
        }
        7 => {
            let b0 = *slice.get(pos)?;
            let b1 = *slice.get(pos + 1)?;
            pos += 2;
            usize::from(u16::from_be_bytes([b0, b1])) + 1
        }
        8..=15 => 256 << (bs_code - 8),
        _ => return None,
    };

    match sr_code {
        12 => pos += 1,
        13 | 14 => pos += 2,
        _ => {}
    }

    let expected_crc8 = *slice.get(pos)?;
    if crc8_flac(&slice[..pos]) != expected_crc8 {
        return None;
    }
    Some((pos + 1, block_size))
}

fn crc8_flac(data: &[u8]) -> u8 {
    let mut crc = 0_u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16_flac(data: &[u8]) -> u16 {
    let mut crc = 0_u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn read_exact_src<S: MediaSource>(source: &mut S, buf: &mut [u8]) -> Result<()> {
    let mut read = 0_usize;
    while read < buf.len() {
        match source.read(&mut buf[read..]) {
            Ok(0) => return Err(MediaError::UnexpectedEof),
            Ok(n) => read += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(MediaError::from(err)),
        }
    }
    Ok(())
}

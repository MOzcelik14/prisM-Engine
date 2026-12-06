//! RIFF/WAVE (`WAV`) container demuxer.

use std::io::{Seek, SeekFrom, Write};
use std::time::Duration;

use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaInfo, MediaType, Metadata, Packet,
    PacketFlags, Result, Stream, StreamId, TimeBase, Timestamp,
};
use media_io::MediaSource;

use crate::demuxer::{Demuxer, SeekMode};
use crate::muxer::Muxer;

const SAMPLES_PER_PACKET: usize = 4096;

/// Demuxer for RIFF/WAVE uncompressed PCM audio files.
pub struct WavDemuxer<S: MediaSource> {
    source: S,
    info: MediaInfo,
    data_offset: u64,
    data_size: u64,
    cursor_bytes: u64,
    block_align: u16,
    sample_rate: u32,
    stream_id: StreamId,
    time_base: TimeBase,
}

impl<S: MediaSource> WavDemuxer<S> {
    /// Opens a RIFF/WAVE stream from `source` and parses `fmt ` and `data` chunks.
    #[allow(clippy::too_many_lines)]
    pub fn open(mut source: S) -> Result<Self> {
        if !source.is_seekable() {
            return Err(MediaError::UnsupportedFormat(
                "WAV demuxer requires a seekable MediaSource".to_owned(),
            ));
        }

        source.seek_to(0)?;
        let mut riff = [0_u8; 12];
        read_exact_src(&mut source, &mut riff)?;
        if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
            return Err(MediaError::InvalidData(
                "missing RIFF/WAVE header".to_owned(),
            ));
        }

        let mut fmt_info: Option<(u16, u16, u32, u16, u16)> = None;
        let mut data_chunk: Option<(u64, u64)> = None;

        loop {
            let mut hdr = [0_u8; 8];
            if !read_chunk_header(&mut source, &mut hdr)? {
                break;
            }
            let chunk_id = &hdr[0..4];
            let chunk_size = u64::from(u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]));
            let chunk_pos = source.position()?;

            if chunk_id == b"fmt " {
                if chunk_size < 16 {
                    return Err(MediaError::InvalidData(
                        "truncated WAV fmt chunk".to_owned(),
                    ));
                }
                let read_len = usize::try_from(chunk_size.min(64)).unwrap_or(16);
                let mut buf = vec![0_u8; read_len];
                read_exact_src(&mut source, &mut buf)?;
                let mut format_tag = u16::from_le_bytes([buf[0], buf[1]]);
                let channels = u16::from_le_bytes([buf[2], buf[3]]);
                let sample_rate = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
                let block_align = u16::from_le_bytes([buf[12], buf[13]]);
                let bits_per_sample = u16::from_le_bytes([buf[14], buf[15]]);

                if format_tag == 0xFFFE && buf.len() >= 26 {
                    format_tag = u16::from_le_bytes([buf[24], buf[25]]);
                }
                fmt_info = Some((
                    format_tag,
                    channels,
                    sample_rate,
                    block_align,
                    bits_per_sample,
                ));
            } else if chunk_id == b"data" {
                data_chunk = Some((chunk_pos, chunk_size));
                break;
            }

            // Advance to next chunk (RIFF chunks are 2-byte aligned).
            let padded = chunk_size + (chunk_size & 1);
            source.seek_to(chunk_pos.saturating_add(padded))?;
        }

        let (format_tag, channels, sample_rate, block_align, bits_per_sample) =
            fmt_info.ok_or_else(|| MediaError::InvalidData("WAV missing fmt chunk".to_owned()))?;
        let (data_offset, data_size) = data_chunk
            .ok_or_else(|| MediaError::InvalidData("WAV missing data chunk".to_owned()))?;

        if channels == 0 || sample_rate == 0 || block_align == 0 {
            return Err(MediaError::InvalidData(
                "invalid WAV audio parameters".to_owned(),
            ));
        }

        let pcm_tag: u8 = match (format_tag, bits_per_sample) {
            (1, 8) => 0,  // U8
            (1, 16) => 1, // I16
            (1, 32) => 2, // I32
            (3, 32) => 3, // F32
            _ => {
                return Err(MediaError::UnsupportedFormat(format!(
                    "unsupported WAV format tag {format_tag} ({bits_per_sample}-bit)"
                )));
            }
        };

        let total_samples = data_size / u64::from(block_align);
        let nanos =
            u64::try_from((u128::from(total_samples) * 1_000_000_000) / u128::from(sample_rate))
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
                codec_id: CodecId::Pcm,
                extra_data: vec![pcm_tag],
                bit_rate: Some(u64::from(sample_rate) * u64::from(block_align) * 8),
                video: None,
                audio: Some(AudioParameters {
                    sample_rate,
                    channels,
                }),
            },
            time_base,
            duration: Some(i64::try_from(total_samples).unwrap_or(i64::MAX)),
            start_time: Some(0),
            metadata: Metadata::default(),
        };

        source.seek_to(data_offset)?;

        Ok(Self {
            source,
            info: MediaInfo {
                format_name: "wav".to_owned(),
                duration: Some(duration),
                streams: vec![stream],
                metadata: Metadata::default(),
            },
            data_offset,
            data_size,
            cursor_bytes: 0,
            block_align,
            sample_rate,
            stream_id,
            time_base,
        })
    }
}

impl<S: MediaSource> Demuxer for WavDemuxer<S> {
    fn format_name(&self) -> &'static str {
        "wav"
    }

    fn media_info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Packet> {
        let remaining = self.data_size.saturating_sub(self.cursor_bytes);
        if remaining < u64::from(self.block_align) {
            return Err(MediaError::EndOfStream);
        }

        let max_bytes = u64::from(self.block_align) * (SAMPLES_PER_PACKET as u64);
        let to_read_u64 = remaining.min(max_bytes);
        let aligned_u64 = to_read_u64 - (to_read_u64 % u64::from(self.block_align));
        let to_read = usize::try_from(aligned_u64).unwrap_or(0);
        if to_read == 0 {
            return Err(MediaError::EndOfStream);
        }

        let mut data = vec![0_u8; to_read];
        read_exact_src(&mut self.source, &mut data)?;

        let sample_pts = self.cursor_bytes / u64::from(self.block_align);
        let sample_dur = aligned_u64 / u64::from(self.block_align);
        let pos = self.data_offset + self.cursor_bytes;
        self.cursor_bytes += aligned_u64;

        Ok(Packet {
            stream_id: self.stream_id,
            data,
            pts: Some(i64::try_from(sample_pts).unwrap_or(i64::MAX)),
            dts: Some(i64::try_from(sample_pts).unwrap_or(i64::MAX)),
            duration: Some(i64::try_from(sample_dur).unwrap_or(i64::MAX)),
            time_base: self.time_base,
            flags: PacketFlags::KEYFRAME,
            pos: Some(pos),
        })
    }

    fn seek(&mut self, stream_id: StreamId, timestamp: Timestamp, _mode: SeekMode) -> Result<()> {
        if stream_id != self.stream_id {
            return Err(MediaError::InvalidData("unknown WAV stream id".to_owned()));
        }
        let target_samples = u64::try_from(
            timestamp
                .rescale_to(self.time_base)
                .map_or(0, |t| t.value.max(0)),
        )
        .unwrap_or(0);
        let max_samples = self.data_size / u64::from(self.block_align);
        let clamped_samples = target_samples.min(max_samples);
        let byte_off = clamped_samples * u64::from(self.block_align);
        self.source.seek_to(self.data_offset + byte_off)?;
        self.cursor_bytes = byte_off;
        let _ = self.sample_rate;
        Ok(())
    }
}

fn read_chunk_header<S: MediaSource>(source: &mut S, buf: &mut [u8; 8]) -> Result<bool> {
    let mut read = 0_usize;
    while read < buf.len() {
        match source.read(&mut buf[read..]) {
            Ok(0) => {
                if read == 0 {
                    return Ok(false);
                }
                return Err(MediaError::UnexpectedEof);
            }
            Ok(n) => read += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(MediaError::from(err)),
        }
    }
    Ok(true)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WavMuxerState {
    Init,
    Writing,
    Finalized,
}

/// RIFF/WAVE (`.wav`) muxer for uncompressed PCM audio streams.
pub struct WavMuxer<W> {
    writer: W,
    state: WavMuxerState,
    stream_id: Option<StreamId>,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    format_tag: u16,
    data_bytes: u64,
}

impl<W: Write + Seek + Send> WavMuxer<W> {
    /// Creates a new WAV muxer writing into `writer`.
    pub const fn new(writer: W) -> Self {
        Self {
            writer,
            state: WavMuxerState::Init,
            stream_id: None,
            sample_rate: 0,
            channels: 0,
            bits_per_sample: 16,
            format_tag: 1,
            data_bytes: 0,
        }
    }
}

impl<W: Write + Seek + Send> Muxer for WavMuxer<W> {
    fn format_name(&self) -> &'static str {
        "wav"
    }

    fn add_stream(&mut self, stream: &Stream) -> Result<StreamId> {
        if self.state != WavMuxerState::Init {
            return Err(MediaError::InvalidData(
                "cannot add WAV stream after header was written".to_owned(),
            ));
        }
        if self.stream_id.is_some() {
            return Err(MediaError::UnsupportedFormat(
                "WAV container supports only a single audio stream".to_owned(),
            ));
        }
        if stream.media_type != MediaType::Audio || stream.codec.codec_id != CodecId::Pcm {
            return Err(MediaError::UnsupportedCodec(stream.codec.codec_id.clone()));
        }
        let audio = stream.codec.audio.as_ref().ok_or_else(|| {
            MediaError::InvalidData("WAV stream missing audio parameters".to_owned())
        })?;
        let fmt_tag = stream.codec.extra_data.first().copied().unwrap_or(1);
        let (wav_tag, bits) = match fmt_tag {
            0 => (1_u16, 8_u16),
            2 => (1_u16, 32_u16),
            3 => (3_u16, 32_u16),
            4 => (1_u16, 24_u16),
            _ => (1_u16, 16_u16),
        };
        self.sample_rate = audio.sample_rate.max(1);
        self.channels = audio.channels.max(1);
        self.format_tag = wav_tag;
        self.bits_per_sample = bits;
        let sid = StreamId(1);
        self.stream_id = Some(sid);
        Ok(sid)
    }

    fn write_header(&mut self) -> Result<()> {
        if self.state != WavMuxerState::Init {
            return Err(MediaError::InvalidData(
                "WAV header already written".to_owned(),
            ));
        }
        if self.stream_id.is_none() {
            return Err(MediaError::InvalidData(
                "cannot write WAV header without an audio stream".to_owned(),
            ));
        }

        let block_align = self
            .channels
            .saturating_mul(self.bits_per_sample / 8)
            .max(1);
        let byte_rate = self.sample_rate.saturating_mul(u32::from(block_align));

        let mut hdr = [0_u8; 44];
        hdr[0..4].copy_from_slice(b"RIFF");
        hdr[4..8].copy_from_slice(&0_u32.to_le_bytes()); // patched in finalize
        hdr[8..12].copy_from_slice(b"WAVE");
        hdr[12..16].copy_from_slice(b"fmt ");
        hdr[16..20].copy_from_slice(&16_u32.to_le_bytes());
        hdr[20..22].copy_from_slice(&self.format_tag.to_le_bytes());
        hdr[22..24].copy_from_slice(&self.channels.to_le_bytes());
        hdr[24..28].copy_from_slice(&self.sample_rate.to_le_bytes());
        hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
        hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
        hdr[34..36].copy_from_slice(&self.bits_per_sample.to_le_bytes());
        hdr[36..40].copy_from_slice(b"data");
        hdr[40..44].copy_from_slice(&0_u32.to_le_bytes()); // patched in finalize

        self.writer.write_all(&hdr)?;
        self.state = WavMuxerState::Writing;
        Ok(())
    }

    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.state != WavMuxerState::Writing {
            return Err(MediaError::InvalidData(
                "WAV muxer is not in writing state".to_owned(),
            ));
        }
        if Some(packet.stream_id) != self.stream_id {
            return Err(MediaError::InvalidData(format!(
                "unknown WAV stream id {}",
                packet.stream_id.0
            )));
        }
        if packet.data.is_empty() {
            return Ok(());
        }
        self.writer.write_all(&packet.data)?;
        self.data_bytes = self
            .data_bytes
            .saturating_add(u64::try_from(packet.data.len()).unwrap_or(0));
        Ok(())
    }

    fn finalize(&mut self) -> Result<()> {
        if self.state == WavMuxerState::Finalized {
            return Ok(());
        }
        if self.state != WavMuxerState::Writing {
            return Err(MediaError::InvalidData(
                "cannot finalize WAV muxer before write_header".to_owned(),
            ));
        }

        // RIFF chunks must be word-aligned (2-byte padded if odd length).
        if self.data_bytes % 2 != 0 {
            self.writer.write_all(&[0_u8])?;
        }

        let data_u32 = u32::try_from(self.data_bytes).map_err(|_| {
            MediaError::InvalidData("WAV data chunk exceeds 4 GiB RIFF limit".to_owned())
        })?;
        let riff_size = data_u32.saturating_add(36);

        self.writer.seek(SeekFrom::Start(4))?;
        self.writer.write_all(&riff_size.to_le_bytes())?;
        self.writer.seek(SeekFrom::Start(40))?;
        self.writer.write_all(&data_u32.to_le_bytes())?;
        self.writer.flush()?;

        self.state = WavMuxerState::Finalized;
        Ok(())
    }
}

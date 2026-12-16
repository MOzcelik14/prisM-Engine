//! Ogg (`OggS`) container demuxer supporting Ogg/FLAC and Ogg/Opus streams.

use std::io::Write;
use std::marker::PhantomData;
use std::time::Duration;

use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaInfo, MediaType, Metadata, Packet,
    PacketFlags, Result, Stream, StreamId, TimeBase, Timestamp,
};
use media_io::MediaSource;

use crate::demuxer::{Demuxer, SeekMode};
use crate::muxer::Muxer;

struct OggPacketEntry {
    granule_pos: u64,
    data: Vec<u8>,
}

/// Demuxer for Ogg (`OggS`) audio streams (Ogg/FLAC and Ogg/Opus).
pub struct OggDemuxer<S: MediaSource> {
    info: MediaInfo,
    packets: Vec<OggPacketEntry>,
    pkt_idx: usize,
    stream_id: StreamId,
    time_base: TimeBase,
    _marker: PhantomData<fn() -> S>,
}

impl<S: MediaSource> OggDemuxer<S> {
    /// Opens an Ogg stream from `source`, parsing BOS identification headers and packetizing pages.
    #[allow(clippy::too_many_lines)]
    pub fn open(mut source: S) -> Result<Self> {
        if !source.is_seekable() {
            return Err(MediaError::UnsupportedFormat(
                "Ogg demuxer requires a seekable MediaSource".to_owned(),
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

        let raw_packets = extract_ogg_packets(&raw)?;
        let Some(first) = raw_packets.first() else {
            return Err(MediaError::InvalidData("empty Ogg stream".to_owned()));
        };

        let (codec_id, sample_rate, channels, extra_data, skip_header_pkts) =
            if first.data.starts_with(b"OpusHead") && first.data.len() >= 19 {
                let ch = u16::from(first.data[9]).max(1);
                (CodecId::Opus, 48_000_u32, ch, first.data.clone(), 2_usize)
            } else if first.data.starts_with(b"\x7fFLAC") && first.data.len() >= 51 {
                let si = &first.data[17..51];
                let sr =
                    (u32::from(si[10]) << 12) | (u32::from(si[11]) << 4) | (u32::from(si[12]) >> 4);
                let ch = u16::from(((si[12] >> 1) & 0x07) + 1);
                (CodecId::Flac, sr.max(1), ch, si.to_vec(), 1_usize)
            } else if first.data.starts_with(b"\x01vorbis") && first.data.len() >= 30 {
                let ch = u16::from(first.data[11]).max(1);
                let sr = u32::from_le_bytes([
                    first.data[12],
                    first.data[13],
                    first.data[14],
                    first.data[15],
                ])
                .max(1);
                let mut extra = first.data.clone();
                if let Some(setup) = raw_packets
                    .iter()
                    .find(|pkt| pkt.data.starts_with(b"\x05vorbis"))
                {
                    extra.extend_from_slice(&setup.data);
                }
                (CodecId::Vorbis, sr, ch, extra, 3_usize)
            } else {
                return Err(MediaError::UnsupportedFormat(
                    "unsupported Ogg elementary stream".to_owned(),
                ));
            };

        let mut data_packets = Vec::new();
        for (idx, pkt) in raw_packets.into_iter().enumerate() {
            if idx < skip_header_pkts {
                continue;
            }
            if codec_id == CodecId::Opus && pkt.data.starts_with(b"OpusTags") {
                continue;
            }
            if codec_id == CodecId::Flac && pkt.data.starts_with(b"fLaC") {
                continue;
            }
            data_packets.push(pkt);
        }

        let last_granule = data_packets
            .iter()
            .rev()
            .find(|p| p.granule_pos != u64::MAX)
            .map_or(0, |p| p.granule_pos);
        let duration = if last_granule > 0 {
            let nanos =
                u64::try_from((u128::from(last_granule) * 1_000_000_000) / u128::from(sample_rate))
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
                codec_id,
                extra_data,
                bit_rate: None,
                video: None,
                audio: Some(AudioParameters {
                    sample_rate,
                    channels,
                }),
            },
            time_base,
            duration: (last_granule > 0).then(|| i64::try_from(last_granule).unwrap_or(i64::MAX)),
            start_time: Some(0),
            metadata: Metadata::default(),
        };

        Ok(Self {
            info: MediaInfo {
                format_name: "ogg".to_owned(),
                duration,
                streams: vec![stream],
                metadata: Metadata::default(),
            },
            packets: data_packets,
            pkt_idx: 0,
            stream_id,
            time_base,
            _marker: PhantomData,
        })
    }
}

impl<S: MediaSource> Demuxer for OggDemuxer<S> {
    fn format_name(&self) -> &'static str {
        "ogg"
    }

    fn media_info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Packet> {
        let Some(entry) = self.packets.get(self.pkt_idx) else {
            return Err(MediaError::EndOfStream);
        };
        self.pkt_idx += 1;
        let pts = (entry.granule_pos != u64::MAX)
            .then(|| i64::try_from(entry.granule_pos).unwrap_or(i64::MAX));

        Ok(Packet {
            stream_id: self.stream_id,
            data: entry.data.clone(),
            pts,
            dts: pts,
            duration: None,
            time_base: self.time_base,
            flags: PacketFlags::KEYFRAME,
            pos: None,
        })
    }

    fn seek(&mut self, stream_id: StreamId, timestamp: Timestamp, mode: SeekMode) -> Result<()> {
        if stream_id != self.stream_id {
            return Err(MediaError::InvalidData("unknown Ogg stream id".to_owned()));
        }
        let target = u64::try_from(
            timestamp
                .rescale_to(self.time_base)
                .map_or(0, |t| t.value.max(0)),
        )
        .unwrap_or(0);

        let idx = self
            .packets
            .partition_point(|p| p.granule_pos != u64::MAX && p.granule_pos <= target);
        self.pkt_idx = match mode {
            SeekMode::KeyframeBefore => idx.saturating_sub(1),
            SeekMode::KeyframeAfter => idx.min(self.packets.len()),
        };
        Ok(())
    }
}

fn extract_ogg_packets(raw: &[u8]) -> Result<Vec<OggPacketEntry>> {
    let mut pos = 0_usize;
    let mut packets = Vec::new();
    let mut current = Vec::new();

    while pos + 27 <= raw.len() {
        if &raw[pos..pos + 4] != b"OggS" {
            return Err(MediaError::InvalidData(
                "invalid OggS page capture".to_owned(),
            ));
        }
        let granule_pos = u64::from_le_bytes([
            raw[pos + 6],
            raw[pos + 7],
            raw[pos + 8],
            raw[pos + 9],
            raw[pos + 10],
            raw[pos + 11],
            raw[pos + 12],
            raw[pos + 13],
        ]);
        let num_segments = usize::from(raw[pos + 26]);
        let seg_start = pos + 27;
        let data_start = seg_start + num_segments;
        if data_start > raw.len() {
            return Err(MediaError::UnexpectedEof);
        }

        let seg_table = &raw[seg_start..data_start];
        let mut cursor = data_start;
        for &lacing in seg_table {
            let seg_len = usize::from(lacing);
            if cursor + seg_len > raw.len() {
                return Err(MediaError::UnexpectedEof);
            }
            current.extend_from_slice(&raw[cursor..cursor + seg_len]);
            cursor += seg_len;
            if lacing < 255 {
                packets.push(OggPacketEntry {
                    granule_pos,
                    data: std::mem::take(&mut current),
                });
            }
        }
        pos = cursor;
    }

    if !current.is_empty() {
        packets.push(OggPacketEntry {
            granule_pos: u64::MAX,
            data: current,
        });
    }

    Ok(packets)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OggMuxerState {
    Init,
    Writing,
    Finalized,
}

const OGG_SERIAL: u32 = 0x7072_6973;

/// Ogg (`OggS`) muxer for Opus audio streams (RFC 3533 / RFC 7845).
pub struct OggMuxer<W> {
    writer: W,
    state: OggMuxerState,
    stream: Option<Stream>,
    page_seq: u32,
    granule_pos: u64,
    pending_packets: Vec<Vec<u8>>,
}

impl<W> OggMuxer<W> {
    /// Creates a new Ogg/Opus muxer wrapping `writer`.
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            state: OggMuxerState::Init,
            stream: None,
            page_seq: 0,
            granule_pos: 0,
            pending_packets: Vec::new(),
        }
    }

    /// Consumes the muxer and returns the underlying writer.
    pub fn into_inner(self) -> W {
        self.writer
    }
}

impl<W: Write + Send> OggMuxer<W> {
    fn write_page(&mut self, header_type: u8, granule_pos: u64, packets: &[Vec<u8>]) -> Result<()> {
        let mut lacing = Vec::new();
        let mut payload_len = 0_usize;
        for pkt in packets {
            let mut rem = pkt.len();
            while rem >= 255 {
                lacing.push(255_u8);
                rem -= 255;
            }
            lacing.push(u8::try_from(rem).unwrap_or(0));
            payload_len = payload_len
                .checked_add(pkt.len())
                .ok_or_else(|| MediaError::InvalidData("Ogg page payload overflow".to_owned()))?;
        }
        if lacing.len() > 255 {
            return Err(MediaError::InvalidData(
                "Ogg page segment count exceeds 255".to_owned(),
            ));
        }

        let mut page = Vec::with_capacity(27 + lacing.len() + payload_len);
        page.extend_from_slice(b"OggS");
        page.push(0); // stream_structure_version
        page.push(header_type);
        page.extend_from_slice(&granule_pos.to_le_bytes());
        page.extend_from_slice(&OGG_SERIAL.to_le_bytes());
        page.extend_from_slice(&self.page_seq.to_le_bytes());
        page.extend_from_slice(&0_u32.to_le_bytes()); // CRC placeholder
        page.push(u8::try_from(lacing.len()).unwrap_or(0));
        page.extend_from_slice(&lacing);
        for pkt in packets {
            page.extend_from_slice(pkt);
        }

        let crc = ogg_crc32(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        self.writer.write_all(&page)?;
        self.page_seq = self.page_seq.wrapping_add(1);
        Ok(())
    }

    fn flush_pending(&mut self, is_eos: bool) -> Result<()> {
        if self.pending_packets.is_empty() && !is_eos {
            return Ok(());
        }
        let pkts = std::mem::take(&mut self.pending_packets);
        let flags = if is_eos { 0x04 } else { 0x00 };
        self.write_page(flags, self.granule_pos, &pkts)
    }
}

impl<W: Write + Send> Muxer for OggMuxer<W> {
    fn format_name(&self) -> &'static str {
        "ogg"
    }

    fn add_stream(&mut self, stream: &Stream) -> Result<StreamId> {
        if self.state != OggMuxerState::Init {
            return Err(MediaError::InvalidData(
                "cannot add Ogg stream after write_header".to_owned(),
            ));
        }
        if self.stream.is_some() {
            return Err(MediaError::UnsupportedFormat(
                "OggMuxer supports a single audio stream".to_owned(),
            ));
        }
        if stream.media_type != MediaType::Audio {
            return Err(MediaError::UnsupportedFormat(
                "OggMuxer supports only audio streams".to_owned(),
            ));
        }
        if stream.codec.codec_id != CodecId::Opus {
            return Err(MediaError::UnsupportedCodec(stream.codec.codec_id.clone()));
        }

        let id = StreamId(1);
        let mut stored = stream.clone();
        stored.id = id;
        stored.index = 0;
        self.stream = Some(stored);
        Ok(id)
    }

    fn write_header(&mut self) -> Result<()> {
        if self.state != OggMuxerState::Init {
            return Err(MediaError::InvalidData(
                "Ogg header already written".to_owned(),
            ));
        }
        let Some(ref stream) = self.stream else {
            return Err(MediaError::InvalidData(
                "cannot write Ogg header with no stream".to_owned(),
            ));
        };

        let opus_head = if stream.codec.extra_data.starts_with(b"OpusHead")
            && stream.codec.extra_data.len() >= 19
        {
            stream.codec.extra_data.clone()
        } else {
            let channels = stream
                .codec
                .audio
                .as_ref()
                .map_or(2_u8, |a| u8::try_from(a.channels.clamp(1, 2)).unwrap_or(2));
            let mut head = Vec::with_capacity(19);
            head.extend_from_slice(b"OpusHead");
            head.push(1);
            head.push(channels);
            head.extend_from_slice(&312_u16.to_le_bytes());
            head.extend_from_slice(&48_000_u32.to_le_bytes());
            head.extend_from_slice(&0_i16.to_le_bytes());
            head.push(0);
            head
        };

        let vendor = b"prisM. Engine";
        let mut opus_tags = Vec::with_capacity(16 + vendor.len());
        opus_tags.extend_from_slice(b"OpusTags");
        opus_tags.extend_from_slice(&u32::try_from(vendor.len()).unwrap_or(0).to_le_bytes());
        opus_tags.extend_from_slice(vendor);
        opus_tags.extend_from_slice(&0_u32.to_le_bytes());

        self.write_page(0x02, 0, &[opus_head])?;
        self.write_page(0x00, 0, &[opus_tags])?;
        self.state = OggMuxerState::Writing;
        Ok(())
    }

    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.state != OggMuxerState::Writing {
            return Err(MediaError::InvalidData(
                "Ogg muxer is not in writing state".to_owned(),
            ));
        }
        if packet.stream_id != StreamId(1) {
            return Err(MediaError::StreamNotFound(packet.stream_id));
        }

        let tb_48k = TimeBase::new(1, 48_000)?;
        let dur_48k = packet
            .duration
            .and_then(|d| Timestamp::new(d.max(0), packet.time_base).rescale_to(tb_48k))
            .map_or(960_u64, |t| u64::try_from(t.value.max(0)).unwrap_or(960));
        self.granule_pos = self.granule_pos.saturating_add(dur_48k);
        self.pending_packets.push(packet.data.clone());

        // Keep each page well below the 255-segment limit (Opus packets are typically 1-3 segments).
        if self.pending_packets.len() >= 16 {
            self.flush_pending(false)?;
        }
        Ok(())
    }

    fn finalize(&mut self) -> Result<()> {
        if self.state == OggMuxerState::Finalized {
            return Ok(());
        }
        if self.state != OggMuxerState::Writing {
            return Err(MediaError::InvalidData(
                "cannot finalize Ogg muxer before write_header".to_owned(),
            ));
        }
        self.flush_pending(true)?;
        self.writer.flush()?;
        self.state = OggMuxerState::Finalized;
        Ok(())
    }
}

const fn build_ogg_crc_table() -> [u32; 256] {
    let mut table = [0_u32; 256];
    let mut i = 0_u32;
    while i < 256 {
        let mut r = i << 24;
        let mut j = 0;
        while j < 8 {
            if (r & 0x8000_0000) != 0 {
                r = (r << 1) ^ 0x04C1_1DB7;
            } else {
                r <<= 1;
            }
            j += 1;
        }
        table[i as usize] = r;
        i += 1;
    }
    table
}

const OGG_CRC_TABLE: [u32; 256] = build_ogg_crc_table();

fn ogg_crc32(data: &[u8]) -> u32 {
    let mut crc = 0_u32;
    for &b in data {
        let idx = ((crc >> 24) as u8 ^ b) as usize;
        crc = (crc << 8) ^ OGG_CRC_TABLE[idx];
    }
    crc
}

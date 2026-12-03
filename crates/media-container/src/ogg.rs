//! Ogg (`OggS`) container demuxer supporting Ogg/FLAC and Ogg/Opus streams.

use std::marker::PhantomData;
use std::time::Duration;

use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaInfo, MediaType, Metadata, Packet,
    PacketFlags, Result, Stream, StreamId, TimeBase, Timestamp,
};
use media_io::MediaSource;

use crate::demuxer::{Demuxer, SeekMode};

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

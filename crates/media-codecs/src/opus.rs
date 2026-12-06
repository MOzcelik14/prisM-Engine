//! Pure-Rust Opus audio [`Decoder`] backed by `symphonia-opus`.

use std::collections::VecDeque;

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout};
use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, PacketFlags, Result};
use symphonia_core_06::audio::{Audio, GenericAudioBufferRef};
use symphonia_core_06::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia_core_06::codecs::audio::{
    AudioCodecParameters, AudioDecoder as _, AudioDecoderOptions,
};
use symphonia_core_06::packet::PacketRef;
use symphonia_core_06::units::{Duration as SymDuration, Timestamp as SymTimestamp};
use symphonia_opus::OpusDecoder as SymphoniaOpusDecoder;

use crate::decoder::{DecodedFrame, Decoder};

/// Pure-Rust Opus decoder powered by `symphonia-opus` (RFC 6716 / RFC 7845 / RFC 8251).
pub struct OpusDecoder {
    inner: SymphoniaOpusDecoder,
    pending: VecDeque<AudioFrame>,
    flushed: bool,
}

impl OpusDecoder {
    /// Creates a new Opus decoder from container [`CodecParameters`].
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Opus {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let extra_data =
            if params.extra_data.starts_with(b"OpusHead") && params.extra_data.len() >= 19 {
                params.extra_data.clone()
            } else {
                let channels = params
                    .audio
                    .as_ref()
                    .map_or(2_u8, |a| u8::try_from(a.channels.clamp(1, 2)).unwrap_or(2));
                let mut head = Vec::with_capacity(19);
                head.extend_from_slice(b"OpusHead");
                head.push(1); // version
                head.push(channels);
                head.extend_from_slice(&0_u16.to_le_bytes()); // pre_skip
                head.extend_from_slice(&48_000_u32.to_le_bytes()); // input sample rate
                head.extend_from_slice(&0_i16.to_le_bytes()); // output gain
                head.push(0); // channel mapping family 0
                head
            };

        let mut sym_params = AudioCodecParameters::new();
        sym_params.for_codec(CODEC_ID_OPUS);
        sym_params.with_sample_rate(48_000);
        sym_params.with_extra_data(extra_data.into_boxed_slice());

        let inner = SymphoniaOpusDecoder::try_new(&sym_params, &AudioDecoderOptions::default())
            .map_err(|err| MediaError::CodecError(format!("Opus init failed: {err}")))?;

        Ok(Self {
            inner,
            pending: VecDeque::new(),
            flushed: false,
        })
    }
}

impl Decoder for OpusDecoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Opus
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        if packet.data.is_empty() {
            return Ok(());
        }

        let pkt_ref = PacketRef::new(
            0,
            SymTimestamp::from(packet.pts.unwrap_or(0)),
            SymDuration::from(u64::try_from(packet.duration.unwrap_or(0).max(0)).unwrap_or(0)),
            &packet.data,
        );

        let decoded = self
            .inner
            .decode_ref(&pkt_ref)
            .map_err(|err| MediaError::InvalidData(format!("Opus decode error: {err}")))?;

        let GenericAudioBufferRef::F32(buf) = decoded else {
            return Err(MediaError::CodecError(
                "unexpected non-f32 Opus output buffer".to_owned(),
            ));
        };

        let num_frames = buf.frames();
        let spec = buf.spec();
        let ch_count = u16::try_from(spec.channels().count()).unwrap_or(2);
        if num_frames == 0 || spec.rate() == 0 || ch_count == 0 {
            return Ok(());
        }

        let layout = match ch_count {
            1 => ChannelLayout::Mono,
            2 => ChannelLayout::Stereo,
            6 => ChannelLayout::Surround51,
            n => ChannelLayout::Custom(n),
        };

        let pkt_info = FrameInfo {
            pts: packet.pts,
            dts: packet.dts,
            duration: packet.duration,
            time_base: packet.time_base,
            is_keyframe: packet.flags.contains(PacketFlags::KEYFRAME),
        };

        let mut af = AudioFrame::allocate(
            spec.rate(),
            layout,
            SampleFormat::F32,
            SampleLayout::Planar,
            num_frames,
            pkt_info,
        )?;

        let dst_planes = af.buffer.planes_mut();
        for (ch_idx, dst) in dst_planes.iter_mut().enumerate() {
            if let Some(src) = buf.plane(ch_idx) {
                for (i, &s) in src.iter().take(num_frames).enumerate() {
                    let off = i * 4;
                    dst[off..off + 4].copy_from_slice(&s.to_le_bytes());
                }
            }
        }

        self.pending.push_back(af);
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        if let Some(frame) = self.pending.pop_front() {
            Ok(DecodedFrame::Audio(frame))
        } else if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.flushed = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.inner.reset();
        self.pending.clear();
        self.flushed = false;
    }
}

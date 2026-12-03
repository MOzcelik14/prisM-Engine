//! Native pure-Rust MP3 audio [`Decoder`] backed by `symphonia-bundle-mp3` bootstrap.

use std::collections::VecDeque;

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout};
use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, PacketFlags, Result};
use symphonia_bundle_mp3::MpaDecoder as SymphoniaMp3Decoder;
use symphonia_core::audio::SampleBuffer;
use symphonia_core::codecs::{
    CODEC_TYPE_MP3, CodecParameters as SymphoniaCodecParams, Decoder as SymphoniaDecoder,
    DecoderOptions,
};
use symphonia_core::formats::Packet as SymphoniaPacket;

use crate::decoder::{DecodedFrame, Decoder};

/// Pure-Rust MPEG-1/2/2.5 Audio Layer III decoder.
pub struct Mp3Decoder {
    inner: SymphoniaMp3Decoder,
    pending: VecDeque<AudioFrame>,
    flushed: bool,
}

impl Mp3Decoder {
    /// Creates a new [`Mp3Decoder`] from [`CodecParameters`].
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Mp3 {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let mut sp = SymphoniaCodecParams::new();
        sp.for_codec(CODEC_TYPE_MP3);
        if let Some(ref au) = params.audio {
            if au.sample_rate > 0 {
                sp.with_sample_rate(au.sample_rate);
            }
        }

        let inner = SymphoniaMp3Decoder::try_new(&sp, &DecoderOptions::default())
            .map_err(|e| MediaError::InvalidData(format!("MP3 decoder init failed: {e}")))?;

        Ok(Self {
            inner,
            pending: VecDeque::new(),
            flushed: false,
        })
    }
}

impl Decoder for Mp3Decoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Mp3
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        if packet.data.is_empty() {
            return Ok(());
        }

        let sym_pkt = SymphoniaPacket::new_from_slice(
            0,
            u64::try_from(packet.pts.unwrap_or(0).max(0)).unwrap_or(0),
            u64::try_from(packet.duration.unwrap_or(0).max(0)).unwrap_or(0),
            &packet.data,
        );

        let decoded = match self.inner.decode(&sym_pkt) {
            Ok(buf) => buf,
            Err(symphonia_core::errors::Error::DecodeError(_)) => return Ok(()),
            Err(err) => return Err(MediaError::InvalidData(format!("MP3 decode error: {err}"))),
        };

        let spec = *decoded.spec();
        let num_frames = decoded.frames();
        let ch_count = u16::try_from(spec.channels.count()).unwrap_or(2);
        if num_frames == 0 || spec.rate == 0 || ch_count == 0 {
            return Ok(());
        }

        let mut sample_buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        sample_buf.copy_interleaved_ref(decoded);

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
            spec.rate,
            layout,
            SampleFormat::F32,
            SampleLayout::Interleaved,
            num_frames,
            pkt_info,
        )?;

        let samples = sample_buf.samples();
        let dst = &mut af.buffer.planes_mut()[0];
        let needed_samples = num_frames * usize::from(ch_count);
        for (i, &s) in samples.iter().take(needed_samples).enumerate() {
            let off = i * 4;
            dst[off..off + 4].copy_from_slice(&s.to_le_bytes());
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

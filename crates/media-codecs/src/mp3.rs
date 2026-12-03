//! Native pure-Rust MP3 audio [`Decoder`] backed by `symphonia-bundle-mp3` bootstrap.

use std::collections::VecDeque;

use media_audio::AudioFrame;
use media_core::{CodecId, CodecParameters, MediaError, Packet, Result};
use symphonia_bundle_mp3::MpaDecoder as SymphoniaMp3Decoder;
use symphonia_core::codecs::{
    CODEC_TYPE_MP3, CodecParameters as SymphoniaCodecParams, Decoder as SymphoniaDecoder,
    DecoderOptions,
};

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

        let sym_pkt = crate::vorbis_alac::to_symphonia_packet(packet);

        let decoded = match self.inner.decode(&sym_pkt) {
            Ok(buf) => buf,
            Err(symphonia_core::errors::Error::DecodeError(_)) => return Ok(()),
            Err(err) => return Err(MediaError::InvalidData(format!("MP3 decode error: {err}"))),
        };

        if let Some(af) = crate::vorbis_alac::symphonia_audio_buffer_to_frame(decoded, packet)? {
            self.pending.push_back(af);
        }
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

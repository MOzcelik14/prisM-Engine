//! Native uncompressed linear/float PCM [`Decoder`].

use std::collections::VecDeque;

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout};
use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, Result};

use crate::decoder::{DecodedFrame, Decoder};

/// Uncompressed PCM decoder supporting `U8`, `I16`, `I32`, and `F32` interleaved streams.
pub struct PcmDecoder {
    sample_rate: u32,
    channel_layout: ChannelLayout,
    sample_format: SampleFormat,
    pending: VecDeque<AudioFrame>,
    flushed: bool,
}

impl PcmDecoder {
    /// Creates a `PcmDecoder` from [`CodecParameters`].
    ///
    /// Defaults to `SampleFormat::I16` unless `params.extra_data` starts with a
    /// 1-byte format tag (`0=U8, 1=I16, 2=I32, 3=F32`).
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Pcm {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }
        let audio = params.audio.as_ref().ok_or_else(|| {
            MediaError::InvalidData("PCM CodecParameters missing AudioParameters".to_owned())
        })?;
        if audio.sample_rate == 0 || audio.channels == 0 {
            return Err(MediaError::InvalidData(
                "PCM sample_rate and channels must be non-zero".to_owned(),
            ));
        }

        let channel_layout = match audio.channels {
            1 => ChannelLayout::Mono,
            2 => ChannelLayout::Stereo,
            6 => ChannelLayout::Surround51,
            n => ChannelLayout::Custom(n),
        };

        let sample_format = match params.extra_data.first().copied() {
            Some(0) => SampleFormat::U8,
            Some(2) => SampleFormat::I32,
            Some(3) => SampleFormat::F32,
            _ => SampleFormat::I16,
        };

        Ok(Self {
            sample_rate: audio.sample_rate,
            channel_layout,
            sample_format,
            pending: VecDeque::new(),
            flushed: false,
        })
    }
}

impl Decoder for PcmDecoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Pcm
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        self.flushed = false;
        let frame_stride =
            usize::from(self.channel_layout.channels()) * self.sample_format.bytes_per_sample();
        if frame_stride == 0 || packet.data.len() % frame_stride != 0 {
            return Err(MediaError::InvalidData(format!(
                "PCM packet length {} is not a multiple of frame stride {frame_stride}",
                packet.data.len()
            )));
        }
        let num_samples = packet.data.len() / frame_stride;
        let mut frame = AudioFrame::allocate(
            self.sample_rate,
            self.channel_layout,
            self.sample_format,
            SampleLayout::Interleaved,
            num_samples,
            FrameInfo {
                pts: packet.pts,
                dts: packet.dts,
                duration: packet.duration,
                time_base: packet.time_base,
                is_keyframe: true,
            },
        )?;
        if let Some(plane) = frame.buffer.planes_mut().get_mut(0) {
            plane.copy_from_slice(&packet.data);
        }
        self.pending.push_back(frame);
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(DecodedFrame::Audio(frame));
        }
        if self.flushed {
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
        self.pending.clear();
        self.flushed = false;
    }
}

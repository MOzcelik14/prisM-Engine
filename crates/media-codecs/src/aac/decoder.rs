//! Native Rust AAC-LC [`Decoder`] implementation.

use std::collections::VecDeque;

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout};
use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, Result};

use crate::aac::bitstream::{RawDataElement, parse_raw_data_block};
use crate::aac::config::AudioSpecificConfig;
use crate::aac::dsp::{
    ChannelState, FilterbankWindows, decode_channel_pair, decode_single_channel,
};
use crate::decoder::{DecodedFrame, Decoder};

/// Pure-Rust AAC-LC (`audio_object_type == 2`) audio decoder.
pub struct AacDecoder {
    config: AudioSpecificConfig,
    channel_states: Vec<ChannelState>,
    windows: FilterbankWindows,
    pending: VecDeque<AudioFrame>,
    flushed: bool,
}

impl AacDecoder {
    /// Creates an `AacDecoder` from [`CodecParameters`].
    ///
    /// Parses `AudioSpecificConfig` from `params.extra_data` when non-empty,
    /// falling back to `params.audio` metadata otherwise.
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Aac {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let config = if params.extra_data.is_empty() {
            let audio = params.audio.as_ref().ok_or_else(|| {
                MediaError::InvalidData(
                    "AAC CodecParameters missing both extra_data (esds) and AudioParameters"
                        .to_owned(),
                )
            })?;
            AudioSpecificConfig::from_audio_params(audio.sample_rate, audio.channels)?
        } else {
            AudioSpecificConfig::parse(&params.extra_data)?
        };

        let ch_count = usize::from(config.channel_configuration);
        let channel_states = (0..ch_count)
            .map(|i| {
                let offset = u32::try_from(i).unwrap_or(0);
                ChannelState::new(0x1357_9BDF_u32.wrapping_add(offset * 0x9E37_79B9))
            })
            .collect();

        Ok(Self {
            config,
            channel_states,
            windows: FilterbankWindows::new(),
            pending: VecDeque::new(),
            flushed: false,
        })
    }

    /// Returns the parsed AAC stream configuration.
    pub const fn config(&self) -> &AudioSpecificConfig {
        &self.config
    }

    fn channel_layout(&self) -> ChannelLayout {
        match self.config.channel_configuration {
            1 => ChannelLayout::Mono,
            2 => ChannelLayout::Stereo,
            6 => ChannelLayout::Surround51,
            n => ChannelLayout::Custom(u16::from(n)),
        }
    }
}

impl Decoder for AacDecoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Aac
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        self.flushed = false;
        let payload = strip_adts_header_if_present(&packet.data);
        let elements = parse_raw_data_block(payload, self.config.sampling_frequency_index)?;

        let expected_ch = usize::from(self.config.channel_configuration);
        let mut channel_pcm: Vec<[f32; 1024]> = Vec::with_capacity(expected_ch);
        let mut ch_idx = 0_usize;

        for elem in &elements {
            match elem {
                RawDataElement::Single(ics) => {
                    if ch_idx >= expected_ch {
                        return Err(MediaError::InvalidData(
                            "AAC raw_data_block exceeds configured channel count".to_owned(),
                        ));
                    }
                    let mut out = [0.0_f32; 1024];
                    decode_single_channel(
                        ics,
                        self.config.sampling_frequency_index,
                        &mut self.channel_states[ch_idx],
                        &self.windows,
                        &mut out,
                    );
                    channel_pcm.push(out);
                    ch_idx += 1;
                }
                RawDataElement::Pair {
                    ms_mask,
                    left,
                    right,
                } => {
                    if ch_idx + 1 >= expected_ch {
                        return Err(MediaError::InvalidData(
                            "AAC raw_data_block CPE exceeds configured channel count".to_owned(),
                        ));
                    }
                    let (head, tail) = self.channel_states.split_at_mut(ch_idx + 1);
                    let mut out_l = [0.0_f32; 1024];
                    let mut out_r = [0.0_f32; 1024];
                    decode_channel_pair(
                        ms_mask,
                        left,
                        right,
                        self.config.sampling_frequency_index,
                        &mut head[ch_idx],
                        &mut tail[0],
                        &self.windows,
                        &mut out_l,
                        &mut out_r,
                    );
                    channel_pcm.push(out_l);
                    channel_pcm.push(out_r);
                    ch_idx += 2;
                }
            }
        }

        if ch_idx != expected_ch {
            return Err(MediaError::InvalidData(format!(
                "AAC raw_data_block produced {ch_idx} channels, expected {expected_ch}"
            )));
        }

        // Remap 5.1 AAC element order (C, L, R, Ls, Rs, LFE) to standard L, R, C, LFE, Ls, Rs.
        let ordered: Vec<&[f32; 1024]> = if expected_ch == 6 {
            vec![
                &channel_pcm[1],
                &channel_pcm[2],
                &channel_pcm[0],
                &channel_pcm[5],
                &channel_pcm[3],
                &channel_pcm[4],
            ]
        } else {
            channel_pcm.iter().collect()
        };

        let mut frame = AudioFrame::allocate(
            self.config.sample_rate,
            self.channel_layout(),
            SampleFormat::F32,
            SampleLayout::Interleaved,
            1024,
            FrameInfo {
                pts: packet.pts,
                dts: packet.dts,
                duration: packet.duration,
                time_base: packet.time_base,
                is_keyframe: true,
            },
        )?;

        if let Some(plane) = frame.buffer.planes_mut().get_mut(0) {
            let mut dst = 0_usize;
            for i in 0..1024 {
                for ch in &ordered {
                    plane[dst..dst + 4].copy_from_slice(&ch[i].to_ne_bytes());
                    dst += 4;
                }
            }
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
        for ch in &mut self.channel_states {
            ch.reset();
        }
        self.flushed = false;
    }
}

/// Strips a 7- or 9-byte ADTS frame header if present (useful for raw ADTS packets).
fn strip_adts_header_if_present(data: &[u8]) -> &[u8] {
    if data.len() >= 7 && data[0] == 0xFF && (data[1] & 0xF0) == 0xF0 {
        let frame_len = (usize::from(data[3] & 0x03) << 11)
            | (usize::from(data[4]) << 3)
            | usize::from(data[5] >> 5);
        let hdr_len = if (data[1] & 0x01) != 0 { 7 } else { 9 };
        if data.len() == frame_len && hdr_len < data.len() {
            return &data[hdr_len..];
        }
    }
    data
}

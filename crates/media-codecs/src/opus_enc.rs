//! Pure-Rust Opus audio [`Encoder`] backed by `opus-pure`.
//!
//! Encodes incoming PCM [`AudioFrame`]s in 20 ms (`960` samples/channel at `48 kHz`)
//! Opus frames and builds RFC 7845 `OpusHead` `CodecPrivate` metadata compatible with
//! [`crate::OpusDecoder`] and [`media_container::WebmMuxer`].

use std::collections::VecDeque;

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout, convert_audio_frame};
use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, Packet, PacketFlags, Result, StreamId,
    TimeBase,
};
use opus_pure::{Application, MAX_PACKET_BYTES, OpusEncoder as PureOpusEncoder, OpusHead};

use crate::decoder::DecodedFrame;
use crate::encoder::Encoder;

/// Standard Opus internal sample rate (`48 kHz`).
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
/// 20 ms Opus frame duration in samples per channel at `48 kHz`.
pub const OPUS_FRAME_SAMPLES: usize = 960;

/// Configuration for [`OpusEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpusEncoderConfig {
    /// Sample rate in Hz (Opus native rate is `48000`).
    pub sample_rate: u32,
    /// Number of audio channels (`1` = mono, `2` = stereo).
    pub channels: u16,
    /// Target bitrate in bits per second (default `128_000`).
    pub bitrate_bps: u32,
}

impl OpusEncoderConfig {
    /// Creates a new Opus encoder configuration (`48_000` Hz recommended).
    pub const fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate,
            channels,
            bitrate_bps: 128_000,
        }
    }
}

/// Pure-Rust Opus (`prism-opus-enc`) audio encoder powered by `opus-pure`.
pub struct OpusEncoder {
    inner: PureOpusEncoder,
    channels: u16,
    input_sample_rate: u32,
    pre_skip: u16,
    fifo: Vec<f32>,
    pending: VecDeque<Packet>,
    next_pts: i64,
    time_base: TimeBase,
    flushed: bool,
}

impl OpusEncoder {
    /// Creates a new [`OpusEncoder`] from `config`.
    pub fn new(config: OpusEncoderConfig) -> Result<Self> {
        if config.channels != 1 && config.channels != 2 {
            return Err(MediaError::UnsupportedFormat(format!(
                "OpusEncoder supports 1 or 2 channels, got {}",
                config.channels
            )));
        }
        if config.sample_rate != OPUS_SAMPLE_RATE {
            return Err(MediaError::UnsupportedFormat(format!(
                "OpusEncoder requires 48000 Hz sample rate, got {}",
                config.sample_rate
            )));
        }

        let rate_i32 = i32::try_from(OPUS_SAMPLE_RATE)
            .map_err(|_| MediaError::InvalidData("sample rate overflow".to_owned()))?;
        let mut inner =
            PureOpusEncoder::new(rate_i32, usize::from(config.channels), Application::Audio)
                .map_err(|err| {
                    MediaError::CodecError(format!("Opus encoder init failed: {err}"))
                })?;
        inner.bitrate_bps =
            i32::try_from(config.bitrate_bps.clamp(6_000, 510_000)).unwrap_or(128_000);

        let head = OpusHead::for_encoder(&inner, config.sample_rate);
        let time_base = TimeBase::new(1, OPUS_SAMPLE_RATE)?;

        Ok(Self {
            inner,
            channels: config.channels,
            input_sample_rate: config.sample_rate,
            pre_skip: head.pre_skip,
            fifo: Vec::new(),
            pending: VecDeque::new(),
            next_pts: 0,
            time_base,
            flushed: false,
        })
    }

    /// Creates an [`OpusEncoder`] from container [`CodecParameters`].
    pub fn from_codec_parameters(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Opus {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }
        let ap = params.audio.as_ref().ok_or_else(|| {
            MediaError::InvalidData("Opus encoder requires AudioParameters".to_owned())
        })?;
        Self::new(OpusEncoderConfig::new(ap.sample_rate, ap.channels))
    }

    /// Builds container [`CodecParameters`] containing the 19-byte RFC 7845 `OpusHead` `CodecPrivate`.
    pub fn codec_parameters(&self) -> CodecParameters {
        let mut params = CodecParameters::new(CodecId::Opus);
        params.audio = Some(AudioParameters {
            sample_rate: OPUS_SAMPLE_RATE,
            channels: self.channels,
        });

        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1); // version
        head.push(u8::try_from(self.channels).unwrap_or(2));
        head.extend_from_slice(&self.pre_skip.to_le_bytes());
        head.extend_from_slice(&self.input_sample_rate.to_le_bytes());
        head.extend_from_slice(&0_i16.to_le_bytes()); // output gain
        head.push(0); // channel mapping family 0
        params.extra_data = head;
        params
    }

    fn encode_fifo_frames(&mut self) -> Result<()> {
        let ch = usize::from(self.channels);
        let frame_elems = OPUS_FRAME_SAMPLES.saturating_mul(ch);
        if frame_elems == 0 {
            return Ok(());
        }
        let mut pkt_buf = vec![0_u8; MAX_PACKET_BYTES];

        while self.fifo.len() >= frame_elems {
            let chunk: Vec<f32> = self.fifo.drain(..frame_elems).collect();
            let written = self
                .inner
                .encode(&chunk, OPUS_FRAME_SAMPLES, &mut pkt_buf)
                .map_err(|err| MediaError::CodecError(format!("Opus encode failed: {err}")))?;
            let pts = self.next_pts;
            let dur = i64::try_from(OPUS_FRAME_SAMPLES).unwrap_or(960);
            self.next_pts = pts.saturating_add(dur);
            self.pending.push_back(Packet {
                stream_id: StreamId(0),
                data: pkt_buf[..written].to_vec(),
                pts: Some(pts),
                dts: Some(pts),
                duration: Some(dur),
                time_base: self.time_base,
                flags: PacketFlags::KEYFRAME,
                pos: None,
            });
        }
        Ok(())
    }
}

impl Encoder for OpusEncoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Opus
    }

    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        let DecodedFrame::Audio(af) = frame else {
            return Err(MediaError::InvalidData(
                "OpusEncoder expects audio frames".to_owned(),
            ));
        };
        if af.sample_rate == 0 {
            return Err(MediaError::InvalidData(
                "audio frame sample rate must be non-zero".to_owned(),
            ));
        }

        let target_layout = if self.channels == 1 {
            ChannelLayout::Mono
        } else {
            ChannelLayout::Stereo
        };
        let converted: AudioFrame = convert_audio_frame(
            af,
            OPUS_SAMPLE_RATE,
            target_layout,
            SampleFormat::F32,
            SampleLayout::Interleaved,
        )?;
        let plane = converted.buffer.plane(0).ok_or_else(|| {
            MediaError::InvalidData("converted audio frame missing interleaved plane".to_owned())
        })?;
        for bytes in plane.chunks_exact(4) {
            let arr: [u8; 4] = bytes
                .try_into()
                .map_err(|_| MediaError::InvalidData("invalid f32 sample alignment".to_owned()))?;
            self.fifo.push(f32::from_le_bytes(arr));
        }

        self.encode_fifo_frames()
    }

    fn receive_packet(&mut self) -> Result<Packet> {
        if let Some(pkt) = self.pending.pop_front() {
            return Ok(pkt);
        }
        if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        if self.flushed {
            return Ok(());
        }
        self.flushed = true;
        let ch = usize::from(self.channels);
        let frame_elems = OPUS_FRAME_SAMPLES.saturating_mul(ch);
        if !self.fifo.is_empty() && frame_elems > 0 {
            let rem = self.fifo.len() % frame_elems;
            if rem != 0 {
                self.fifo.resize(self.fifo.len() + (frame_elems - rem), 0.0);
            }
            self.encode_fifo_frames()?;
        }
        Ok(())
    }
}

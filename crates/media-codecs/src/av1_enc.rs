//! Pure-Rust AV1 video [`Encoder`] backed by `rav1e`.
//!
//! Produces raw AV1 OBU frame packets and `av1C` `CodecPrivate` extradata
//! compatible with [`crate::Av1Decoder`], [`media_container::WebmMuxer`], and
//! standard WebM/Matroska/ISOBMFF players.

use std::collections::VecDeque;

use media_core::{
    CodecId, CodecParameters, MediaError, Packet, PacketFlags, Rational, Result, StreamId,
    TimeBase, VideoParameters,
};
use media_video::PixelFormat;
use rav1e::prelude::{
    ChromaSamplePosition, ChromaSampling, Config, Context, EncoderConfig, EncoderStatus, FrameType,
    PixelRange, Rational as Rav1eRational, SpeedSettings,
};

use crate::decoder::DecodedFrame;
use crate::encoder::Encoder;

/// Configuration for [`Av1Encoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1EncoderConfig {
    /// Target frame width in pixels (must be > 0).
    pub width: u32,
    /// Target frame height in pixels (must be > 0).
    pub height: u32,
    /// Video frame rate numerator (`fps_num / fps_den`).
    pub fps_num: u32,
    /// Video frame rate denominator (`fps_num / fps_den`).
    pub fps_den: u32,
    /// Speed preset (`0` = slowest/best quality, `10` = fastest; default `9`).
    pub speed_preset: u8,
    /// Base quantizer (`0..=255`; lower means higher quality, default `100`).
    pub quantizer: usize,
    /// Maximum frames between keyframes (`>= 1`, default `60`).
    pub keyframe_interval: u32,
}

impl Av1EncoderConfig {
    /// Creates a default AV1 encoder configuration (`speed_preset = 9`, `quantizer = 100`).
    pub const fn new(width: u32, height: u32, fps_num: u32, fps_den: u32) -> Self {
        Self {
            width,
            height,
            fps_num: if fps_num == 0 { 30 } else { fps_num },
            fps_den: if fps_den == 0 { 1 } else { fps_den },
            speed_preset: 9,
            quantizer: 100,
            keyframe_interval: 60,
        }
    }
}

/// Pure-Rust AV1 (`prism-av1-enc`) video encoder powered by `rav1e`.
pub struct Av1Encoder {
    config: Av1EncoderConfig,
    ctx: Context<u8>,
    time_base: TimeBase,
    pending: VecDeque<Packet>,
    frame_pts: VecDeque<i64>,
    next_pts: i64,
    flushed: bool,
}

impl Av1Encoder {
    /// Creates a new [`Av1Encoder`] from `config`.
    pub fn new(config: Av1EncoderConfig) -> Result<Self> {
        if config.width == 0 || config.height == 0 {
            return Err(MediaError::InvalidData(
                "AV1 encoder dimensions must be non-zero".to_owned(),
            ));
        }

        let fps_num = config.fps_num.max(1);
        let fps_den = config.fps_den.max(1);
        let time_base = TimeBase::new(fps_den, fps_num)?;

        let mut enc_cfg = EncoderConfig::with_speed_preset(config.speed_preset.min(10));
        enc_cfg.width = config.width as usize;
        enc_cfg.height = config.height as usize;
        enc_cfg.bit_depth = 8;
        enc_cfg.chroma_sampling = ChromaSampling::Cs420;
        enc_cfg.chroma_sample_position = ChromaSamplePosition::Unknown;
        enc_cfg.pixel_range = PixelRange::Limited;
        enc_cfg.time_base = Rav1eRational::new(u64::from(fps_den), u64::from(fps_num));
        enc_cfg.quantizer = config.quantizer.min(255);
        enc_cfg.min_quantizer = u8::try_from((config.quantizer / 2).min(255)).unwrap_or(50);
        enc_cfg.max_key_frame_interval = u64::from(config.keyframe_interval.max(1));
        enc_cfg.min_key_frame_interval = 0;
        enc_cfg.low_latency = true;
        enc_cfg.speed_settings = SpeedSettings::from_preset(config.speed_preset.min(10));
        enc_cfg.speed_settings.rdo_lookahead_frames = 1;

        let cfg = Config::new().with_encoder_config(enc_cfg).with_threads(0);
        let ctx = cfg
            .new_context::<u8>()
            .map_err(|err| MediaError::CodecError(format!("rav1e init failed: {err}")))?;

        Ok(Self {
            config: Av1EncoderConfig {
                fps_num,
                fps_den,
                ..config
            },
            ctx,
            time_base,
            pending: VecDeque::new(),
            frame_pts: VecDeque::new(),
            next_pts: 0,
            flushed: false,
        })
    }

    /// Creates an [`Av1Encoder`] from container [`CodecParameters`].
    pub fn from_codec_parameters(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Av1 {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }
        let vp = params.video.as_ref().ok_or_else(|| {
            MediaError::InvalidData("AV1 encoder requires VideoParameters".to_owned())
        })?;
        let (fps_num, fps_den) = vp
            .frame_rate
            .map_or((30_u32, 1_u32), |r| (r.num.max(1), r.den.max(1)));
        Self::new(Av1EncoderConfig::new(vp.width, vp.height, fps_num, fps_den))
    }

    /// Builds container [`CodecParameters`] including WebM/ISOBMFF `av1C` `CodecPrivate`.
    pub fn codec_parameters(&self) -> CodecParameters {
        let mut params = CodecParameters::new(CodecId::Av1);
        params.video = Some(VideoParameters {
            width: self.config.width,
            height: self.config.height,
            frame_rate: Rational::new(self.config.fps_num, self.config.fps_den).ok(),
        });

        let seq_hdr = self.ctx.container_sequence_header();
        let mut av1c = Vec::with_capacity(4 + seq_hdr.len());
        av1c.push(0x81); // marker=1, version=1
        av1c.push(0x00); // seq_profile=0, seq_level_idx_0=0
        av1c.push(0x0C); // seq_tier_0=0, high_bitdepth=0, twelve_bit=0, monochrome=0, chroma_subsampling_x=1, y=1, sample_pos=0
        av1c.push(0x00); // initial_presentation_delay_present=0
        av1c.extend_from_slice(&seq_hdr);
        params.extra_data = av1c;
        params
    }

    fn drain_available(&mut self) -> Result<()> {
        loop {
            match self.ctx.receive_packet() {
                Ok(pkt) => {
                    let pts = self
                        .frame_pts
                        .pop_front()
                        .unwrap_or(i64::try_from(pkt.input_frameno).unwrap_or(self.next_pts));
                    let flags = if pkt.frame_type == FrameType::KEY {
                        PacketFlags::KEYFRAME
                    } else {
                        PacketFlags::NONE
                    };
                    self.pending.push_back(Packet {
                        stream_id: StreamId(0),
                        data: pkt.data,
                        pts: Some(pts),
                        dts: Some(pts),
                        duration: Some(1),
                        time_base: self.time_base,
                        flags,
                        pos: None,
                    });
                }
                Err(EncoderStatus::Encoded) => {}
                Err(EncoderStatus::NeedMoreData | EncoderStatus::LimitReached) => return Ok(()),
                Err(err) => {
                    return Err(MediaError::CodecError(format!("rav1e encode error: {err}")));
                }
            }
        }
    }
}

impl Encoder for Av1Encoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Av1
    }

    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        let DecodedFrame::Video(vf) = frame else {
            return Err(MediaError::InvalidData(
                "Av1Encoder expects video frames".to_owned(),
            ));
        };
        if vf.format != PixelFormat::Yuv420p {
            return Err(MediaError::UnsupportedFormat(format!(
                "Av1Encoder supports Yuv420p only, got {:?}",
                vf.format
            )));
        }
        if vf.width != self.config.width || vf.height != self.config.height {
            return Err(MediaError::InvalidData(format!(
                "AV1 frame dimension mismatch: expected {}x{}, got {}x{}",
                self.config.width, self.config.height, vf.width, vf.height
            )));
        }

        let planes = vf.buffer.planes();
        if planes.len() < 3 {
            return Err(MediaError::InvalidData(
                "Yuv420p frame missing chroma planes".to_owned(),
            ));
        }

        let mut rframe = self.ctx.new_frame();
        rframe.planes[0].copy_from_raw_u8(planes[0].data(), planes[0].stride(), 1);
        rframe.planes[1].copy_from_raw_u8(planes[1].data(), planes[1].stride(), 1);
        rframe.planes[2].copy_from_raw_u8(planes[2].data(), planes[2].stride(), 1);

        let pts = vf.info.pts.unwrap_or(self.next_pts);
        self.next_pts = pts.saturating_add(1);
        self.frame_pts.push_back(pts);

        self.ctx
            .send_frame(rframe)
            .map_err(|err| MediaError::CodecError(format!("rav1e send_frame failed: {err}")))?;
        self.drain_available()
    }

    fn receive_packet(&mut self) -> Result<Packet> {
        if let Some(pkt) = self.pending.pop_front() {
            return Ok(pkt);
        }
        self.drain_available()?;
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
        if !self.flushed {
            self.flushed = true;
            self.ctx.flush();
            self.drain_available()?;
        }
        Ok(())
    }
}

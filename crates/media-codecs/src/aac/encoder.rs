//! Pure-Rust AAC-LC (`audio_object_type == 2`) [`Encoder`] implementation.
//!
//! Produces ISO/IEC 14496-3 `AudioSpecificConfig` extradata and raw data blocks
//! (`SCE` / `CPE`) compatible with [`crate::aac::AacDecoder`],
//! [`media_container::Mp4Muxer`], and standard players.

use std::collections::VecDeque;

use media_audio::{ChannelLayout, SampleFormat, SampleLayout, convert_audio_frame};
use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, Packet, PacketFlags, Result, StreamId,
    TimeBase,
};

use crate::aac::config::AudioSpecificConfig;
use crate::aac::dsp::mdct_fast;
use crate::aac::tables::{
    HCB_11, HCB_SF, SAMPLE_RATES, SWB_OFFSET_LONG_1024, generate_sine_window,
};
use crate::bitwriter::BitWriter;
use crate::decoder::DecodedFrame;
use crate::encoder::Encoder;

const AAC_FRAME_SAMPLES: usize = 1024;
const PCM_SCALE: f64 = 32_768.0;

/// Configuration for [`AacEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AacEncoderConfig {
    /// Sample rate in Hz (e.g., `48000`, `44100`).
    pub sample_rate: u32,
    /// Number of channels (`1` = Mono SCE, `2` = Stereo CPE).
    pub channels: u16,
}

impl AacEncoderConfig {
    /// Creates a new AAC-LC encoder configuration.
    pub const fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate,
            channels,
        }
    }
}

/// Pure-Rust AAC-LC (`prism-aac-enc`) audio encoder.
pub struct AacEncoder {
    config: AudioSpecificConfig,
    channel_layout: ChannelLayout,
    sine_win: Vec<f32>,
    fifo: Vec<Vec<f32>>,
    prev_samples: Vec<[f32; AAC_FRAME_SAMPLES]>,
    next_pts: i64,
    time_base: TimeBase,
    pending: VecDeque<Packet>,
    flushed: bool,
    asc_bytes: Vec<u8>,
}

impl AacEncoder {
    /// Creates a new `AacEncoder` from `cfg`.
    pub fn new(cfg: AacEncoderConfig) -> Result<Self> {
        if cfg.channels != 1 && cfg.channels != 2 {
            return Err(MediaError::UnsupportedFormat(format!(
                "AacEncoder supports 1 or 2 channels, got {}",
                cfg.channels
            )));
        }
        let config = AudioSpecificConfig::from_audio_params(cfg.sample_rate, cfg.channels)?;
        let sfi = sample_rate_index(cfg.sample_rate)?;
        let asc_bytes = build_audio_specific_config(sfi, cfg.channels);

        let ch_count = usize::from(cfg.channels);
        let channel_layout = if cfg.channels == 1 {
            ChannelLayout::Mono
        } else {
            ChannelLayout::Stereo
        };
        let time_base = TimeBase::new(1, cfg.sample_rate)?;

        Ok(Self {
            config,
            channel_layout,
            sine_win: generate_sine_window(2048),
            fifo: vec![Vec::new(); ch_count],
            prev_samples: vec![[0.0_f32; AAC_FRAME_SAMPLES]; ch_count],
            next_pts: 0,
            time_base,
            pending: VecDeque::new(),
            flushed: false,
            asc_bytes,
        })
    }

    /// Creates an `AacEncoder` from [`CodecParameters`] (`audio` metadata required).
    pub fn from_codec_parameters(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Aac {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }
        let audio = params.audio.as_ref().ok_or_else(|| {
            MediaError::InvalidData("AAC encoder requires AudioParameters".to_owned())
        })?;
        Self::new(AacEncoderConfig::new(audio.sample_rate, audio.channels))
    }

    /// Returns the 2-byte ISO/IEC 14496-3 `AudioSpecificConfig` bytes for MP4 `esds`.
    pub fn audio_specific_config(&self) -> &[u8] {
        &self.asc_bytes
    }

    /// Builds [`CodecParameters`] populated with `AudioParameters` and `AudioSpecificConfig`.
    pub fn codec_parameters(&self) -> CodecParameters {
        let mut params = CodecParameters::new(CodecId::Aac);
        params.extra_data.clone_from(&self.asc_bytes);
        params.audio = Some(AudioParameters {
            sample_rate: self.config.sample_rate,
            channels: u16::from(self.config.channel_configuration),
        });
        params
    }

    fn encode_next_chunk(&mut self) {
        let ch_count = self.fifo.len();
        let mut cur_channels = Vec::with_capacity(ch_count);
        for ch_fifo in &mut self.fifo {
            let chunk: Vec<f32> = ch_fifo.drain(..AAC_FRAME_SAMPLES).collect();
            cur_channels.push(chunk);
        }

        let mut bw = BitWriter::new();
        let sfi = self.config.sampling_frequency_index;
        if ch_count == 1 {
            // ID_SCE (0), element_instance_tag = 0
            bw.write_bits(0, 3);
            bw.write_bits(0, 4);
            encode_ics(
                &mut bw,
                &self.prev_samples[0],
                &cur_channels[0],
                &self.sine_win,
                sfi,
            );
        } else {
            // ID_CPE (1), element_instance_tag = 0, common_window = 0
            bw.write_bits(1, 3);
            bw.write_bits(0, 4);
            bw.write_bit(false);
            encode_ics(
                &mut bw,
                &self.prev_samples[0],
                &cur_channels[0],
                &self.sine_win,
                sfi,
            );
            encode_ics(
                &mut bw,
                &self.prev_samples[1],
                &cur_channels[1],
                &self.sine_win,
                sfi,
            );
        }
        // ID_END (7)
        bw.write_bits(7, 3);
        let payload = bw.into_bytes();

        for (ch, cur) in cur_channels.iter().enumerate() {
            self.prev_samples[ch].copy_from_slice(cur);
        }

        let frame_samples_i64 = i64::try_from(AAC_FRAME_SAMPLES).unwrap_or(1024);
        let mut pkt = Packet::new(StreamId(0), payload, self.time_base);
        pkt.pts = Some(self.next_pts);
        pkt.dts = Some(self.next_pts);
        pkt.duration = Some(frame_samples_i64);
        pkt.flags = PacketFlags::KEYFRAME;
        self.next_pts += frame_samples_i64;
        self.pending.push_back(pkt);
    }
}

impl Encoder for AacEncoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Aac
    }

    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        if self.flushed {
            return Err(MediaError::InvalidData(
                "AacEncoder received frame after flush".to_owned(),
            ));
        }
        let DecodedFrame::Audio(af) = frame else {
            return Err(MediaError::UnsupportedFormat(
                "AacEncoder only accepts Audio frames".to_owned(),
            ));
        };

        let converted = if af.sample_rate == self.config.sample_rate
            && af.channel_layout == self.channel_layout
            && af.sample_format == SampleFormat::F32
            && af.sample_layout == SampleLayout::Planar
        {
            None
        } else {
            Some(convert_audio_frame(
                af,
                self.config.sample_rate,
                self.channel_layout,
                SampleFormat::F32,
                SampleLayout::Planar,
            )?)
        };
        let target = converted.as_ref().unwrap_or(af);

        for ch in 0..self.fifo.len() {
            let plane = target.buffer.plane(ch).ok_or_else(|| {
                MediaError::InvalidData(format!("missing audio channel plane {ch}"))
            })?;
            for chunk in plane.chunks_exact(4) {
                let sample = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                self.fifo[ch].push(sample);
            }
        }

        while self.fifo[0].len() >= AAC_FRAME_SAMPLES {
            self.encode_next_chunk();
        }
        Ok(())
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
        if !self.flushed {
            if !self.fifo[0].is_empty() {
                for ch_buf in &mut self.fifo {
                    ch_buf.resize(AAC_FRAME_SAMPLES, 0.0_f32);
                }
                self.encode_next_chunk();
            }
            self.flushed = true;
        }
        Ok(())
    }
}

fn sample_rate_index(rate: u32) -> Result<u8> {
    SAMPLE_RATES
        .iter()
        .position(|&r| r == rate)
        .and_then(|idx| u8::try_from(idx).ok())
        .ok_or_else(|| MediaError::UnsupportedFormat(format!("unsupported AAC sample rate {rate}")))
}

fn build_audio_specific_config(sfi: u8, channels: u16) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(2, 5); // AOT = 2 (AAC-LC)
    bw.write_bits(u32::from(sfi), 4);
    bw.write_bits(u32::from(channels), 4);
    bw.write_bits(0, 3); // GASpecificConfig: frame_length=1024, depends=0, ext=0
    bw.into_bytes()
}

fn encode_ics(bw: &mut BitWriter, prev: &[f32], cur: &[f32], win: &[f32], sfi: u8) {
    let mut windowed = [0.0_f64; 2048];
    for i in 0..AAC_FRAME_SAMPLES {
        windowed[i] = f64::from(prev[i]) * f64::from(win[i]);
        windowed[AAC_FRAME_SAMPLES + i] = f64::from(cur[i]) * f64::from(win[AAC_FRAME_SAMPLES + i]);
    }
    let mut spec = [0.0_f64; AAC_FRAME_SAMPLES];
    mdct_fast(&windowed, &mut spec);

    let offsets = SWB_OFFSET_LONG_1024[usize::from(sfi.min(11))];
    let max_sfb = offsets.len() - 1;
    let max_bin = usize::from(offsets[max_sfb]).min(AAC_FRAME_SAMPLES);

    let max_abs = spec[..max_bin]
        .iter()
        .map(|v| v.abs() * PCM_SCALE)
        .fold(0.0_f64, f64::max);

    let mut global_gain = 100_u8;
    let mut q_spec = [0_i32; AAC_FRAME_SAMPLES];

    if max_abs > 1e-6 {
        // Choose global_gain so peak quantized coefficient <= 8191.
        for gain in 80_u8..=255 {
            let step = 2.0_f64.powf(0.25 * f64::from(i32::from(gain) - 100));
            let peak = ((max_abs / step).powf(0.75) + 0.4054).floor();
            if peak <= 8191.0 {
                global_gain = gain;
                break;
            }
        }
        let step = 2.0_f64.powf(0.25 * f64::from(i32::from(global_gain) - 100));
        for k in 0..max_bin {
            let val = spec[k] * PCM_SCALE;
            let mag = ((val.abs() / step).powf(0.75) + 0.4054).floor();
            #[allow(clippy::cast_possible_truncation)]
            let q = if mag > 8191.0 { 8191_i32 } else { mag as i32 };
            q_spec[k] = if val < 0.0 { -q } else { q };
        }
    }

    let is_silent = q_spec[..max_bin].iter().all(|&v| v == 0);
    let cb: u8 = if is_silent { 0 } else { 11 };

    // 1. global_gain (8 bits) + ics_info (ONLY_LONG_SEQUENCE, window_shape=0 Sine)
    bw.write_bits(u32::from(global_gain), 8);
    bw.write_bit(false); // ics_reserved_bit
    bw.write_bits(0, 2); // window_sequence = ONLY_LONG_SEQUENCE
    bw.write_bit(false); // window_shape = Sine (0)
    bw.write_bits(u32::try_from(max_sfb).unwrap_or(0), 6);
    bw.write_bit(false); // predictor_data_present

    // 2. section_data (sect_bits = 5 for long window)
    let mut rem = max_sfb;
    while rem > 0 {
        let len = rem.min(30);
        bw.write_bits(u32::from(cb), 4);
        bw.write_bits(u32::try_from(len).unwrap_or(0), 5);
        rem -= len;
    }

    // 3. scale_factor_data (delta = 0 -> index 60 in HCB_SF for every non-zero SFB)
    if cb != 0 {
        let (sf_code, sf_len) = HCB_SF[60];
        for _ in 0..max_sfb {
            bw.write_bits(sf_code, sf_len);
        }
    }

    // 4. pulse, tns, gain_control all 0
    bw.write_bit(false);
    bw.write_bit(false);
    bw.write_bit(false);

    // 5. spectral_data (Codebook 11, 2 samples per symbol)
    if cb != 0 {
        for sfb in 0..max_sfb {
            let start = usize::from(offsets[sfb]);
            let end = usize::from(offsets[sfb + 1]).min(AAC_FRAME_SAMPLES);
            for pair in (start..end).step_by(2) {
                let v0 = q_spec[pair];
                let v1 = q_spec[pair + 1];
                let m0 = v0.unsigned_abs().min(16);
                let m1 = v1.unsigned_abs().min(16);
                let sym = usize::try_from(m0 * 17 + m1).unwrap_or(0);
                let (code, len) = HCB_11[sym];
                bw.write_bits(u32::from(code), len);
                if m0 != 0 {
                    bw.write_bit(v0 < 0);
                }
                if m1 != 0 {
                    bw.write_bit(v1 < 0);
                }
                if m0 == 16 {
                    write_escape_value(bw, v0.unsigned_abs());
                }
                if m1 == 16 {
                    write_escape_value(bw, v1.unsigned_abs());
                }
            }
        }
    }
}

fn write_escape_value(bw: &mut BitWriter, mag: u32) {
    let bit_len = 32 - mag.leading_zeros();
    let n = bit_len.saturating_sub(5);
    for _ in 0..n {
        bw.write_bit(true);
    }
    bw.write_bit(false);
    let suffix_bits = u8::try_from(n + 4).unwrap_or(4);
    let mask = (1_u32 << suffix_bits) - 1;
    bw.write_bits(mag & mask, suffix_bits);
}

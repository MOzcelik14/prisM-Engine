//! Pure-Rust Vorbis and ALAC audio decoders backed by Symphonia.

use std::collections::VecDeque;

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout};
use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, PacketFlags, Result};
use symphonia_codec_alac::AlacDecoder as SymphoniaAlac;
use symphonia_codec_vorbis::VorbisDecoder as SymphoniaVorbis;
use symphonia_core::audio::{AudioBufferRef, SampleBuffer};
use symphonia_core::codecs::{CODEC_TYPE_ALAC, CODEC_TYPE_VORBIS, Decoder as _, DecoderOptions};
use symphonia_core::formats::Packet as SymphoniaPacket;

use crate::decoder::{DecodedFrame, Decoder};

/// Pure-Rust Ogg/Matroska Vorbis decoder powered by `symphonia-codec-vorbis`.
pub struct VorbisDecoder {
    inner: SymphoniaVorbis,
    pending: VecDeque<AudioFrame>,
    flushed: bool,
}

impl VorbisDecoder {
    /// Creates a new Vorbis decoder from container [`CodecParameters`].
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Vorbis {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let extra_data = normalize_vorbis_extra_data(&params.extra_data)?;
        let mut sym_params = symphonia_core::codecs::CodecParameters::new();
        sym_params.for_codec(CODEC_TYPE_VORBIS);
        sym_params.with_extra_data(extra_data.into_boxed_slice());

        if let Some(audio) = &params.audio {
            sym_params.with_sample_rate(audio.sample_rate);
        }

        let inner = SymphoniaVorbis::try_new(&sym_params, &DecoderOptions::default())
            .map_err(|err| MediaError::CodecError(format!("Vorbis init failed: {err}")))?;

        Ok(Self {
            inner,
            pending: VecDeque::new(),
            flushed: false,
        })
    }
}

impl Decoder for VorbisDecoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Vorbis
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        if packet.data.is_empty() {
            return Ok(());
        }

        let sym_pkt = to_symphonia_packet(packet);
        let decoded = match self.inner.decode(&sym_pkt) {
            Ok(buf) => buf,
            Err(symphonia_core::errors::Error::DecodeError(_)) => return Ok(()),
            Err(err) => {
                return Err(MediaError::InvalidData(format!(
                    "Vorbis decode error: {err}"
                )));
            }
        };

        if let Some(af) = symphonia_audio_buffer_to_frame(decoded, packet)? {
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

/// Pure-Rust Apple Lossless (ALAC) decoder powered by `symphonia-codec-alac`.
pub struct AlacDecoder {
    inner: SymphoniaAlac,
    pending: VecDeque<AudioFrame>,
    flushed: bool,
}

impl AlacDecoder {
    /// Creates a new ALAC decoder from container [`CodecParameters`].
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Alac {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let cookie = normalize_alac_magic_cookie(&params.extra_data)?;
        let mut sym_params = symphonia_core::codecs::CodecParameters::new();
        sym_params.for_codec(CODEC_TYPE_ALAC);
        sym_params.with_extra_data(cookie.into_boxed_slice());

        if let Some(audio) = &params.audio {
            sym_params.with_sample_rate(audio.sample_rate);
        }

        let inner = SymphoniaAlac::try_new(&sym_params, &DecoderOptions::default())
            .map_err(|err| MediaError::CodecError(format!("ALAC init failed: {err}")))?;

        Ok(Self {
            inner,
            pending: VecDeque::new(),
            flushed: false,
        })
    }
}

impl Decoder for AlacDecoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Alac
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        if packet.data.is_empty() {
            return Ok(());
        }

        let sym_pkt = to_symphonia_packet(packet);
        let decoded = self
            .inner
            .decode(&sym_pkt)
            .map_err(|err| MediaError::InvalidData(format!("ALAC decode error: {err}")))?;

        if let Some(af) = symphonia_audio_buffer_to_frame(decoded, packet)? {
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

/// Converts a [`Packet`] into a Symphonia packet slice.
pub(crate) fn to_symphonia_packet(packet: &Packet) -> SymphoniaPacket {
    SymphoniaPacket::new_from_slice(
        0,
        u64::try_from(packet.pts.unwrap_or(0).max(0)).unwrap_or(0),
        u64::try_from(packet.duration.unwrap_or(0).max(0)).unwrap_or(0),
        &packet.data,
    )
}

/// Converts a Symphonia `AudioBufferRef` into an interleaved `f32` [`AudioFrame`].
pub(crate) fn symphonia_audio_buffer_to_frame(
    decoded: AudioBufferRef<'_>,
    packet: &Packet,
) -> Result<Option<AudioFrame>> {
    let spec = *decoded.spec();
    let num_frames = decoded.frames();
    let ch_count = u16::try_from(spec.channels.count()).unwrap_or(2);
    if num_frames == 0 || spec.rate == 0 || ch_count == 0 {
        return Ok(None);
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

    Ok(Some(af))
}

fn normalize_vorbis_extra_data(extra: &[u8]) -> Result<Vec<u8>> {
    if extra.starts_with(b"\x01vorbis") {
        return Ok(extra.to_vec());
    }
    // Matroska `A_VORBIS` CodecPrivate: Xiph-laced 3 packets (`[0x02, len1, len2, pkt1, pkt2, pkt3]`).
    if extra.first() == Some(&2) {
        let mut pos = 1_usize;
        let len1 = read_xiph_len(extra, &mut pos)?;
        let len2 = read_xiph_len(extra, &mut pos)?;
        let pkt1 = extra
            .get(pos..pos + len1)
            .ok_or_else(|| MediaError::InvalidData("truncated Vorbis ident header".to_owned()))?;
        pos += len1;
        let _pkt2 = extra
            .get(pos..pos + len2)
            .ok_or_else(|| MediaError::InvalidData("truncated Vorbis comment header".to_owned()))?;
        pos += len2;
        let pkt3 = extra
            .get(pos..)
            .ok_or_else(|| MediaError::InvalidData("missing Vorbis setup header".to_owned()))?;
        let mut combined = Vec::with_capacity(pkt1.len() + pkt3.len());
        combined.extend_from_slice(pkt1);
        combined.extend_from_slice(pkt3);
        return Ok(combined);
    }
    Err(MediaError::InvalidData(
        "Vorbis extra_data must contain identification and setup headers".to_owned(),
    ))
}

fn read_xiph_len(buf: &[u8], pos: &mut usize) -> Result<usize> {
    let mut len = 0_usize;
    loop {
        let byte = *buf
            .get(*pos)
            .ok_or_else(|| MediaError::InvalidData("truncated Xiph lace length".to_owned()))?;
        *pos += 1;
        len += usize::from(byte);
        if byte < 255 {
            return Ok(len);
        }
    }
}

fn normalize_alac_magic_cookie(extra: &[u8]) -> Result<Vec<u8>> {
    if extra.len() == 24 || extra.len() == 48 {
        return Ok(extra.to_vec());
    }
    // MP4 `alac` child box prefixes the 24- or 48-byte magic cookie with a 4-byte FullBox header.
    if extra.len() == 28 || extra.len() == 52 {
        return Ok(extra[4..].to_vec());
    }
    Err(MediaError::InvalidData(format!(
        "ALAC extra_data must be 24, 28, 48, or 52 bytes, got {}",
        extra.len()
    )))
}

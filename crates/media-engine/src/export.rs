//! High-level container export session (`MP4`/`MKV` `H.264`+`AAC-LC`, `WebM` `AV1`+`Opus`, and `WAV` `PCM`) with cancellation support.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

use media_audio::AudioFrame;
use media_codecs::{
    AacEncoder, AacEncoderConfig, Av1Encoder, Av1EncoderConfig, DecodedFrame, Encoder, FlacEncoder,
    FlacEncoderConfig, H264Encoder, H264EncoderConfig, OpusEncoder, OpusEncoderConfig, PcmEncoder,
};
use media_container::{MkvMuxer, Mp4Muxer, Muxer, OggMuxer, WavMuxer, WebmMuxer};
use media_core::{
    AudioParameters, CodecId, CodecParameters, MediaError, MediaType, Metadata, Packet, Result,
    Stream, StreamId, TimeBase,
};
use media_video::VideoFrame;

use crate::cancel::CancellationToken;

/// Output container format for [`ExportSession`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportContainer {
    /// ISO BMFF (`.mp4`) container.
    #[default]
    Mp4,
    /// Matroska (`.mkv`) container.
    Mkv,
    /// `WebM` (`.webm`) container (`AV1` video + `Opus` audio).
    Webm,
}

enum SessionMuxer<W> {
    Mp4(Mp4Muxer<W>),
    Mkv(MkvMuxer<W>),
    Webm(WebmMuxer<W>),
}

impl<W: Write + Seek + Send> Muxer for SessionMuxer<W> {
    fn format_name(&self) -> &str {
        match self {
            Self::Mp4(m) => m.format_name(),
            Self::Mkv(m) => m.format_name(),
            Self::Webm(m) => m.format_name(),
        }
    }

    fn add_stream(&mut self, stream: &Stream) -> Result<StreamId> {
        match self {
            Self::Mp4(m) => m.add_stream(stream),
            Self::Mkv(m) => m.add_stream(stream),
            Self::Webm(m) => m.add_stream(stream),
        }
    }

    fn write_header(&mut self) -> Result<()> {
        match self {
            Self::Mp4(m) => m.write_header(),
            Self::Mkv(m) => m.write_header(),
            Self::Webm(m) => m.write_header(),
        }
    }

    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        match self {
            Self::Mp4(m) => m.write_packet(packet),
            Self::Mkv(m) => m.write_packet(packet),
            Self::Webm(m) => m.write_packet(packet),
        }
    }

    fn finalize(&mut self) -> Result<()> {
        match self {
            Self::Mp4(m) => m.finalize(),
            Self::Mkv(m) => m.finalize(),
            Self::Webm(m) => m.finalize(),
        }
    }
}

enum SessionVideoEncoder {
    H264(Box<H264Encoder>),
    #[cfg(all(feature = "vaapi", target_os = "linux"))]
    VaApiH264(Box<media_codecs::VaApiH264Encoder>),
    Av1(Box<Av1Encoder>),
}

impl Encoder for SessionVideoEncoder {
    fn codec_id(&self) -> CodecId {
        match self {
            Self::H264(e) => e.codec_id(),
            #[cfg(all(feature = "vaapi", target_os = "linux"))]
            Self::VaApiH264(e) => e.codec_id(),
            Self::Av1(e) => e.codec_id(),
        }
    }

    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        match self {
            Self::H264(e) => e.send_frame(frame),
            #[cfg(all(feature = "vaapi", target_os = "linux"))]
            Self::VaApiH264(e) => e.send_frame(frame),
            Self::Av1(e) => e.send_frame(frame),
        }
    }

    fn receive_packet(&mut self) -> Result<Packet> {
        match self {
            Self::H264(e) => e.receive_packet(),
            #[cfg(all(feature = "vaapi", target_os = "linux"))]
            Self::VaApiH264(e) => e.receive_packet(),
            Self::Av1(e) => e.receive_packet(),
        }
    }

    fn flush(&mut self) -> Result<()> {
        match self {
            Self::H264(e) => e.flush(),
            #[cfg(all(feature = "vaapi", target_os = "linux"))]
            Self::VaApiH264(e) => e.flush(),
            Self::Av1(e) => e.flush(),
        }
    }
}

enum SessionAudioEncoder {
    Aac(AacEncoder),
    Opus(Box<OpusEncoder>),
}

impl Encoder for SessionAudioEncoder {
    fn codec_id(&self) -> CodecId {
        match self {
            Self::Aac(e) => e.codec_id(),
            Self::Opus(e) => e.codec_id(),
        }
    }

    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        match self {
            Self::Aac(e) => e.send_frame(frame),
            Self::Opus(e) => e.send_frame(frame),
        }
    }

    fn receive_packet(&mut self) -> Result<Packet> {
        match self {
            Self::Aac(e) => e.receive_packet(),
            Self::Opus(e) => e.receive_packet(),
        }
    }

    fn flush(&mut self) -> Result<()> {
        match self {
            Self::Aac(e) => e.flush(),
            Self::Opus(e) => e.flush(),
        }
    }
}

/// Configuration for [`ExportSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportConfig {
    /// Target container format (defaults to [`ExportContainer::Mp4`]).
    pub container: ExportContainer,
    /// Video stream configuration.
    pub video: H264EncoderConfig,
    /// Video frame rate numerator (`fps_num / fps_den`).
    pub fps_num: u32,
    /// Video frame rate denominator (`fps_num / fps_den`).
    pub fps_den: u32,
    /// Optional AAC-LC audio stream configuration.
    pub audio: Option<AacEncoderConfig>,
    /// Stream-level metadata preserved on exported tracks.
    pub metadata: Metadata,
    /// Places MP4 `moov` before `mdat` for instant web/streaming playback (default `true`).
    pub faststart: bool,
    /// Prefers hardware-accelerated video encoding (e.g. Linux VA-API) when available (default `false`).
    pub prefer_hardware: bool,
}

impl ExportConfig {
    /// Creates a video+audio export configuration with default H.264 Baseline settings.
    pub fn new(width: u32, height: u32, fps_num: u32, fps_den: u32) -> Self {
        Self {
            container: ExportContainer::Mp4,
            video: H264EncoderConfig::new(width, height),
            fps_num: fps_num.max(1),
            fps_den: fps_den.max(1),
            audio: Some(AacEncoderConfig::new(48_000, 2)),
            metadata: Metadata::default(),
            faststart: true,
            prefer_hardware: false,
        }
    }

    /// Sets whether MP4 exports use fast-start (`moov`-before-`mdat`) layout.
    #[must_use]
    pub const fn with_faststart(mut self, faststart: bool) -> Self {
        self.faststart = faststart;
        self
    }

    /// Sets whether hardware-accelerated video encoding is preferred when available.
    #[must_use]
    pub const fn with_prefer_hardware(mut self, prefer_hardware: bool) -> Self {
        self.prefer_hardware = prefer_hardware;
        self
    }

    /// Creates a `WebM` (AV1 + Opus) video+audio export configuration.
    pub fn new_webm(width: u32, height: u32, fps_num: u32, fps_den: u32) -> Self {
        Self {
            container: ExportContainer::Webm,
            ..Self::new(width, height, fps_num, fps_den)
        }
    }
}

/// Summary statistics returned by [`ExportSession::finish`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportStats {
    /// Number of encoded video packets written.
    pub video_packets: u64,
    /// Number of encoded audio packets written.
    pub audio_packets: u64,
}

/// High-level container export pipeline encoding raw [`VideoFrame`] and [`AudioFrame`] streams
/// using native `H264Encoder` + `AacEncoder` (`Mp4`/`Mkv`) or `Av1Encoder` + `OpusEncoder` (`Webm`).
pub struct ExportSession<W: Write + Seek + Send> {
    muxer: SessionMuxer<W>,
    video_encoder: SessionVideoEncoder,
    video_stream_id: StreamId,
    audio_encoder: Option<SessionAudioEncoder>,
    audio_stream_id: StreamId,
    stats: ExportStats,
}

impl ExportSession<BufWriter<File>> {
    /// Opens an [`ExportSession`] writing to `path`.
    pub fn create(path: impl AsRef<Path>, config: ExportConfig) -> Result<Self> {
        let file = File::create(path)?;
        Self::new(BufWriter::new(file), config)
    }
}

impl<W: Write + Seek + Send> ExportSession<W> {
    /// Creates a new [`ExportSession`] writing container output to `writer`.
    #[allow(clippy::too_many_lines)]
    pub fn new(writer: W, config: ExportConfig) -> Result<Self> {
        let fps_num = config.fps_num.max(1);
        let fps_den = config.fps_den.max(1);

        let (video_encoder, video_params, audio_encoder, mut muxer) = match config.container {
            ExportContainer::Mp4 | ExportContainer::Mkv => {
                #[cfg(all(feature = "vaapi", target_os = "linux"))]
                let hw_enc = if config.prefer_hardware {
                    let hw_cfg = media_codecs::VaApiH264EncoderConfig {
                        width: config.video.width,
                        height: config.video.height,
                        qp: config.video.qp,
                        keyframe_interval: config.video.keyframe_interval,
                        fps_num,
                        fps_den,
                    };
                    media_codecs::VaApiH264Encoder::new(hw_cfg).ok()
                } else {
                    None
                };

                #[cfg(all(feature = "vaapi", target_os = "linux"))]
                let (v_enc_enum, v_params) = if let Some(hw) = hw_enc {
                    let vp = hw.codec_parameters();
                    (SessionVideoEncoder::VaApiH264(Box::new(hw)), vp)
                } else {
                    let v_enc = H264Encoder::new(config.video)?;
                    let vp = v_enc.codec_parameters(fps_num, fps_den);
                    (SessionVideoEncoder::H264(Box::new(v_enc)), vp)
                };

                #[cfg(not(all(feature = "vaapi", target_os = "linux")))]
                let (v_enc_enum, v_params) = {
                    let v_enc = H264Encoder::new(config.video)?;
                    let vp = v_enc.codec_parameters(fps_num, fps_den);
                    (SessionVideoEncoder::H264(Box::new(v_enc)), vp)
                };

                let a_enc = config
                    .audio
                    .map(AacEncoder::new)
                    .transpose()?
                    .map(SessionAudioEncoder::Aac);
                let mux = match config.container {
                    ExportContainer::Mp4 => {
                        SessionMuxer::Mp4(Mp4Muxer::new(writer).with_faststart(config.faststart))
                    }
                    ExportContainer::Mkv => SessionMuxer::Mkv(MkvMuxer::new(writer)),
                    ExportContainer::Webm => unreachable!(),
                };
                (v_enc_enum, v_params, a_enc, mux)
            }
            ExportContainer::Webm => {
                let mut av1_cfg = Av1EncoderConfig::new(
                    config.video.width,
                    config.video.height,
                    fps_num,
                    fps_den,
                );
                av1_cfg.keyframe_interval = config.video.keyframe_interval.max(1);
                let v_enc = Av1Encoder::new(av1_cfg)?;
                let v_params = v_enc.codec_parameters();
                let a_enc = config
                    .audio
                    .map(|a| OpusEncoder::new(OpusEncoderConfig::new(48_000, a.channels)))
                    .transpose()?
                    .map(|enc| SessionAudioEncoder::Opus(Box::new(enc)));
                (
                    SessionVideoEncoder::Av1(Box::new(v_enc)),
                    v_params,
                    a_enc,
                    SessionMuxer::Webm(WebmMuxer::new(writer)),
                )
            }
        };

        let video_tb = TimeBase::new(fps_den, fps_num)?;
        let video_stream_id = StreamId(1);
        let video_stream = Stream {
            id: video_stream_id,
            index: 0,
            media_type: MediaType::Video,
            codec: video_params,
            time_base: video_tb,
            duration: None,
            start_time: Some(0),
            metadata: config.metadata.clone(),
        };

        let audio_stream_id = StreamId(2);
        muxer.add_stream(&video_stream)?;

        if let Some(ref a_enc) = audio_encoder {
            let a_params = match a_enc {
                SessionAudioEncoder::Aac(enc) => enc.codec_parameters(),
                SessionAudioEncoder::Opus(enc) => enc.codec_parameters(),
            };
            let sample_rate = a_params
                .audio
                .as_ref()
                .map_or(48_000, |a| a.sample_rate.max(1));
            let audio_stream = Stream {
                id: audio_stream_id,
                index: 1,
                media_type: MediaType::Audio,
                codec: a_params,
                time_base: TimeBase::new(1, sample_rate)?,
                duration: None,
                start_time: Some(0),
                metadata: config.metadata,
            };
            muxer.add_stream(&audio_stream)?;
        }

        muxer.write_header()?;

        Ok(Self {
            muxer,
            video_encoder,
            video_stream_id,
            audio_encoder,
            audio_stream_id,
            stats: ExportStats::default(),
        })
    }

    /// Encodes and muxes a single video frame, aborting immediately if `cancel` is triggered.
    pub fn push_video(
        &mut self,
        frame: &VideoFrame,
        cancel: Option<&CancellationToken>,
    ) -> Result<()> {
        check_cancelled(cancel)?;
        self.video_encoder
            .send_frame(&DecodedFrame::Video(frame.clone()))?;
        self.drain_video(cancel)
    }

    /// Encodes and muxes an audio frame, aborting immediately if `cancel` is triggered.
    pub fn push_audio(
        &mut self,
        frame: &AudioFrame,
        cancel: Option<&CancellationToken>,
    ) -> Result<()> {
        check_cancelled(cancel)?;
        let Some(ref mut a_enc) = self.audio_encoder else {
            return Err(MediaError::UnsupportedFormat(
                "ExportSession configured without an audio stream".to_owned(),
            ));
        };
        a_enc.send_frame(&DecodedFrame::Audio(frame.clone()))?;
        self.drain_audio(cancel)
    }

    /// Flushes remaining buffered frames and finalizes the MP4 container.
    pub fn finish(mut self, cancel: Option<&CancellationToken>) -> Result<ExportStats> {
        check_cancelled(cancel)?;
        self.video_encoder.flush()?;
        self.drain_video(cancel)?;

        if let Some(ref mut a_enc) = self.audio_encoder {
            a_enc.flush()?;
        }
        self.drain_audio(cancel)?;

        self.muxer.finalize()?;
        Ok(self.stats)
    }

    fn drain_video(&mut self, cancel: Option<&CancellationToken>) -> Result<()> {
        loop {
            check_cancelled(cancel)?;
            match self.video_encoder.receive_packet() {
                Ok(mut pkt) => {
                    pkt.stream_id = self.video_stream_id;
                    self.muxer.write_packet(&pkt)?;
                    self.stats.video_packets += 1;
                }
                Err(MediaError::NeedMoreData | MediaError::EndOfStream) => return Ok(()),
                Err(err) => return Err(err),
            }
        }
    }

    fn drain_audio(&mut self, cancel: Option<&CancellationToken>) -> Result<()> {
        let Some(ref mut a_enc) = self.audio_encoder else {
            return Ok(());
        };
        loop {
            check_cancelled(cancel)?;
            match a_enc.receive_packet() {
                Ok(mut pkt) => {
                    pkt.stream_id = self.audio_stream_id;
                    self.muxer.write_packet(&pkt)?;
                    self.stats.audio_packets += 1;
                }
                Err(MediaError::NeedMoreData | MediaError::EndOfStream) => return Ok(()),
                Err(err) => return Err(err),
            }
        }
    }
}

fn check_cancelled(cancel: Option<&CancellationToken>) -> Result<()> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(MediaError::Cancelled);
    }
    Ok(())
}

/// High-level audio-only RIFF/WAVE (`.wav`) export session encoding [`AudioFrame`]s as PCM.
pub struct WavExportSession<W: Write + Seek + Send> {
    muxer: WavMuxer<W>,
    encoder: PcmEncoder,
    stream_id: StreamId,
    packets: u64,
}

impl WavExportSession<BufWriter<File>> {
    /// Opens a [`WavExportSession`] writing S16LE PCM WAV output to `path`.
    pub fn create(path: impl AsRef<Path>, sample_rate: u32, channels: u16) -> Result<Self> {
        let file = File::create(path)?;
        Self::new(BufWriter::new(file), sample_rate, channels)
    }
}

impl<W: Write + Seek + Send> WavExportSession<W> {
    /// Creates a new [`WavExportSession`] writing S16LE PCM WAV output to `writer`.
    pub fn new(writer: W, sample_rate: u32, channels: u16) -> Result<Self> {
        let mut params = CodecParameters::new(CodecId::Pcm);
        params.audio = Some(AudioParameters {
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
        });
        params.extra_data = vec![1]; // S16LE
        let encoder = PcmEncoder::new(&params)?;
        let stream = Stream {
            id: StreamId(1),
            index: 0,
            media_type: MediaType::Audio,
            codec: params,
            time_base: TimeBase::new(1, sample_rate.max(1))?,
            duration: None,
            start_time: Some(0),
            metadata: Metadata::default(),
        };
        let mut muxer = WavMuxer::new(writer);
        let stream_id = muxer.add_stream(&stream)?;
        muxer.write_header()?;
        Ok(Self {
            muxer,
            encoder,
            stream_id,
            packets: 0,
        })
    }

    /// Encodes and writes an [`AudioFrame`] into the WAV stream.
    pub fn push_audio(
        &mut self,
        frame: &AudioFrame,
        cancel: Option<&CancellationToken>,
    ) -> Result<()> {
        check_cancelled(cancel)?;
        self.encoder
            .send_frame(&DecodedFrame::Audio(frame.clone()))?;
        loop {
            check_cancelled(cancel)?;
            match self.encoder.receive_packet() {
                Ok(mut pkt) => {
                    pkt.stream_id = self.stream_id;
                    self.muxer.write_packet(&pkt)?;
                    self.packets += 1;
                }
                Err(MediaError::NeedMoreData | MediaError::EndOfStream) => return Ok(()),
                Err(err) => return Err(err),
            }
        }
    }

    /// Flushes remaining audio and finalizes RIFF/WAVE headers, returning packet count.
    pub fn finish(mut self, cancel: Option<&CancellationToken>) -> Result<u64> {
        check_cancelled(cancel)?;
        self.encoder.flush()?;
        loop {
            check_cancelled(cancel)?;
            match self.encoder.receive_packet() {
                Ok(mut pkt) => {
                    pkt.stream_id = self.stream_id;
                    self.muxer.write_packet(&pkt)?;
                    self.packets += 1;
                }
                Err(MediaError::NeedMoreData | MediaError::EndOfStream) => break,
                Err(err) => return Err(err),
            }
        }
        self.muxer.finalize()?;
        Ok(self.packets)
    }
}

/// High-level audio-only Ogg/Opus (`.opus` / `.ogg`) export session encoding [`AudioFrame`]s as Opus.
pub struct OggOpusExportSession<W: Write + Send> {
    muxer: OggMuxer<W>,
    encoder: OpusEncoder,
    stream_id: StreamId,
    packets: u64,
}

impl OggOpusExportSession<BufWriter<File>> {
    /// Opens an [`OggOpusExportSession`] writing Ogg/Opus output to `path`.
    pub fn create(path: impl AsRef<Path>, channels: u16, bitrate_bps: u32) -> Result<Self> {
        let file = File::create(path)?;
        Self::new(BufWriter::new(file), channels, bitrate_bps)
    }
}

impl<W: Write + Send> OggOpusExportSession<W> {
    /// Creates a new [`OggOpusExportSession`] writing Ogg/Opus output to `writer`.
    pub fn new(writer: W, channels: u16, bitrate_bps: u32) -> Result<Self> {
        let mut cfg = OpusEncoderConfig::new(48_000, channels);
        cfg.bitrate_bps = bitrate_bps;
        let encoder = OpusEncoder::new(cfg)?;
        let params = encoder.codec_parameters();
        let stream = Stream {
            id: StreamId(1),
            index: 0,
            media_type: MediaType::Audio,
            codec: params,
            time_base: TimeBase::new(1, 48_000)?,
            duration: None,
            start_time: Some(0),
            metadata: Metadata::default(),
        };
        let mut muxer = OggMuxer::new(writer);
        let stream_id = muxer.add_stream(&stream)?;
        muxer.write_header()?;
        Ok(Self {
            muxer,
            encoder,
            stream_id,
            packets: 0,
        })
    }

    /// Encodes and writes an [`AudioFrame`] into the Ogg/Opus stream.
    pub fn push_audio(
        &mut self,
        frame: &AudioFrame,
        cancel: Option<&CancellationToken>,
    ) -> Result<()> {
        check_cancelled(cancel)?;
        self.encoder
            .send_frame(&DecodedFrame::Audio(frame.clone()))?;
        loop {
            check_cancelled(cancel)?;
            match self.encoder.receive_packet() {
                Ok(mut pkt) => {
                    pkt.stream_id = self.stream_id;
                    self.muxer.write_packet(&pkt)?;
                    self.packets += 1;
                }
                Err(MediaError::NeedMoreData | MediaError::EndOfStream) => return Ok(()),
                Err(err) => return Err(err),
            }
        }
    }

    /// Flushes remaining audio and finalizes the Ogg/Opus stream, returning packet count.
    pub fn finish(mut self, cancel: Option<&CancellationToken>) -> Result<u64> {
        check_cancelled(cancel)?;
        self.encoder.flush()?;
        loop {
            check_cancelled(cancel)?;
            match self.encoder.receive_packet() {
                Ok(mut pkt) => {
                    pkt.stream_id = self.stream_id;
                    self.muxer.write_packet(&pkt)?;
                    self.packets += 1;
                }
                Err(MediaError::NeedMoreData | MediaError::EndOfStream) => break,
                Err(err) => return Err(err),
            }
        }
        self.muxer.finalize()?;
        Ok(self.packets)
    }
}

/// High-level lossless `.flac` audio export session encoding [`AudioFrame`]s via [`FlacEncoder`].
pub struct FlacExportSession<W: Write + Seek + Send> {
    writer: W,
    encoder: FlacEncoder,
    packets: u64,
}

impl FlacExportSession<BufWriter<File>> {
    /// Opens a [`FlacExportSession`] writing native `.flac` output to `path`.
    pub fn create(path: impl AsRef<Path>, sample_rate: u32, channels: u16) -> Result<Self> {
        let file = File::create(path)?;
        Self::new(BufWriter::new(file), sample_rate, channels)
    }
}

impl<W: Write + Seek + Send> FlacExportSession<W> {
    /// Creates a new [`FlacExportSession`] writing native `.flac` output to `writer`.
    pub fn new(mut writer: W, sample_rate: u32, channels: u16) -> Result<Self> {
        let encoder = FlacEncoder::new(FlacEncoderConfig::new(sample_rate, channels))?;
        let header = encoder.stream_header();
        writer.write_all(&header)?;
        Ok(Self {
            writer,
            encoder,
            packets: 0,
        })
    }

    /// Encodes and writes an [`AudioFrame`] into the `.flac` stream.
    pub fn push_audio(
        &mut self,
        frame: &AudioFrame,
        cancel: Option<&CancellationToken>,
    ) -> Result<()> {
        check_cancelled(cancel)?;
        self.encoder
            .send_frame(&DecodedFrame::Audio(frame.clone()))?;
        self.drain_packets(cancel)
    }

    /// Flushes remaining audio, updates `STREAMINFO` in-place, and returns encoded frame count.
    pub fn finish(mut self, cancel: Option<&CancellationToken>) -> Result<u64> {
        check_cancelled(cancel)?;
        self.encoder.flush()?;
        self.drain_packets(cancel)?;
        let streaminfo = self.encoder.streaminfo_block();
        self.writer.seek(SeekFrom::Start(8))?;
        self.writer.write_all(&streaminfo)?;
        self.writer.flush()?;
        Ok(self.packets)
    }

    fn drain_packets(&mut self, cancel: Option<&CancellationToken>) -> Result<()> {
        loop {
            check_cancelled(cancel)?;
            match self.encoder.receive_packet() {
                Ok(pkt) => {
                    self.writer.write_all(&pkt.data)?;
                    self.packets += 1;
                }
                Err(MediaError::NeedMoreData | MediaError::EndOfStream) => return Ok(()),
                Err(err) => return Err(err),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use media_audio::{ChannelLayout, SampleFormat, SampleLayout};
    use media_core::FrameInfo;
    use media_io::MemorySource;

    use super::*;
    use crate::session::MediaSession;

    #[test]
    fn flac_export_session_roundtrips_through_media_session() {
        let mut cursor = Cursor::new(Vec::new());
        let mut exp = FlacExportSession::new(&mut cursor, 48_000, 2).expect("flac session");
        let tb = TimeBase::new(1, 48_000).expect("tb");
        let mut af = AudioFrame::allocate(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::I16,
            SampleLayout::Interleaved,
            2048,
            FrameInfo::new(tb),
        )
        .expect("af");
        if let Some(p) = af.buffer.planes_mut().get_mut(0) {
            for (i, chunk) in p.chunks_exact_mut(4).enumerate() {
                #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                let s = ((i * 37) as i16).to_ne_bytes();
                chunk[0..2].copy_from_slice(&s);
                chunk[2..4].copy_from_slice(&s);
            }
        }
        exp.push_audio(&af, None).expect("push");
        let count = exp.finish(None).expect("finish");
        assert!(count >= 1);

        let bytes = cursor.into_inner();
        assert!(bytes.starts_with(b"fLaC"));
        let mut session =
            MediaSession::open_auto_builtin(MemorySource::from_vec(bytes)).expect("reopen flac");
        let mut decoded = Vec::new();
        while let Ok((_, DecodedFrame::Audio(out))) = session.next_frame() {
            decoded.extend_from_slice(out.buffer.plane(0).expect("p"));
        }
        assert_eq!(decoded, af.buffer.plane(0).expect("orig"));
    }
}

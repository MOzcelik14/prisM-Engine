//! High-level MP4 export session (`H.264` + `AAC-LC`) with cancellation support.

use std::fs::File;
use std::io::{BufWriter, Seek, Write};
use std::path::Path;

use media_audio::AudioFrame;
use media_codecs::{
    AacEncoder, AacEncoderConfig, DecodedFrame, Encoder, H264Encoder, H264EncoderConfig, PcmEncoder,
};
use media_container::{MkvMuxer, Mp4Muxer, Muxer, WavMuxer};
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
}

enum SessionMuxer<W> {
    Mp4(Mp4Muxer<W>),
    Mkv(MkvMuxer<W>),
}

impl<W: Write + Seek + Send> Muxer for SessionMuxer<W> {
    fn format_name(&self) -> &str {
        match self {
            Self::Mp4(m) => m.format_name(),
            Self::Mkv(m) => m.format_name(),
        }
    }

    fn add_stream(&mut self, stream: &Stream) -> Result<StreamId> {
        match self {
            Self::Mp4(m) => m.add_stream(stream),
            Self::Mkv(m) => m.add_stream(stream),
        }
    }

    fn write_header(&mut self) -> Result<()> {
        match self {
            Self::Mp4(m) => m.write_header(),
            Self::Mkv(m) => m.write_header(),
        }
    }

    fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        match self {
            Self::Mp4(m) => m.write_packet(packet),
            Self::Mkv(m) => m.write_packet(packet),
        }
    }

    fn finalize(&mut self) -> Result<()> {
        match self {
            Self::Mp4(m) => m.finalize(),
            Self::Mkv(m) => m.finalize(),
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

/// High-level MP4 export pipeline encoding raw [`VideoFrame`] and [`AudioFrame`] streams
/// into an ISO BMFF container using native `H264Encoder` and `AacEncoder`.
pub struct ExportSession<W: Write + Seek + Send> {
    muxer: SessionMuxer<W>,
    video_encoder: H264Encoder,
    video_stream_id: StreamId,
    audio_encoder: Option<AacEncoder>,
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
    /// Creates a new [`ExportSession`] writing MP4 output to `writer`.
    pub fn new(writer: W, config: ExportConfig) -> Result<Self> {
        let video_encoder = H264Encoder::new(config.video)?;
        let video_params = video_encoder.codec_parameters(config.fps_num, config.fps_den);
        let video_tb = TimeBase::new(config.fps_den.max(1), config.fps_num.max(1))?;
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

        let audio_encoder = config.audio.map(AacEncoder::new).transpose()?;
        let audio_stream_id = StreamId(2);

        let mut muxer = match config.container {
            ExportContainer::Mp4 => SessionMuxer::Mp4(Mp4Muxer::new(writer)),
            ExportContainer::Mkv => SessionMuxer::Mkv(MkvMuxer::new(writer)),
        };
        muxer.add_stream(&video_stream)?;

        if let Some(ref a_enc) = audio_encoder {
            let a_params = a_enc.codec_parameters();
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

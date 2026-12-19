//! Unified [`MediaSession`] tying demuxing, decoding, seeking, and cancellation together.

use std::collections::{HashMap, VecDeque};
use std::path::Path;

use media_codecs::{CodecRegistry, DecodedFrame, Decoder, register_builtin_decoders};
use media_container::{Demuxer, MkvDemuxer, Mp4Demuxer, SeekMode, open_demuxer};
use media_core::{MediaError, MediaInfo, Result, StreamId, Timestamp};
use media_io::{FileSource, MediaSource};
use media_video::{FramePool, PixelFormat, VideoFrame, yuv420p_to_rgba8_pooled};

use crate::cancel::CancellationToken;

/// Reusable media playback and scrubbing session over a [`Demuxer`] and
/// per-stream [`Decoder`] instances.
pub struct MediaSession<D> {
    demuxer: D,
    decoders: HashMap<StreamId, Box<dyn Decoder>>,
    stream_order: Vec<StreamId>,
    buffered_frames: VecDeque<(StreamId, DecodedFrame)>,
    demux_eof: bool,
}

impl<S: MediaSource> MediaSession<Mp4Demuxer<S>> {
    /// Opens an MP4/MOV source using `registry` to instantiate decoders for supported streams.
    pub fn open_mp4(source: S, registry: &CodecRegistry) -> Result<Self> {
        let demuxer = Mp4Demuxer::open(source)?;
        Ok(Self::new(demuxer, registry))
    }

    /// Opens an MP4/MOV source using the engine's built-in decoders (`prism-h264`, `prism-pcm`).
    pub fn open_mp4_builtin(source: S) -> Result<Self> {
        let mut registry = CodecRegistry::new();
        register_builtin_decoders(&mut registry);
        Self::open_mp4(source, &registry)
    }
}

impl<S: MediaSource> MediaSession<MkvDemuxer<S>> {
    /// Opens a Matroska/`WebM` source using `registry` to instantiate decoders for supported streams.
    pub fn open_mkv(source: S, registry: &CodecRegistry) -> Result<Self> {
        let demuxer = MkvDemuxer::open(source)?;
        Ok(Self::new(demuxer, registry))
    }

    /// Opens a Matroska/`WebM` source using the engine's built-in decoders (`prism-h264`, `prism-aac`, `prism-pcm`).
    pub fn open_mkv_builtin(source: S) -> Result<Self> {
        let mut registry = CodecRegistry::new();
        register_builtin_decoders(&mut registry);
        Self::open_mkv(source, &registry)
    }
}

impl MediaSession<Box<dyn Demuxer>> {
    /// Automatically detects the container format of `source` and initializes decoders from `registry`.
    pub fn open_auto<S: MediaSource + 'static>(
        source: S,
        registry: &CodecRegistry,
    ) -> Result<Self> {
        let demuxer = open_demuxer(source)?;
        Ok(Self::new(demuxer, registry))
    }

    /// Automatically detects the container format of `source` and uses built-in decoders.
    pub fn open_auto_builtin<S: MediaSource + 'static>(source: S) -> Result<Self> {
        let mut registry = CodecRegistry::new();
        register_builtin_decoders(&mut registry);
        Self::open_auto(source, &registry)
    }

    /// Opens a local file at `path` by auto-detecting its container and attaching built-in decoders.
    pub fn open_path_builtin(path: impl AsRef<Path>) -> Result<Self> {
        let file = FileSource::open(path)?;
        Self::open_auto_builtin(file)
    }

    /// Opens a local file at `path` preferring hardware-accelerated decoders (e.g. Linux VA-API
    /// when built with `--features vaapi`) and falling back cleanly to software decoders.
    pub fn open_path_prefer_hw(path: impl AsRef<Path>) -> Result<Self> {
        let mut registry = CodecRegistry::new();
        #[cfg(all(feature = "vaapi", target_os = "linux"))]
        media_codecs::register_vaapi_decoders(&mut registry);
        register_builtin_decoders(&mut registry);
        let file = FileSource::open(path)?;
        let demuxer = open_demuxer(file)?;
        Ok(Self::new_with_preference(demuxer, &registry, true))
    }
}

impl<D: Demuxer> MediaSession<D> {
    /// Wraps an existing [`Demuxer`] and instantiates decoders from `registry`
    /// for every supported stream.
    pub fn new(demuxer: D, registry: &CodecRegistry) -> Self {
        Self::new_with_preference(demuxer, registry, false)
    }

    /// Wraps an existing [`Demuxer`] and instantiates decoders from `registry`,
    /// preferring hardware-accelerated backends when `prefer_hardware` is `true`.
    pub fn new_with_preference(
        demuxer: D,
        registry: &CodecRegistry,
        prefer_hardware: bool,
    ) -> Self {
        let mut decoders = HashMap::new();
        let mut stream_order = Vec::new();

        for stream in &demuxer.media_info().streams {
            stream_order.push(stream.id);
            if let Ok(decoder) =
                registry.create_decoder_with_preference(&stream.codec, prefer_hardware)
            {
                decoders.insert(stream.id, decoder);
            }
        }

        Self {
            demuxer,
            decoders,
            stream_order,
            buffered_frames: VecDeque::new(),
            demux_eof: false,
        }
    }

    /// Returns container and stream metadata.
    pub fn media_info(&self) -> &MediaInfo {
        self.demuxer.media_info()
    }

    /// Returns `true` if a decoder was instantiated for `stream_id`.
    pub fn has_decoder(&self, stream_id: StreamId) -> bool {
        self.decoders.contains_key(&stream_id)
    }

    /// Verifies that `stream_id` exists and has an active decoder, returning
    /// [`MediaError::UnsupportedCodec`] if the stream's codec is unsupported
    /// (allowing host applications to trigger a clean fallback).
    pub fn require_decoder(&self, stream_id: StreamId) -> Result<()> {
        let stream = self
            .demuxer
            .media_info()
            .stream(stream_id)
            .ok_or(MediaError::StreamNotFound(stream_id))?;
        if !self.decoders.contains_key(&stream_id) {
            return Err(MediaError::UnsupportedCodec(stream.codec.codec_id.clone()));
        }
        Ok(())
    }

    /// Decodes and returns the next available `(StreamId, DecodedFrame)` across
    /// all supported streams.
    pub fn next_frame(&mut self) -> Result<(StreamId, DecodedFrame)> {
        self.next_frame_filtered(None)
    }

    /// Decodes and returns the next `(StreamId, DecodedFrame)` for `target_stream`,
    /// skipping decoding of packets belonging to other streams.
    pub fn next_frame_for_stream(&mut self, target_stream: StreamId) -> Result<DecodedFrame> {
        let (_, frame) = self.next_frame_filtered(Some(target_stream))?;
        Ok(frame)
    }

    fn next_frame_filtered(
        &mut self,
        filter_stream: Option<StreamId>,
    ) -> Result<(StreamId, DecodedFrame)> {
        loop {
            if let Some(pos) = match filter_stream {
                Some(target) => self
                    .buffered_frames
                    .iter()
                    .position(|(sid, _)| *sid == target),
                None => (!self.buffered_frames.is_empty()).then_some(0),
            } {
                if let Some(item) = self.buffered_frames.remove(pos) {
                    return Ok(item);
                }
            }
            if self.demux_eof {
                return Err(MediaError::EndOfStream);
            }

            match self.demuxer.next_packet() {
                Ok(packet) => {
                    let stream_id = packet.stream_id;
                    if filter_stream.is_some_and(|target| target != stream_id) {
                        continue;
                    }
                    if let Some(decoder) = self.decoders.get_mut(&stream_id) {
                        decoder.send_packet(&packet)?;
                        Self::drain_decoder(
                            stream_id,
                            decoder.as_mut(),
                            &mut self.buffered_frames,
                        )?;
                    }
                }
                Err(MediaError::EndOfStream) => {
                    self.demux_eof = true;
                    for &stream_id in &self.stream_order {
                        if filter_stream.is_some_and(|target| target != stream_id) {
                            continue;
                        }
                        if let Some(decoder) = self.decoders.get_mut(&stream_id) {
                            decoder.flush()?;
                            Self::drain_decoder(
                                stream_id,
                                decoder.as_mut(),
                                &mut self.buffered_frames,
                            )?;
                        }
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Decodes the next video frame and converts `Yuv420p` frames into `Rgba8`
    /// using `pool` to eliminate per-frame heap allocations.
    pub fn next_video_frame_rgba_pooled(
        &mut self,
        pool: &dyn FramePool,
    ) -> Result<(StreamId, VideoFrame)> {
        loop {
            let (stream_id, frame) = self.next_frame()?;
            if let DecodedFrame::Video(vf) = frame {
                if vf.format == PixelFormat::Rgba8 {
                    return Ok((stream_id, vf));
                }
                let rgba = yuv420p_to_rgba8_pooled(&vf, pool)?;
                return Ok((stream_id, rgba));
            }
        }
    }

    /// Seeks to the nearest keyframe at or before `target` on `stream_id` and
    /// resets all active decoders.
    pub fn seek_keyframe(&mut self, stream_id: StreamId, target: Timestamp) -> Result<()> {
        self.demuxer
            .seek(stream_id, target, SeekMode::KeyframeBefore)?;
        self.buffered_frames.clear();
        self.demux_eof = false;
        for decoder in self.decoders.values_mut() {
            decoder.reset();
        }
        Ok(())
    }

    /// Performs a frame-accurate seek on `stream_id` by seeking to the preceding
    /// keyframe and decoding forward until a frame with `pts >= target` is reached.
    ///
    /// Returns `Ok(None)` if cancelled via `cancel` or if no frames exist at/after
    /// the keyframe.
    pub fn seek_frame_accurate(
        &mut self,
        stream_id: StreamId,
        target: Timestamp,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<(StreamId, DecodedFrame)>> {
        self.require_decoder(stream_id)?;
        let stream_tb = self
            .demuxer
            .media_info()
            .stream(stream_id)
            .ok_or(MediaError::StreamNotFound(stream_id))?
            .time_base;

        let target_ticks = target
            .rescale_to(stream_tb)
            .ok_or_else(|| MediaError::InvalidTimestamp("seek target rescale overflow".to_owned()))?
            .value;

        self.seek_keyframe(stream_id, target)?;

        let mut last_for_stream: Option<DecodedFrame> = None;

        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Ok(None);
            }

            match self.next_frame() {
                Ok((id, frame)) => {
                    if id != stream_id {
                        continue;
                    }
                    let pts = frame_pts(&frame).unwrap_or(target_ticks);
                    if pts >= target_ticks {
                        return Ok(Some((id, frame)));
                    }
                    last_for_stream = Some(frame);
                }
                Err(MediaError::EndOfStream) => {
                    return Ok(last_for_stream.map(|f| (stream_id, f)));
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn drain_decoder(
        stream_id: StreamId,
        decoder: &mut dyn Decoder,
        out: &mut VecDeque<(StreamId, DecodedFrame)>,
    ) -> Result<()> {
        loop {
            match decoder.receive_frame() {
                Ok(frame) => out.push_back((stream_id, frame)),
                Err(MediaError::NeedMoreData | MediaError::EndOfStream) => return Ok(()),
                Err(err) => return Err(err),
            }
        }
    }
}

fn frame_pts(frame: &DecodedFrame) -> Option<i64> {
    match frame {
        DecodedFrame::Video(v) => v.info.pts,
        DecodedFrame::Audio(a) => a.info.pts,
    }
}

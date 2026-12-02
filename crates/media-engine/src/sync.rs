//! Audio/video synchronization controller, frame queues, and late-frame dropping.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use media_audio::AudioFrame;
use media_codecs::DecodedFrame;
use media_container::{Demuxer, MkvDemuxer, Mp4Demuxer};
use media_core::{
    FrameInfo, MediaError, MediaInfo, MediaType, Result, StreamId, TimeBase, Timestamp,
};
use media_io::{FileSource, MediaSource};
use media_video::VideoFrame;

use crate::cancel::CancellationToken;
use crate::clock::{ClockSource, MediaClock, PlaybackState};
use crate::session::MediaSession;

/// Tuning thresholds and queue capacities for [`PlaybackController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncConfig {
    /// Lead threshold in microseconds before presenting early video frames (`15_000` = 15 ms).
    pub sync_threshold_us: i64,
    /// Lateness threshold in microseconds beyond which queued video frames are dropped (`40_000` = 40 ms).
    pub drop_late_threshold_us: i64,
    /// Soft cap on pre-buffered decoded video frames.
    pub max_video_queue: usize,
    /// Soft cap on pre-buffered decoded audio frames.
    pub max_audio_queue: usize,
    /// Maximum session `next_frame()` pulls allowed during a single `poll_video` or `pull_audio` call.
    pub max_demux_steps_per_pull: usize,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            sync_threshold_us: 15_000,
            drop_late_threshold_us: 40_000,
            max_video_queue: 16,
            max_audio_queue: 32,
            max_demux_steps_per_pull: 256,
        }
    }
}

/// Outcome of polling the video presentation pipeline via [`PlaybackController::poll_video`].
#[derive(Debug)]
pub enum VideoStep {
    /// A video frame is due (or nearly due) against the master clock and should be displayed.
    Present {
        /// Decoded video frame ready for rendering.
        frame: VideoFrame,
        /// `frame_pts_us - master_clock_us` at presentation time (negative means slightly late).
        drift_us: i64,
        /// Count of stale frames skipped before this frame to catch up to the clock.
        dropped_late: usize,
    },
    /// The next video frame lies ahead of the master clock beyond `sync_threshold_us`.
    Wait(Duration),
    /// Playback is currently stopped or paused.
    Paused,
    /// The session reached end-of-stream and no queued video frames remain.
    EndOfStream,
}

/// Synchronized A/V playback controller built on top of [`MediaSession`] and [`MediaClock`].
pub struct PlaybackController<D> {
    session: MediaSession<D>,
    config: SyncConfig,
    clock: MediaClock,
    video_stream: Option<StreamId>,
    audio_stream: Option<StreamId>,
    video_queue: VecDeque<VideoFrame>,
    audio_queue: VecDeque<AudioFrame>,
    session_eof: bool,
    dropped_video_frames: u64,
}

impl<S: MediaSource> PlaybackController<Mp4Demuxer<S>> {
    /// Opens an MP4/MOV stream with built-in decoders and wraps it in a [`PlaybackController`].
    pub fn open_mp4_builtin(source: S, config: SyncConfig) -> Result<Self> {
        let session = MediaSession::open_mp4_builtin(source)?;
        Ok(Self::new(session, config))
    }
}

impl<S: MediaSource> PlaybackController<MkvDemuxer<S>> {
    /// Opens a Matroska/`WebM` stream with built-in decoders and wraps it in a [`PlaybackController`].
    pub fn open_mkv_builtin(source: S, config: SyncConfig) -> Result<Self> {
        let session = MediaSession::open_mkv_builtin(source)?;
        Ok(Self::new(session, config))
    }
}

impl PlaybackController<Box<dyn Demuxer>> {
    /// Auto-detects the container format of `source` and returns a [`PlaybackController`]
    /// backed by built-in decoders.
    pub fn open_auto_builtin<S: MediaSource + 'static>(
        source: S,
        config: SyncConfig,
    ) -> Result<Self> {
        let session = MediaSession::open_auto_builtin(source)?;
        Ok(Self::new(session, config))
    }

    /// Opens a local file at `path` by auto-detecting its container and attaching built-in decoders.
    pub fn open_path_builtin(path: impl AsRef<Path>, config: SyncConfig) -> Result<Self> {
        let file = FileSource::open(path)?;
        Self::open_auto_builtin(file, config)
    }
}

impl<D: Demuxer> PlaybackController<D> {
    /// Creates a [`PlaybackController`] selecting the first decodable video and audio
    /// streams and choosing [`ClockSource::Audio`] whenever audio is present.
    pub fn new(session: MediaSession<D>, config: SyncConfig) -> Self {
        let mut video_stream = None;
        let mut audio_stream = None;

        for stream in &session.media_info().streams {
            if !session.has_decoder(stream.id) {
                continue;
            }
            match stream.media_type {
                MediaType::Video if video_stream.is_none() => video_stream = Some(stream.id),
                MediaType::Audio if audio_stream.is_none() => audio_stream = Some(stream.id),
                _ => {}
            }
        }

        let clock_source = if audio_stream.is_some() {
            ClockSource::Audio
        } else {
            ClockSource::External
        };

        Self {
            session,
            config,
            clock: MediaClock::new(clock_source),
            video_stream,
            audio_stream,
            video_queue: VecDeque::new(),
            audio_queue: VecDeque::new(),
            session_eof: false,
            dropped_video_frames: 0,
        }
    }

    /// Returns container and stream metadata from the underlying [`MediaSession`].
    pub fn media_info(&self) -> &MediaInfo {
        self.session.media_info()
    }

    /// Returns the active video [`StreamId`], if one with an active decoder was found.
    pub const fn video_stream_id(&self) -> Option<StreamId> {
        self.video_stream
    }

    /// Returns the active audio [`StreamId`], if one with an active decoder was found.
    pub const fn audio_stream_id(&self) -> Option<StreamId> {
        self.audio_stream
    }

    /// Returns an immutable reference to the master [`MediaClock`].
    pub const fn clock(&self) -> &MediaClock {
        &self.clock
    }

    /// Returns a mutable reference to the master [`MediaClock`].
    pub fn clock_mut(&mut self) -> &mut MediaClock {
        &mut self.clock
    }

    /// Returns an immutable reference to the underlying [`MediaSession`].
    pub const fn session(&self) -> &MediaSession<D> {
        &self.session
    }

    /// Returns a mutable reference to the underlying [`MediaSession`].
    pub fn session_mut(&mut self) -> &mut MediaSession<D> {
        &mut self.session
    }

    /// Returns the number of decoded video frames currently waiting in the queue.
    pub fn queued_video_frames(&self) -> usize {
        self.video_queue.len()
    }

    /// Returns the number of decoded audio frames currently waiting in the queue.
    pub fn queued_audio_frames(&self) -> usize {
        self.audio_queue.len()
    }

    /// Returns the cumulative count of dropped late video frames since initialization.
    pub const fn dropped_video_frames(&self) -> u64 {
        self.dropped_video_frames
    }

    /// Starts or resumes playback.
    pub fn play(&mut self) {
        self.clock.play();
    }

    /// Pauses playback at the current position.
    pub fn pause(&mut self) {
        self.clock.pause();
    }

    /// Stops playback, resets the clock to `0`, and clears queued pre-buffered frames.
    pub fn stop(&mut self) {
        self.clock.stop();
        self.video_queue.clear();
        self.audio_queue.clear();
    }

    /// Advances the master clock by `elapsed` wall-clock time (effective when playing).
    pub fn advance_clock(&mut self, elapsed: Duration) {
        self.clock.advance_by(elapsed);
    }

    /// Updates the master clock from an external audio callback timestamp.
    pub fn sync_audio_clock(&mut self, ts: Timestamp) -> Result<()> {
        self.clock.sync_to_audio(ts)
    }

    /// Pulls the next decoded audio frame and updates the master clock when
    /// [`ClockSource::Audio`] is active.
    pub fn pull_audio(&mut self) -> Result<Option<AudioFrame>> {
        if self.audio_stream.is_none() {
            return Ok(None);
        }
        self.fill_until(false, true)?;
        let Some(frame) = self.audio_queue.pop_front() else {
            return Ok(None);
        };
        if self.clock.source() == ClockSource::Audio && frame.info.pts.is_some() {
            let pts_us = frame_pts_us(&frame.info, self.clock.position_us());
            self.clock.sync_to_audio_us(pts_us);
        }
        Ok(Some(frame))
    }

    /// Evaluates the next queued video frame against the master clock and returns a [`VideoStep`].
    pub fn poll_video(&mut self) -> Result<VideoStep> {
        if self.clock.state() != PlaybackState::Playing {
            return Ok(VideoStep::Paused);
        }
        if self.video_stream.is_none() {
            return Ok(VideoStep::EndOfStream);
        }

        let mut dropped_late = 0_usize;
        loop {
            self.fill_until(true, false)?;
            let Some(front) = self.video_queue.front() else {
                return Ok(VideoStep::EndOfStream);
            };
            let clock_us = self.clock.position_us();
            let pts_us = frame_pts_us(&front.info, clock_us);
            let drift_us = pts_us.saturating_sub(clock_us);

            if drift_us > self.config.sync_threshold_us {
                return Ok(VideoStep::Wait(self.clock.media_delay_to_wall(drift_us)));
            }

            if drift_us < -self.config.drop_late_threshold_us {
                self.ensure_lookahead_video()?;
                if self.video_queue.len() > 1 {
                    let _ = self.video_queue.pop_front();
                    dropped_late += 1;
                    self.dropped_video_frames += 1;
                    continue;
                }
            }

            let frame = self
                .video_queue
                .pop_front()
                .ok_or_else(|| MediaError::InvalidData("missing front video frame".to_owned()))?;
            return Ok(VideoStep::Present {
                frame,
                drift_us,
                dropped_late,
            });
        }
    }

    /// Seeks the session to `target`, clears stale queues, and synchronizes the master clock.
    pub fn seek(
        &mut self,
        target: Timestamp,
        frame_accurate: bool,
        cancel: Option<&CancellationToken>,
    ) -> Result<()> {
        self.video_queue.clear();
        self.audio_queue.clear();
        self.session_eof = false;

        let primary = self
            .video_stream
            .or(self.audio_stream)
            .ok_or_else(|| MediaError::InvalidData("no active streams to seek".to_owned()))?;

        if frame_accurate {
            if let Some(vid) = self.video_stream {
                if let Some((_id, DecodedFrame::Video(vf))) =
                    self.session.seek_frame_accurate(vid, target, cancel)?
                {
                    self.video_queue.push_back(vf);
                }
            } else {
                self.session.seek_keyframe(primary, target)?;
            }
        } else {
            self.session.seek_keyframe(primary, target)?;
        }

        self.clock.set_position(target)?;
        Ok(())
    }

    fn fill_until(&mut self, want_video: bool, want_audio: bool) -> Result<()> {
        for _ in 0..self.config.max_demux_steps_per_pull {
            if self.session_eof {
                break;
            }
            let satisfied = (!want_video || !self.video_queue.is_empty())
                && (!want_audio || !self.audio_queue.is_empty());
            if satisfied {
                break;
            }
            if self.video_queue.len() >= self.config.max_video_queue
                && self.audio_queue.len() >= self.config.max_audio_queue
            {
                break;
            }
            if !self.step_session()? {
                break;
            }
        }
        Ok(())
    }

    fn ensure_lookahead_video(&mut self) -> Result<()> {
        let max_audio_lookahead = self.config.max_audio_queue.saturating_mul(2);
        for _ in 0..self.config.max_demux_steps_per_pull {
            if self.session_eof
                || self.video_queue.len() > 1
                || self.audio_queue.len() >= max_audio_lookahead
            {
                break;
            }
            if !self.step_session()? {
                break;
            }
        }
        Ok(())
    }

    fn step_session(&mut self) -> Result<bool> {
        match self.session.next_frame() {
            Ok((id, DecodedFrame::Video(vf))) => {
                if Some(id) == self.video_stream {
                    self.video_queue.push_back(vf);
                }
                Ok(true)
            }
            Ok((id, DecodedFrame::Audio(af))) => {
                if Some(id) == self.audio_stream {
                    self.audio_queue.push_back(af);
                }
                Ok(true)
            }
            Err(MediaError::EndOfStream) => {
                self.session_eof = true;
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }
}

fn frame_pts_us(info: &FrameInfo, fallback_us: i64) -> i64 {
    info.pts
        .and_then(|pts| {
            Timestamp::new(pts, info.time_base)
                .rescale_to(TimeBase::MICROSECONDS)
                .map(|t| t.value)
        })
        .unwrap_or(fallback_us)
}

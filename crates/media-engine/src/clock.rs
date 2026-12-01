//! Master playback clock and presentation timing helpers for **prisM. Engine**.

use std::time::Duration;

use media_core::{MediaError, Result, TimeBase, Timestamp};

/// Synchronization source driving the master [`MediaClock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockSource {
    /// Audio stream timestamps advance the master clock whenever audio frames are consumed.
    Audio,
    /// Host or wall-clock ticks advance the master clock (used for video-only playback).
    External,
}

/// Transport state of a [`MediaClock`] or playback controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    /// Playback has not started or was stopped at position `0`.
    Stopped,
    /// Playback is active and presentation time advances.
    Playing,
    /// Playback is paused at the current media position.
    Paused,
}

/// Master presentation clock measured in microseconds along the media timeline.
#[derive(Debug, Clone)]
pub struct MediaClock {
    position_us: i64,
    state: PlaybackState,
    rate: f64,
    source: ClockSource,
}

impl MediaClock {
    /// Creates a new stopped clock using `source` at playback rate `1.0`.
    pub const fn new(source: ClockSource) -> Self {
        Self {
            position_us: 0,
            state: PlaybackState::Stopped,
            rate: 1.0,
            source,
        }
    }

    /// Returns the current media clock position in microseconds.
    pub const fn position_us(&self) -> i64 {
        self.position_us
    }

    /// Returns the current media clock position as a [`Timestamp`] in microseconds.
    pub const fn position(&self) -> Timestamp {
        Timestamp::new(self.position_us, TimeBase::MICROSECONDS)
    }

    /// Returns the current [`PlaybackState`].
    pub const fn state(&self) -> PlaybackState {
        self.state
    }

    /// Returns the active [`ClockSource`].
    pub const fn source(&self) -> ClockSource {
        self.source
    }

    /// Returns the current playback speed multiplier (`1.0` = real-time).
    pub const fn rate(&self) -> f64 {
        self.rate
    }

    /// Starts or resumes playback without altering the current position.
    pub fn play(&mut self) {
        self.state = PlaybackState::Playing;
    }

    /// Pauses playback while preserving the current position.
    pub fn pause(&mut self) {
        self.state = PlaybackState::Paused;
    }

    /// Stops playback and resets the clock position to `0`.
    pub fn stop(&mut self) {
        self.state = PlaybackState::Stopped;
        self.position_us = 0;
    }

    /// Sets the playback speed multiplier (must be finite and strictly positive).
    pub fn set_rate(&mut self, rate: f64) -> Result<()> {
        if !rate.is_finite() || rate <= 0.0 {
            return Err(MediaError::InvalidTimestamp(format!(
                "playback rate must be finite and > 0, got {rate}"
            )));
        }
        self.rate = rate;
        Ok(())
    }

    /// Sets the clock position from an arbitrary [`Timestamp`] rescaled to microseconds.
    pub fn set_position(&mut self, ts: Timestamp) -> Result<()> {
        let us = ts
            .rescale_to(TimeBase::MICROSECONDS)
            .ok_or_else(|| {
                MediaError::InvalidTimestamp("clock position rescale overflow".to_owned())
            })?
            .value;
        self.position_us = us;
        Ok(())
    }

    /// Sets the clock position directly in microseconds.
    pub fn set_position_us(&mut self, position_us: i64) {
        self.position_us = position_us;
    }

    /// Advances the clock by `elapsed` wall-clock time scaled by [`Self::rate`].
    ///
    /// Has no effect unless [`Self::state`] is [`PlaybackState::Playing`].
    pub fn advance_by(&mut self, elapsed: Duration) {
        if self.state != PlaybackState::Playing {
            return;
        }
        let delta_us = (elapsed.as_secs_f64() * 1_000_000.0 * self.rate).round();
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let inc = if !delta_us.is_finite() || delta_us <= 0.0 {
            0_i64
        } else if delta_us >= (i64::MAX as f64) {
            i64::MAX
        } else {
            delta_us as i64
        };
        self.position_us = self.position_us.saturating_add(inc);
    }

    /// Synchronizes the clock to an audio presentation timestamp in microseconds when
    /// [`Self::source`] is [`ClockSource::Audio`].
    pub fn sync_to_audio_us(&mut self, audio_pts_us: i64) {
        if self.source == ClockSource::Audio {
            self.position_us = audio_pts_us;
        }
    }

    /// Synchronizes the clock to an audio [`Timestamp`] when [`Self::source`] is
    /// [`ClockSource::Audio`].
    pub fn sync_to_audio(&mut self, ts: Timestamp) -> Result<()> {
        let us = ts
            .rescale_to(TimeBase::MICROSECONDS)
            .ok_or_else(|| {
                MediaError::InvalidTimestamp("audio sync timestamp rescale overflow".to_owned())
            })?
            .value;
        self.sync_to_audio_us(us);
        Ok(())
    }

    /// Converts a positive media-timeline offset `delta_us` into a wall-clock sleep
    /// duration divided by [`Self::rate`].
    pub fn media_delay_to_wall(&self, delta_us: i64) -> Duration {
        if delta_us <= 0 {
            return Duration::ZERO;
        }
        #[allow(clippy::cast_precision_loss)]
        let wall_secs = (delta_us as f64) / (1_000_000.0 * self.rate);
        if !wall_secs.is_finite() || wall_secs <= 0.0 {
            return Duration::ZERO;
        }
        Duration::try_from_secs_f64(wall_secs).unwrap_or(Duration::MAX)
    }
}

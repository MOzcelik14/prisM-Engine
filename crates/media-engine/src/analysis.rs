//! Fast timeline thumbnail strip and streaming audio waveform extraction.

use media_audio::{AudioFrame, SampleFormat, SampleLayout};
use media_codecs::DecodedFrame;
use media_container::Demuxer;
use media_core::{MediaError, MediaType, Result, StreamId, TimeBase, Timestamp};
use media_video::{
    FramePool, PixelFormat, ScaleAlgorithm, VideoFrame, VideoFramePool, scale_video_frame_pooled,
    yuv420p_to_rgba8_pooled,
};

use crate::cancel::CancellationToken;
use crate::session::MediaSession;

/// Maximum thumbnail dimension accepted by [`ThumbnailConfig`] to prevent OOM.
pub const MAX_THUMBNAIL_DIM: u32 = 4096;

/// Default maximum number of waveform points produced by [`WaveformConfig`].
pub const DEFAULT_MAX_WAVEFORM_POINTS: usize = 1_000_000;

const ADAPTIVE_BUDGET_FRAMES: usize = 60;

/// Seeking strategy used when extracting video thumbnails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThumbnailSeekMode {
    /// Seek to the preceding keyframe and decode only the keyframe itself (fastest).
    #[default]
    Keyframe,
    /// Seek to the preceding keyframe; if the keyframe matches the previous tile's PTS
    /// while targeting a later timestamp, decode forward up to a small GOP budget.
    Adaptive,
    /// Seek to the preceding keyframe and decode forward until `pts >= target`.
    FrameAccurate,
}

/// Configuration for [`MediaSession::extract_thumbnail_strip`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailConfig {
    /// Target timestamps in microseconds.
    pub timestamps_us: Vec<i64>,
    /// Output thumbnail width in pixels.
    pub target_width: u32,
    /// Output thumbnail height in pixels.
    pub target_height: u32,
    /// Seeking strategy (defaults to [`ThumbnailSeekMode::Keyframe`]).
    pub seek_mode: ThumbnailSeekMode,
    /// Resampling algorithm (defaults to [`ScaleAlgorithm::Bilinear`]).
    pub scale_algorithm: ScaleAlgorithm,
    /// When `true`, scales preserving aspect ratio to cover `target_width x target_height`
    /// and center-crops to exact dimensions.
    pub center_crop: bool,
}

impl ThumbnailConfig {
    /// Builds a uniform thumbnail strip configuration across `duration_us`.
    pub fn uniform(duration_us: i64, count: usize, target_width: u32, target_height: u32) -> Self {
        let dur = u128::try_from(duration_us.max(1)).unwrap_or(1);
        let mut timestamps_us = Vec::with_capacity(count);
        if count > 0 {
            let denom = u128::try_from(count).unwrap_or(1).saturating_mul(2);
            for idx in 0..count {
                let num = u128::try_from(idx)
                    .unwrap_or(0)
                    .saturating_mul(2)
                    .saturating_add(1)
                    .saturating_mul(dur);
                let ts_u128 = (num / denom).min(u128::try_from(i64::MAX).unwrap_or(0));
                let ts = i64::try_from(ts_u128).unwrap_or(i64::MAX);
                timestamps_us.push(ts);
            }
        }
        Self {
            timestamps_us,
            target_width,
            target_height,
            seek_mode: ThumbnailSeekMode::Keyframe,
            scale_algorithm: ScaleAlgorithm::Bilinear,
            center_crop: true,
        }
    }
}

/// A single extracted thumbnail frame in [`PixelFormat::Rgba8`].
#[derive(Debug, Clone)]
pub struct ThumbnailFrame {
    /// Requested timestamp in microseconds.
    pub requested_us: i64,
    /// Actual decoded presentation timestamp in microseconds, if known.
    pub pts_us: Option<i64>,
    /// Resized [`PixelFormat::Rgba8`] video frame.
    pub frame: VideoFrame,
}

/// Configuration for [`MediaSession::extract_waveform`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaveformConfig {
    /// Number of peak/RMS buckets per second of audio (defaults to `100`).
    pub points_per_second: u32,
    /// Hard cap on returned buckets to guard against malformed durations (defaults to `1_000_000`).
    pub max_points: usize,
}

impl Default for WaveformConfig {
    fn default() -> Self {
        Self {
            points_per_second: 100,
            max_points: DEFAULT_MAX_WAVEFORM_POINTS,
        }
    }
}

/// Single amplitude bucket for timeline waveform rendering.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WaveformPeak {
    /// Minimum normalized sample value in `[-1.0, 1.0]`.
    pub min: f32,
    /// Maximum normalized sample value in `[-1.0, 1.0]`.
    pub max: f32,
    /// Root-mean-square amplitude in `[0.0, 1.0]`.
    pub rms: f32,
}

/// Streaming audio waveform extraction result.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveformData {
    /// Bucket density in points per second.
    pub points_per_second: u32,
    /// Source audio sample rate in Hz.
    pub sample_rate: u32,
    /// Total decoded audio duration in microseconds.
    pub duration_us: u64,
    /// Extracted peak/RMS buckets.
    pub peaks: Vec<WaveformPeak>,
}

impl<D: Demuxer> MediaSession<D> {
    /// Seeks to the nearest keyframe at or before `target` on `stream_id` and decodes
    /// only the first available frame for that stream.
    ///
    /// Returns `Ok(None)` if cancelled or if the stream ends before producing a frame.
    pub fn seek_keyframe_frame(
        &mut self,
        stream_id: StreamId,
        target: Timestamp,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<DecodedFrame>> {
        self.require_decoder(stream_id)?;
        self.seek_keyframe(stream_id, target)?;
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Ok(None);
        }
        match self.next_frame_for_stream(stream_id) {
            Ok(frame) => Ok(Some(frame)),
            Err(MediaError::EndOfStream) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Extracts a sequence of [`PixelFormat::Rgba8`] thumbnails for the first video stream
    /// according to `config`.
    ///
    /// Uses [`ThumbnailSeekMode::Keyframe`] by default so each tile decodes only a single
    /// keyframe packet instead of an entire GOP.
    pub fn extract_thumbnail_strip(
        &mut self,
        config: &ThumbnailConfig,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<ThumbnailFrame>> {
        if config.target_width == 0
            || config.target_height == 0
            || config.target_width > MAX_THUMBNAIL_DIM
            || config.target_height > MAX_THUMBNAIL_DIM
        {
            return Err(MediaError::InvalidDimensions {
                width: config.target_width,
                height: config.target_height,
            });
        }
        if config.timestamps_us.is_empty() {
            return Ok(Vec::new());
        }

        let video_stream = self
            .media_info()
            .streams
            .iter()
            .find(|s| s.media_type == MediaType::Video)
            .cloned()
            .ok_or_else(|| MediaError::InvalidData("media has no video stream".to_owned()))?;
        self.require_decoder(video_stream.id)?;

        let pool = VideoFramePool::new(4, 16 * 1024 * 1024);
        let mut out = Vec::with_capacity(config.timestamps_us.len());
        let mut last_pts_ticks: Option<i64> = None;

        for &requested_us in &config.timestamps_us {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                break;
            }

            let target_ts = Timestamp::new(requested_us.max(0), TimeBase::MICROSECONDS)
                .rescale_to(video_stream.time_base)
                .ok_or_else(|| {
                    MediaError::InvalidTimestamp("thumbnail target rescale overflow".to_owned())
                })?;

            let Some(vf) = self.decode_thumbnail_video_frame(
                video_stream.id,
                target_ts,
                config.seek_mode,
                last_pts_ticks,
                cancel,
            )?
            else {
                break;
            };

            last_pts_ticks = vf.info.pts;
            let pts_us = vf
                .info
                .pts
                .and_then(|pts| {
                    Timestamp::new(pts, vf.info.time_base).rescale_to(TimeBase::MICROSECONDS)
                })
                .map(|ts| ts.value);

            let thumb = resize_and_crop_to_rgba8(
                &vf,
                config.target_width,
                config.target_height,
                config.scale_algorithm,
                config.center_crop,
                &pool,
            )?;

            out.push(ThumbnailFrame {
                requested_us,
                pts_us,
                frame: thumb,
            });
        }

        Ok(out)
    }

    fn decode_thumbnail_video_frame(
        &mut self,
        stream_id: StreamId,
        target_ts: Timestamp,
        seek_mode: ThumbnailSeekMode,
        last_pts_ticks: Option<i64>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Option<VideoFrame>> {
        match seek_mode {
            ThumbnailSeekMode::Keyframe => {
                let Some(DecodedFrame::Video(vf)) =
                    self.seek_keyframe_frame(stream_id, target_ts, cancel)?
                else {
                    return Ok(None);
                };
                Ok(Some(vf))
            }
            ThumbnailSeekMode::FrameAccurate => {
                let Some((_, DecodedFrame::Video(vf))) =
                    self.seek_frame_accurate(stream_id, target_ts, cancel)?
                else {
                    return Ok(None);
                };
                Ok(Some(vf))
            }
            ThumbnailSeekMode::Adaptive => {
                let Some(DecodedFrame::Video(first)) =
                    self.seek_keyframe_frame(stream_id, target_ts, cancel)?
                else {
                    return Ok(None);
                };
                let first_pts = first.info.pts;
                let same_as_prev = last_pts_ticks.is_some()
                    && first_pts == last_pts_ticks
                    && first_pts.is_some_and(|p| target_ts.value > p);

                if !same_as_prev {
                    return Ok(Some(first));
                }

                let mut best = first;
                for _ in 0..ADAPTIVE_BUDGET_FRAMES {
                    if cancel.is_some_and(CancellationToken::is_cancelled) {
                        break;
                    }
                    match self.next_frame_for_stream(stream_id) {
                        Ok(DecodedFrame::Video(next_vf)) => {
                            let reached =
                                next_vf.info.pts.is_some_and(|pts| pts >= target_ts.value);
                            best = next_vf;
                            if reached {
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(MediaError::EndOfStream) => break,
                        Err(err) => return Err(err),
                    }
                }
                Ok(Some(best))
            }
        }
    }

    /// Streams the first audio track directly into [`WaveformPeak`] buckets (`min`, `max`, `rms`)
    /// without buffering the full uncompressed PCM stream in memory.
    pub fn extract_waveform(
        &mut self,
        config: WaveformConfig,
        cancel: Option<&CancellationToken>,
    ) -> Result<WaveformData> {
        let points_per_second = config.points_per_second.max(1);
        let max_points = config.max_points.max(1);

        let audio_stream = self
            .media_info()
            .streams
            .iter()
            .find(|s| s.media_type == MediaType::Audio)
            .cloned()
            .ok_or_else(|| MediaError::InvalidData("media has no audio stream".to_owned()))?;
        self.require_decoder(audio_stream.id)?;

        // Start from the beginning of the audio stream so prior session reads don't truncate.
        self.seek_keyframe(audio_stream.id, Timestamp::new(0, audio_stream.time_base))?;

        let mut accs: Vec<BucketAccum> = Vec::new();
        let mut total_samples: u64 = 0;
        let mut sample_rate: u32 = 0;

        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                break;
            }
            match self.next_frame_for_stream(audio_stream.id) {
                Ok(DecodedFrame::Audio(af)) => {
                    if af.sample_rate == 0 || af.num_samples == 0 {
                        continue;
                    }
                    if sample_rate == 0 {
                        sample_rate = af.sample_rate;
                    }
                    accumulate_audio_frame(
                        &af,
                        points_per_second,
                        sample_rate,
                        max_points,
                        &mut total_samples,
                        &mut accs,
                    );
                    if accs.len() >= max_points {
                        break;
                    }
                }
                Ok(DecodedFrame::Video(_)) => {}
                Err(MediaError::EndOfStream) => break,
                Err(err) => return Err(err),
            }
        }

        let duration_us = if sample_rate > 0 {
            let us = (u128::from(total_samples) * 1_000_000) / u128::from(sample_rate);
            u64::try_from(us).unwrap_or(u64::MAX)
        } else {
            0
        };

        let peaks = accs.into_iter().map(BucketAccum::finalize).collect();

        Ok(WaveformData {
            points_per_second,
            sample_rate,
            duration_us,
            peaks,
        })
    }
}

#[derive(Clone, Copy, Default)]
struct BucketAccum {
    min: f32,
    max: f32,
    sum_sq: f64,
    count: u64,
}

impl BucketAccum {
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn finalize(self) -> WaveformPeak {
        if self.count == 0 {
            return WaveformPeak::default();
        }
        let rms = ((self.sum_sq / self.count as f64).sqrt() as f32).clamp(0.0, 1.0);
        WaveformPeak {
            min: self.min.clamp(-1.0, 1.0),
            max: self.max.clamp(-1.0, 1.0),
            rms,
        }
    }
}

fn accumulate_audio_frame(
    af: &AudioFrame,
    points_per_second: u32,
    stream_sample_rate: u32,
    max_points: usize,
    total_samples: &mut u64,
    accs: &mut Vec<BucketAccum>,
) {
    let channels = usize::from(af.channel_layout.channels());
    if channels == 0 || stream_sample_rate == 0 {
        return;
    }

    let pps = u128::from(points_per_second);
    let sr = u128::from(stream_sample_rate);

    for s_idx in 0..af.num_samples {
        let bucket_u128 = (u128::from(*total_samples) * pps) / sr;
        let Ok(bucket_idx) = usize::try_from(bucket_u128) else {
            break;
        };
        if bucket_idx >= max_points {
            break;
        }
        if bucket_idx >= accs.len() {
            accs.resize(bucket_idx + 1, BucketAccum::default());
        }

        let mono = read_mono_sample(af, s_idx, channels);
        let b = &mut accs[bucket_idx];
        if b.count == 0 {
            b.min = mono;
            b.max = mono;
        } else {
            b.min = b.min.min(mono);
            b.max = b.max.max(mono);
        }
        b.sum_sq += f64::from(mono) * f64::from(mono);
        b.count = b.count.saturating_add(1);
        *total_samples = total_samples.saturating_add(1);
    }
}

#[allow(clippy::cast_precision_loss)]
fn read_mono_sample(af: &AudioFrame, sample_idx: usize, channels: usize) -> f32 {
    let bps = af.sample_format.bytes_per_sample();
    let mut sum = 0.0_f32;
    let mut read_ch = 0_u32;

    match af.sample_layout {
        SampleLayout::Interleaved => {
            let Some(plane) = af.buffer.plane(0) else {
                return 0.0;
            };
            for ch in 0..channels {
                let Some(byte_off) = sample_idx
                    .checked_mul(channels)
                    .and_then(|n| n.checked_add(ch))
                    .and_then(|n| n.checked_mul(bps))
                else {
                    break;
                };
                if let Some(val) = decode_sample(plane, byte_off, af.sample_format) {
                    sum += val;
                    read_ch = read_ch.saturating_add(1);
                }
            }
        }
        SampleLayout::Planar => {
            for ch in 0..channels {
                let Some(plane) = af.buffer.plane(ch) else {
                    continue;
                };
                let Some(byte_off) = sample_idx.checked_mul(bps) else {
                    break;
                };
                if let Some(val) = decode_sample(plane, byte_off, af.sample_format) {
                    sum += val;
                    read_ch = read_ch.saturating_add(1);
                }
            }
        }
    }

    if read_ch == 0 {
        0.0
    } else {
        (sum / read_ch as f32).clamp(-1.0, 1.0)
    }
}

#[allow(clippy::cast_possible_truncation)]
fn decode_sample(plane: &[u8], offset: usize, fmt: SampleFormat) -> Option<f32> {
    match fmt {
        SampleFormat::U8 => {
            let b = *plane.get(offset)?;
            Some((f32::from(b) - 128.0) / 128.0)
        }
        SampleFormat::I16 => {
            let bytes: [u8; 2] = plane.get(offset..offset + 2)?.try_into().ok()?;
            Some(f32::from(i16::from_ne_bytes(bytes)) / 32768.0)
        }
        SampleFormat::I32 => {
            let bytes: [u8; 4] = plane.get(offset..offset + 4)?.try_into().ok()?;
            Some((f64::from(i32::from_ne_bytes(bytes)) / 2_147_483_648.0) as f32)
        }
        SampleFormat::F32 => {
            let bytes: [u8; 4] = plane.get(offset..offset + 4)?.try_into().ok()?;
            let v = f32::from_ne_bytes(bytes);
            Some(if v.is_finite() { v } else { 0.0 })
        }
        SampleFormat::F64 => {
            let bytes: [u8; 8] = plane.get(offset..offset + 8)?.try_into().ok()?;
            let v = f64::from_ne_bytes(bytes);
            Some(if v.is_finite() { v as f32 } else { 0.0 })
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn compute_scale_dims(
    src_w: u32,
    src_h: u32,
    target_w: u32,
    target_h: u32,
    format: PixelFormat,
    center_crop: bool,
) -> (u32, u32) {
    let (mut sw, mut sh) = if center_crop {
        let sx = f64::from(target_w) / f64::from(src_w);
        let sy = f64::from(target_h) / f64::from(src_h);
        let scale = sx.max(sy);
        let cw = (f64::from(src_w) * scale)
            .round()
            .clamp(f64::from(target_w), f64::from(MAX_THUMBNAIL_DIM)) as u32;
        let ch = (f64::from(src_h) * scale)
            .round()
            .clamp(f64::from(target_h), f64::from(MAX_THUMBNAIL_DIM)) as u32;
        (cw, ch)
    } else {
        (target_w, target_h)
    };

    if format == PixelFormat::Yuv420p {
        if sw % 2 != 0 {
            sw = sw.saturating_add(1).min(MAX_THUMBNAIL_DIM);
        }
        if sh % 2 != 0 {
            sh = sh.saturating_add(1).min(MAX_THUMBNAIL_DIM);
        }
    }
    (sw, sh)
}

fn resize_and_crop_to_rgba8(
    vf: &VideoFrame,
    target_w: u32,
    target_h: u32,
    algo: ScaleAlgorithm,
    center_crop: bool,
    pool: &dyn FramePool,
) -> Result<VideoFrame> {
    if vf.width == 0 || vf.height == 0 {
        return Err(MediaError::InvalidDimensions {
            width: vf.width,
            height: vf.height,
        });
    }

    let (scale_w, scale_h) = compute_scale_dims(
        vf.width,
        vf.height,
        target_w,
        target_h,
        vf.format,
        center_crop,
    );

    // Scale in native pixel format first (e.g. Yuv420p) before RGBA conversion to avoid
    // color-converting full-resolution frames.
    let scaled = if vf.width == scale_w && vf.height == scale_h {
        vf.clone()
    } else {
        scale_video_frame_pooled(vf, scale_w, scale_h, algo, pool)?
    };

    let rgba = match scaled.format {
        PixelFormat::Rgba8 => scaled,
        PixelFormat::Yuv420p => yuv420p_to_rgba8_pooled(&scaled, pool)?,
        other => {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported thumbnail pixel format: {other:?}"
            )));
        }
    };

    if rgba.width == target_w && rgba.height == target_h {
        return Ok(rgba);
    }

    crop_rgba8_center(&rgba, target_w, target_h, pool)
}

fn crop_rgba8_center(
    src: &VideoFrame,
    target_w: u32,
    target_h: u32,
    pool: &dyn FramePool,
) -> Result<VideoFrame> {
    let crop_w = target_w.min(src.width);
    let crop_h = target_h.min(src.height);
    let off_x = (src.width - crop_w) / 2;
    let off_y = (src.height - crop_h) / 2;

    let mut dst = pool.acquire(target_w, target_h, PixelFormat::Rgba8, src.info)?;
    let Some(src_plane) = src.buffer.plane(0) else {
        return Err(MediaError::InvalidData("missing RGBA plane".to_owned()));
    };
    let src_stride = src_plane.stride();
    let src_data = src_plane.data();

    let Some(dst_plane) = dst.buffer.planes_mut().get_mut(0) else {
        return Err(MediaError::InvalidData("missing dst RGBA plane".to_owned()));
    };
    let dst_stride = dst_plane.stride();
    let dst_data = dst_plane.data_mut();

    let row_bytes = usize::try_from(crop_w)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or_else(|| MediaError::InvalidData("thumbnail row stride overflow".to_owned()))?;

    for y in 0..crop_h as usize {
        let src_y = off_y as usize + y;
        let src_start = src_y
            .checked_mul(src_stride)
            .and_then(|base| base.checked_add((off_x as usize) * 4))
            .ok_or_else(|| MediaError::InvalidData("src crop offset overflow".to_owned()))?;
        let dst_start = y
            .checked_mul(dst_stride)
            .ok_or_else(|| MediaError::InvalidData("dst crop offset overflow".to_owned()))?;
        let src_slice = src_data
            .get(src_start..src_start + row_bytes)
            .ok_or_else(|| MediaError::InvalidData("src RGBA slice out of bounds".to_owned()))?;
        let dst_slice = dst_data
            .get_mut(dst_start..dst_start + row_bytes)
            .ok_or_else(|| MediaError::InvalidData("dst RGBA slice out of bounds".to_owned()))?;
        dst_slice.copy_from_slice(src_slice);
    }

    Ok(dst)
}

/// Configuration for [`MediaSession::detect_scene_cuts`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneCutConfig {
    /// Normalized mean-absolute luma difference threshold in `(0.0, 1.0]` (default `0.28`).
    pub threshold: f32,
    /// Minimum duration between consecutive cuts in microseconds (default `500_000`).
    pub min_scene_duration_us: i64,
    /// Sample every Nth decoded video frame (`1` = every frame).
    pub frame_step: usize,
}

impl Default for SceneCutConfig {
    fn default() -> Self {
        Self {
            threshold: 0.28,
            min_scene_duration_us: 500_000,
            frame_step: 1,
        }
    }
}

/// Detected scene transition point in a video stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneCut {
    /// Presentation timestamp of the first frame in the new scene, in microseconds.
    pub pts_us: i64,
    /// Normalized luma difference score in `[0.0, 1.0]`.
    pub score: f32,
}

/// Configuration for [`MediaSession::detect_silence`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SilenceConfig {
    /// Silence threshold in dBFS (default `-40.0`).
    pub threshold_dbfs: f32,
    /// Minimum contiguous silent duration in microseconds to emit (default `500_000`).
    pub min_duration_us: u64,
    /// Analysis window duration in milliseconds (default `50`).
    pub window_ms: u32,
}

impl Default for SilenceConfig {
    fn default() -> Self {
        Self {
            threshold_dbfs: -40.0,
            min_duration_us: 500_000,
            window_ms: 50,
        }
    }
}

/// Detected silent span in an audio stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SilenceSegment {
    /// Start timestamp in microseconds.
    pub start_us: u64,
    /// End timestamp in microseconds.
    pub end_us: u64,
    /// Duration in microseconds (`end_us - start_us`).
    pub duration_us: u64,
}

impl<D: Demuxer> MediaSession<D> {
    /// Scans the first video stream and detects abrupt scene cuts using a sampled
    /// luma mean-absolute-difference (MAD) detector.
    pub fn detect_scene_cuts(
        &mut self,
        config: SceneCutConfig,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<SceneCut>> {
        let video_stream = self
            .media_info()
            .streams
            .iter()
            .find(|s| s.media_type == MediaType::Video)
            .cloned()
            .ok_or_else(|| MediaError::InvalidData("media has no video stream".to_owned()))?;
        self.require_decoder(video_stream.id)?;
        self.seek_keyframe(video_stream.id, Timestamp::new(0, video_stream.time_base))?;

        let threshold = config.threshold.clamp(0.01, 1.0);
        let min_gap_us = config.min_scene_duration_us.max(0);
        let step = config.frame_step.max(1);

        let mut prev_grid: Option<Vec<u8>> = None;
        let mut last_cut_us: Option<i64> = None;
        let mut frame_idx = 0_usize;
        let mut cuts = Vec::new();

        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                break;
            }
            match self.next_frame_for_stream(video_stream.id) {
                Ok(DecodedFrame::Video(vf)) => {
                    let take = frame_idx % step == 0;
                    frame_idx = frame_idx.saturating_add(1);
                    if !take {
                        continue;
                    }
                    let Some(grid) = sample_luma_grid(&vf, 64, 36) else {
                        continue;
                    };
                    if let Some(prev) = prev_grid.as_ref()
                        && prev.len() == grid.len()
                    {
                        let score = normalized_mad(prev, &grid);
                        if score >= threshold {
                            let pts_us = vf
                                .info
                                .pts
                                .and_then(|p| {
                                    Timestamp::new(p, vf.info.time_base)
                                        .rescale_to(TimeBase::MICROSECONDS)
                                })
                                .map_or(0, |ts| ts.value);
                            let far_enough =
                                last_cut_us.is_none_or(|prev_cut| pts_us - prev_cut >= min_gap_us);
                            if far_enough {
                                cuts.push(SceneCut { pts_us, score });
                                last_cut_us = Some(pts_us);
                            }
                        }
                    }
                    prev_grid = Some(grid);
                }
                Ok(DecodedFrame::Audio(_)) => {}
                Err(MediaError::EndOfStream) => break,
                Err(err) => return Err(err),
            }
        }

        Ok(cuts)
    }

    /// Streams the first audio stream and reports contiguous silent segments below
    /// `config.threshold_dbfs` lasting at least `config.min_duration_us`.
    pub fn detect_silence(
        &mut self,
        config: SilenceConfig,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<SilenceSegment>> {
        let points_per_second = 1_000_u32
            .checked_div(config.window_ms.max(1))
            .unwrap_or(20)
            .max(1);
        let wf = self.extract_waveform(
            WaveformConfig {
                points_per_second,
                max_points: DEFAULT_MAX_WAVEFORM_POINTS,
            },
            cancel,
        )?;
        if wf.peaks.is_empty() {
            return Ok(Vec::new());
        }

        let thresh_lin = 10.0_f32.powf(config.threshold_dbfs.min(0.0) / 20.0);
        let bucket_us = 1_000_000_u64 / u64::from(points_per_second);
        let mut segments = Vec::new();
        let mut open_start: Option<u64> = None;

        for (idx, peak) in wf.peaks.iter().enumerate() {
            let t_us = (idx as u64).saturating_mul(bucket_us);
            if peak.rms <= thresh_lin {
                if open_start.is_none() {
                    open_start = Some(t_us);
                }
            } else if let Some(start_us) = open_start.take() {
                let dur = t_us.saturating_sub(start_us);
                if dur >= config.min_duration_us {
                    segments.push(SilenceSegment {
                        start_us,
                        end_us: t_us,
                        duration_us: dur,
                    });
                }
            }
        }

        if let Some(start_us) = open_start {
            let end_us = wf.duration_us.max(start_us);
            let dur = end_us.saturating_sub(start_us);
            if dur >= config.min_duration_us {
                segments.push(SilenceSegment {
                    start_us,
                    end_us,
                    duration_us: dur,
                });
            }
        }

        Ok(segments)
    }
}

fn sample_luma_grid(vf: &VideoFrame, grid_w: usize, grid_h: usize) -> Option<Vec<u8>> {
    let width = vf.width as usize;
    let height = vf.height as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let plane = vf.buffer.plane(0)?;
    let stride = plane.stride();
    let data = plane.data();
    let gw = grid_w.min(width).max(1);
    let gh = grid_h.min(height).max(1);
    let mut out = Vec::with_capacity(gw * gh);

    for gy in 0..gh {
        let sy = (gy * height) / gh;
        let row = data.get(sy.checked_mul(stride)?..)?;
        for gx in 0..gw {
            let sx = (gx * width) / gw;
            let luma = match vf.format {
                PixelFormat::Yuv420p => *row.get(sx)?,
                PixelFormat::Rgba8 => {
                    let off = sx * 4;
                    let red = f32::from(*row.get(off)?);
                    let green = f32::from(*row.get(off + 1)?);
                    let blue = f32::from(*row.get(off + 2)?);
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let luma_val = (0.2126 * red + 0.7152 * green + 0.0722 * blue)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    luma_val
                }
                _ => return None,
            };
            out.push(luma);
        }
    }
    Some(out)
}

#[allow(clippy::cast_precision_loss)]
fn normalized_mad(a: &[u8], b: &[u8]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let sum: u64 = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| u64::from(x.abs_diff(y)))
        .sum();
    (sum as f32) / (a.len() as f32 * 255.0)
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;
    use std::io::Cursor;

    use media_audio::ChannelLayout;
    use media_core::FrameInfo;
    use media_io::MemorySource;

    use super::*;
    use crate::export::{ExportConfig, ExportSession};

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::cast_possible_truncation
    )]
    fn build_synthetic_mp4(width: u32, height: u32, frames: i64) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        let cfg = ExportConfig::new(width, height, 30, 1);
        let mut session = ExportSession::new(&mut cursor, cfg).expect("export");
        let v_tb = TimeBase::new(1, 30).expect("v_tb");
        let a_tb = TimeBase::new(1, 48_000).expect("a_tb");

        for i in 0..frames {
            let mut v_info = FrameInfo::new(v_tb);
            v_info.pts = Some(i);
            v_info.duration = Some(1);
            let mut vf =
                VideoFrame::allocate(width, height, PixelFormat::Yuv420p, v_info).expect("vf");
            let luma = if i < frames / 2 { 32_u8 } else { 220_u8 };
            if let Some(y) = vf.buffer.planes_mut().get_mut(0) {
                y.data_mut().fill(luma);
            }
            for idx in 1..=2 {
                if let Some(uv) = vf.buffer.planes_mut().get_mut(idx) {
                    uv.data_mut().fill(128_u8);
                }
            }
            session.push_video(&vf, None).expect("push_video");

            // 1600 stereo samples per 30fps frame (48000 / 30)
            let mut a_info = FrameInfo::new(a_tb);
            a_info.pts = Some(i * 1600);
            a_info.duration = Some(1600);
            let mut af = AudioFrame::allocate(
                48_000,
                ChannelLayout::Stereo,
                SampleFormat::I16,
                SampleLayout::Interleaved,
                1600,
                a_info,
            )
            .expect("af");
            let amp = if i < frames / 2 { 0.1_f32 } else { 0.8_f32 };
            if let Some(plane) = af.buffer.planes_mut().get_mut(0) {
                for s in 0..1600 {
                    let phase = 2.0 * PI * 440.0 * ((i * 1600 + s as i64) as f32) / 48_000.0;
                    let sample = (phase.sin() * amp * 32767.0).round() as i16;
                    let bytes = sample.to_ne_bytes();
                    let off = s * 4;
                    plane[off] = bytes[0];
                    plane[off + 1] = bytes[1];
                    plane[off + 2] = bytes[0];
                    plane[off + 3] = bytes[1];
                }
            }
            session.push_audio(&af, None).expect("push_audio");
        }

        session.finish(None).expect("finish");
        cursor.into_inner()
    }

    #[test]
    fn extract_thumbnail_strip_keyframe_and_adaptive_produce_rgba_tiles() {
        let mp4 = build_synthetic_mp4(64, 48, 30);
        let mut session =
            MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4)).expect("open");

        let mut cfg = ThumbnailConfig::uniform(1_000_000, 4, 32, 32);
        cfg.seek_mode = ThumbnailSeekMode::Adaptive;
        let strip = session
            .extract_thumbnail_strip(&cfg, None)
            .expect("thumbnail strip");
        assert_eq!(strip.len(), 4);
        for item in &strip {
            assert_eq!(item.frame.format, PixelFormat::Rgba8);
            assert_eq!(item.frame.width, 32);
            assert_eq!(item.frame.height, 32);
        }
        let early_r = strip[0].frame.buffer.plane(0).expect("plane").data()[0];
        let late_r = strip[3].frame.buffer.plane(0).expect("plane").data()[0];
        assert!(
            late_r > early_r + 100,
            "expected distinct early vs late tile brightness, got early={early_r} late={late_r}"
        );
    }

    #[test]
    fn extract_thumbnail_strip_respects_cancellation_and_invalid_dims() {
        let mp4 = build_synthetic_mp4(32, 32, 10);
        let mut session =
            MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4)).expect("open");

        let bad_cfg = ThumbnailConfig::uniform(300_000, 2, 0, 32);
        assert!(session.extract_thumbnail_strip(&bad_cfg, None).is_err());

        let cancel = CancellationToken::new();
        cancel.cancel();
        let cfg = ThumbnailConfig::uniform(300_000, 4, 16, 16);
        let strip = session
            .extract_thumbnail_strip(&cfg, Some(&cancel))
            .expect("cancelled");
        assert!(strip.is_empty());
    }

    #[test]
    fn extract_waveform_streams_peaks_and_rms_accurately() {
        let mp4 = build_synthetic_mp4(32, 32, 30);
        let mut session =
            MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4)).expect("open");

        let wf = session
            .extract_waveform(
                WaveformConfig {
                    points_per_second: 50,
                    max_points: 10_000,
                },
                None,
            )
            .expect("waveform");

        assert_eq!(wf.points_per_second, 50);
        assert_eq!(wf.sample_rate, 48_000);
        assert!(
            wf.peaks.len() >= 45,
            "expected ~50 buckets, got {}",
            wf.peaks.len()
        );

        let first_rms: f32 = wf.peaks[5..15].iter().map(|p| p.rms).sum::<f32>() / 10.0;
        let last_rms: f32 = wf.peaks[35..45].iter().map(|p| p.rms).sum::<f32>() / 10.0;
        assert!(
            last_rms > first_rms * 3.0,
            "expected louder second half RMS, got first={first_rms} last={last_rms}"
        );
        for p in &wf.peaks {
            assert!(p.min <= p.max);
            assert!(p.rms >= 0.0 && p.rms <= 1.0);
        }
    }

    #[test]
    fn detect_scene_cuts_finds_midpoint_luma_jump() {
        let mp4 = build_synthetic_mp4(32, 32, 30);
        let mut session =
            MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4)).expect("open");
        let cuts = session
            .detect_scene_cuts(SceneCutConfig::default(), None)
            .expect("scene cuts");
        assert_eq!(cuts.len(), 1, "expected 1 scene cut, got {cuts:?}");
        assert!(
            (cuts[0].pts_us - 500_000).abs() <= 50_000,
            "expected cut near 500_000us, got {}",
            cuts[0].pts_us
        );
        assert!(cuts[0].score > 0.5);
    }

    #[test]
    fn detect_silence_reports_quiet_first_half_and_ignores_loud_second_half() {
        let mp4 = build_synthetic_mp4(32, 32, 30);
        let mut session =
            MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4)).expect("open");
        let silence = session
            .detect_silence(
                SilenceConfig {
                    threshold_dbfs: -15.0,
                    min_duration_us: 300_000,
                    window_ms: 50,
                },
                None,
            )
            .expect("silence");
        assert!(
            !silence.is_empty(),
            "expected quiet first half to register below -15 dBFS"
        );
        assert!(silence[0].duration_us >= 300_000);
    }
}

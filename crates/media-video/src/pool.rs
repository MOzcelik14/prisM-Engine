//! Bounded video frame buffer pooling for zero-churn decoding and rendering.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};

use media_core::{FrameInfo, Result};

use crate::color::{ColorRange, ColorSpace};
use crate::format::PixelFormat;
use crate::frame::VideoFrame;

/// Pool interface for recycling [`VideoFrame`] pixel allocations across decode/render cycles.
pub trait FramePool: Send + Sync {
    /// Acquires a [`VideoFrame`] matching `width`, `height`, and `format` with `info` attached.
    ///
    /// Implementations should reuse previously released backing buffers when available and
    /// fall back to [`VideoFrame::allocate`] on a cache miss.
    fn acquire(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        info: FrameInfo,
    ) -> Result<VideoFrame>;

    /// Returns a [`VideoFrame`] to the pool for future reuse.
    ///
    /// Pools may drop the frame if capacity or memory bounds would be exceeded.
    fn release(&self, frame: VideoFrame);
}

/// Snapshot of [`VideoFramePool`] allocation and reuse counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Number of `acquire` calls satisfied from pooled frames.
    pub hits: u64,
    /// Number of `acquire` calls that required fresh allocation.
    pub misses: u64,
    /// Number of frames accepted back into the pool via `release`.
    pub recycled: u64,
    /// Number of released frames dropped because pool bounds were reached.
    pub dropped: u64,
    /// Current number of frames cached in the pool.
    pub cached_frames: usize,
    /// Current total plane byte size of cached frames.
    pub cached_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PoolKey {
    width: u32,
    height: u32,
    format: PixelFormat,
}

#[derive(Debug, Default)]
struct PoolState {
    buckets: HashMap<PoolKey, Vec<VideoFrame>>,
    stats: PoolStats,
}

/// Thread-safe, bounded [`FramePool`] implementation keyed by `(width, height, format)`.
#[derive(Debug)]
pub struct VideoFramePool {
    max_frames_per_bucket: usize,
    max_total_bytes: usize,
    state: Mutex<PoolState>,
}

impl Default for VideoFramePool {
    fn default() -> Self {
        // Default: up to 8 frames per format/resolution bucket, 256 MiB total ceiling.
        Self::new(8, 256 * 1024 * 1024)
    }
}

impl VideoFramePool {
    /// Creates a new bounded `VideoFramePool`.
    ///
    /// - `max_frames_per_bucket`: maximum cached frames per `(width, height, format)` key.
    /// - `max_total_bytes`: hard ceiling on total cached plane bytes across all buckets.
    pub fn new(max_frames_per_bucket: usize, max_total_bytes: usize) -> Self {
        Self {
            max_frames_per_bucket,
            max_total_bytes,
            state: Mutex::new(PoolState::default()),
        }
    }

    /// Acquires a [`PooledVideoFrame`] RAII guard backed by `pool` that automatically
    /// returns the frame when dropped.
    pub fn acquire_guarded(
        pool: &Arc<Self>,
        width: u32,
        height: u32,
        format: PixelFormat,
        info: FrameInfo,
    ) -> Result<PooledVideoFrame> {
        let frame = pool.acquire(width, height, format, info)?;
        Ok(PooledVideoFrame {
            frame: Some(frame),
            pool: Arc::clone(pool),
        })
    }

    /// Returns a snapshot of current pool statistics.
    pub fn stats(&self) -> PoolStats {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.stats
    }

    /// Clears all cached frames from the pool, releasing their memory immediately.
    pub fn clear(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.buckets.clear();
        state.stats.cached_frames = 0;
        state.stats.cached_bytes = 0;
    }

    fn frame_byte_size(frame: &VideoFrame) -> usize {
        frame
            .buffer
            .planes()
            .iter()
            .map(|plane| plane.data().len())
            .sum()
    }
}

impl FramePool for VideoFramePool {
    fn acquire(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
        info: FrameInfo,
    ) -> Result<VideoFrame> {
        let key = PoolKey {
            width,
            height,
            format,
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let popped = state.buckets.get_mut(&key).and_then(Vec::pop);
        if let Some(mut frame) = popped {
            let bytes = Self::frame_byte_size(&frame);
            state.stats.hits = state.stats.hits.saturating_add(1);
            state.stats.cached_frames = state.stats.cached_frames.saturating_sub(1);
            state.stats.cached_bytes = state.stats.cached_bytes.saturating_sub(bytes);
            drop(state);

            frame.info = info;
            frame.color_space = ColorSpace::Unspecified;
            frame.color_range = ColorRange::Unspecified;
            return Ok(frame);
        }

        state.stats.misses = state.stats.misses.saturating_add(1);
        drop(state);
        VideoFrame::allocate(width, height, format, info)
    }

    fn release(&self, frame: VideoFrame) {
        let bytes = Self::frame_byte_size(&frame);
        let key = PoolKey {
            width: frame.width,
            height: frame.height,
            format: frame.format,
        };

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let bucket_len = state.buckets.get(&key).map_or(0, Vec::len);
        let fits_bytes = state
            .stats
            .cached_bytes
            .checked_add(bytes)
            .is_some_and(|total| total <= self.max_total_bytes);

        if self.max_frames_per_bucket == 0
            || bucket_len >= self.max_frames_per_bucket
            || !fits_bytes
        {
            state.stats.dropped = state.stats.dropped.saturating_add(1);
            return;
        }

        state.buckets.entry(key).or_default().push(frame);
        state.stats.recycled = state.stats.recycled.saturating_add(1);
        state.stats.cached_frames = state.stats.cached_frames.saturating_add(1);
        state.stats.cached_bytes = state.stats.cached_bytes.saturating_add(bytes);
    }
}

/// RAII wrapper around a [`VideoFrame`] that returns it to its [`VideoFramePool`] on drop.
#[derive(Debug)]
pub struct PooledVideoFrame {
    frame: Option<VideoFrame>,
    pool: Arc<VideoFramePool>,
}

impl PooledVideoFrame {
    /// Detaches the inner [`VideoFrame`] without returning it to the pool.
    pub fn into_inner(mut self) -> VideoFrame {
        self.frame
            .take()
            .expect("PooledVideoFrame always holds a frame before drop")
    }
}

impl Deref for PooledVideoFrame {
    type Target = VideoFrame;

    fn deref(&self) -> &Self::Target {
        self.frame
            .as_ref()
            .expect("PooledVideoFrame always holds a frame before drop")
    }
}

impl DerefMut for PooledVideoFrame {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.frame
            .as_mut()
            .expect("PooledVideoFrame always holds a frame before drop")
    }
}

impl Drop for PooledVideoFrame {
    fn drop(&mut self) {
        if let Some(frame) = self.frame.take() {
            self.pool.release(frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use media_core::{FrameInfo, TimeBase};

    use super::{FramePool, PooledVideoFrame, VideoFramePool};
    use crate::PixelFormat;

    fn test_info() -> FrameInfo {
        FrameInfo::new(TimeBase::MICROSECONDS)
    }

    #[test]
    fn pool_reuses_released_frames_without_reallocating() {
        let pool = VideoFramePool::new(4, 1024 * 1024);

        let f1 = pool
            .acquire(64, 64, PixelFormat::Yuv420p, test_info())
            .expect("allocate f1");
        let ptr_y1 = f1.buffer.plane(0).expect("y plane").data().as_ptr();
        pool.release(f1);

        let f2 = pool
            .acquire(64, 64, PixelFormat::Yuv420p, test_info())
            .expect("reuse f2");
        let ptr_y2 = f2.buffer.plane(0).expect("y plane").data().as_ptr();

        assert_eq!(ptr_y1, ptr_y2, "expected exact same plane allocation");
        let stats = pool.stats();
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.recycled, 1);
        assert_eq!(stats.cached_frames, 0);
        assert_eq!(stats.cached_bytes, 0);
    }

    #[test]
    fn pool_enforces_bucket_and_byte_limits() {
        // 16x16 Rgba8 = 1024 bytes per frame; max_bytes = 2048 -> at most 2 frames cached.
        let pool = VideoFramePool::new(4, 2048);
        let a = pool
            .acquire(16, 16, PixelFormat::Rgba8, test_info())
            .expect("a");
        let b = pool
            .acquire(16, 16, PixelFormat::Rgba8, test_info())
            .expect("b");
        let c = pool
            .acquire(16, 16, PixelFormat::Rgba8, test_info())
            .expect("c");

        pool.release(a);
        pool.release(b);
        pool.release(c);

        let stats = pool.stats();
        assert_eq!(stats.recycled, 2);
        assert_eq!(stats.dropped, 1);
        assert_eq!(stats.cached_frames, 2);
        assert_eq!(stats.cached_bytes, 2048);

        pool.clear();
        assert_eq!(pool.stats().cached_frames, 0);
        assert_eq!(pool.stats().cached_bytes, 0);
    }

    #[test]
    fn pooled_video_frame_returns_on_drop_and_supports_into_inner() {
        let pool = Arc::new(VideoFramePool::default());
        {
            let mut guarded: PooledVideoFrame =
                VideoFramePool::acquire_guarded(&pool, 32, 32, PixelFormat::Gray8, test_info())
                    .expect("guarded");
            guarded.buffer.planes_mut()[0].data_mut()[0] = 42;
            assert_eq!(guarded.width, 32);
        }
        assert_eq!(pool.stats().cached_frames, 1);

        let detached =
            VideoFramePool::acquire_guarded(&pool, 32, 32, PixelFormat::Gray8, test_info())
                .expect("reacquire")
                .into_inner();
        assert_eq!(detached.buffer.plane(0).expect("plane").data()[0], 42);
        assert_eq!(pool.stats().cached_frames, 0);
    }
}

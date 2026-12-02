//! Video frame, pixel format, color space, and planar buffer infrastructure
//! for **prisM. Engine**.

pub mod color;
pub mod convert;
pub mod format;
pub mod frame;
pub mod handoff;
pub mod pool;
pub mod scale;

pub use color::{ColorRange, ColorSpace};
pub use convert::{yuv420p_to_rgba8, yuv420p_to_rgba8_into, yuv420p_to_rgba8_pooled};
pub use format::{ChromaSubsampling, PixelFormat};
pub use frame::{PixelBuffer, Plane, VideoFrame};
pub use handoff::{FrameUploadView, PlaneDescriptor};
pub use pool::{FramePool, PoolStats, PooledVideoFrame, VideoFramePool};
pub use scale::{
    ScaleAlgorithm, scale_video_frame, scale_video_frame_into, scale_video_frame_pooled,
};

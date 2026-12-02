//! Video planes, pixel buffers, and [`VideoFrame`].

use media_core::{FrameInfo, MediaError, Result};

use crate::color::{ColorRange, ColorSpace};
use crate::format::PixelFormat;

/// A single 2D image plane with explicit byte stride.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    data: Vec<u8>,
    stride: usize,
    row_bytes: usize,
    height: usize,
}

impl Plane {
    /// Creates a new plane after validating that `stride >= row_bytes` and
    /// `data.len() >= stride * height`.
    pub fn new(data: Vec<u8>, stride: usize, row_bytes: usize, height: usize) -> Result<Self> {
        if stride < row_bytes {
            return Err(MediaError::InvalidData(format!(
                "plane stride ({stride}) is smaller than row_bytes ({row_bytes})"
            )));
        }
        let required = stride
            .checked_mul(height)
            .ok_or_else(|| MediaError::InvalidData("plane byte size overflow".to_owned()))?;
        if data.len() < required {
            return Err(MediaError::BufferTooSmall {
                expected: required,
                actual: data.len(),
            });
        }
        Ok(Self {
            data,
            stride,
            row_bytes,
            height,
        })
    }

    /// Allocates a zero-initialized plane with `stride == row_bytes`.
    pub fn allocate(row_bytes: usize, height: usize) -> Result<Self> {
        let len = row_bytes
            .checked_mul(height)
            .ok_or_else(|| MediaError::InvalidData("plane byte size overflow".to_owned()))?;
        Self::new(vec![0_u8; len], row_bytes, row_bytes, height)
    }

    /// Returns the underlying byte slice.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Returns a mutable slice to the underlying plane bytes.
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Returns the stride (bytes between consecutive rows).
    pub const fn stride(&self) -> usize {
        self.stride
    }

    /// Returns the active bytes per row (without stride padding).
    pub const fn row_bytes(&self) -> usize {
        self.row_bytes
    }

    /// Returns the plane height in rows.
    pub const fn height(&self) -> usize {
        self.height
    }

    /// Returns a slice for row `y` containing `row_bytes` active bytes, or `None` if out of bounds.
    pub fn row(&self, y: usize) -> Option<&[u8]> {
        if y >= self.height {
            return None;
        }
        let start = y * self.stride;
        Some(&self.data[start..start + self.row_bytes])
    }

    /// Consumes the `Plane` and returns its backing `Vec<u8>` buffer for pooling/reuse.
    pub fn into_vec(self) -> Vec<u8> {
        self.data
    }

    /// Reduces the active height of this plane in-place without reallocating (`new_height <= height`).
    pub fn crop_height(&mut self, new_height: usize) {
        if new_height <= self.height {
            self.height = new_height;
        }
    }
}

/// Collection of image planes backing a [`VideoFrame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelBuffer {
    planes: Vec<Plane>,
}

impl PixelBuffer {
    /// Creates a `PixelBuffer` from validated planes.
    pub fn from_planes(planes: Vec<Plane>) -> Self {
        Self { planes }
    }

    /// Consumes the `PixelBuffer` and returns its owned planes for buffer recycling.
    pub fn into_planes(self) -> Vec<Plane> {
        self.planes
    }

    /// Returns all planes in this buffer.
    pub fn planes(&self) -> &[Plane] {
        &self.planes
    }

    /// Returns a mutable slice of all planes.
    pub fn planes_mut(&mut self) -> &mut [Plane] {
        &mut self.planes
    }

    /// Returns plane `index`, if present.
    pub fn plane(&self, index: usize) -> Option<&Plane> {
        self.planes.get(index)
    }
}

/// Decoded video frame with dimensions, pixel format, color metadata, and pixel buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    /// Timing and synchronization metadata.
    pub info: FrameInfo,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel format layout.
    pub format: PixelFormat,
    /// Color primaries / matrix metadata.
    pub color_space: ColorSpace,
    /// Quantization range.
    pub color_range: ColorRange,
    /// Backing pixel planes.
    pub buffer: PixelBuffer,
}

impl VideoFrame {
    /// Allocates a zero-initialized `VideoFrame` for the given dimensions and [`PixelFormat`].
    pub fn allocate(width: u32, height: u32, format: PixelFormat, info: FrameInfo) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(MediaError::InvalidDimensions { width, height });
        }
        let w =
            usize::try_from(width).map_err(|_| MediaError::InvalidDimensions { width, height })?;
        let h =
            usize::try_from(height).map_err(|_| MediaError::InvalidDimensions { width, height })?;

        let planes = match format {
            PixelFormat::Yuv420p => {
                let cw = w.div_ceil(2);
                let ch = h.div_ceil(2);
                vec![
                    Plane::allocate(w, h)?,
                    Plane::allocate(cw, ch)?,
                    Plane::allocate(cw, ch)?,
                ]
            }
            PixelFormat::Nv12 => {
                let cw_bytes = w
                    .div_ceil(2)
                    .checked_mul(2)
                    .ok_or(MediaError::InvalidDimensions { width, height })?;
                let ch = h.div_ceil(2);
                vec![Plane::allocate(w, h)?, Plane::allocate(cw_bytes, ch)?]
            }
            PixelFormat::Rgb24 => {
                let row = w
                    .checked_mul(3)
                    .ok_or(MediaError::InvalidDimensions { width, height })?;
                vec![Plane::allocate(row, h)?]
            }
            PixelFormat::Rgba8 => {
                let row = w
                    .checked_mul(4)
                    .ok_or(MediaError::InvalidDimensions { width, height })?;
                vec![Plane::allocate(row, h)?]
            }
            PixelFormat::Gray8 => vec![Plane::allocate(w, h)?],
        };

        Ok(Self {
            info,
            width,
            height,
            format,
            color_space: ColorSpace::Unspecified,
            color_range: ColorRange::Unspecified,
            buffer: PixelBuffer::from_planes(planes),
        })
    }
}

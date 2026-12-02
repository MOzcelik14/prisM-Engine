//! Zero-copy GPU texture upload descriptors for [`VideoFrame`].

use crate::color::{ColorRange, ColorSpace};
use crate::format::PixelFormat;
use crate::frame::{Plane, VideoFrame};

/// Borrowed, zero-copy view of a single video plane ready for GPU staging/texture upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneDescriptor<'a> {
    /// Zero-based plane index (`0 = Y/RGBA`, `1 = U/UV`, `2 = V`).
    pub plane_index: usize,
    /// Active pixel bytes per row (excluding stride padding).
    pub row_bytes: usize,
    /// Byte stride between consecutive rows in `data`.
    pub stride: usize,
    /// Number of rows in this plane.
    pub height: usize,
    /// Borrowed slice of the underlying plane memory (`len >= stride * height`).
    pub data: &'a [u8],
}

impl<'a> PlaneDescriptor<'a> {
    /// Creates a [`PlaneDescriptor`] borrowing `plane` at `plane_index` without copying.
    pub fn from_plane(plane_index: usize, plane: &'a Plane) -> Self {
        Self {
            plane_index,
            row_bytes: plane.row_bytes(),
            stride: plane.stride(),
            height: plane.height(),
            data: plane.data(),
        }
    }

    /// Returns `true` when rows are tightly packed (`stride == row_bytes`), allowing
    /// single-call contiguous GPU texture uploads.
    pub const fn is_tightly_packed(&self) -> bool {
        self.stride == self.row_bytes
    }
}

/// Zero-copy borrowed descriptor of a [`VideoFrame`] for GPU upload (`wgpu`, Vulkan, Metal).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameUploadView<'a> {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel format layout.
    pub format: PixelFormat,
    /// Color matrix / primaries metadata.
    pub color_space: ColorSpace,
    /// Quantization range.
    pub color_range: ColorRange,
    /// Zero-copy plane descriptors.
    pub planes: Vec<PlaneDescriptor<'a>>,
}

impl VideoFrame {
    /// Returns a zero-copy [`FrameUploadView`] borrowing all pixel planes of this frame
    /// for direct GPU texture upload.
    pub fn as_upload_view(&self) -> FrameUploadView<'_> {
        let planes = self
            .buffer
            .planes()
            .iter()
            .enumerate()
            .map(|(idx, plane)| PlaneDescriptor::from_plane(idx, plane))
            .collect();
        FrameUploadView {
            width: self.width,
            height: self.height,
            format: self.format,
            color_space: self.color_space,
            color_range: self.color_range,
            planes,
        }
    }
}

#[cfg(test)]
mod tests {
    use media_core::{FrameInfo, TimeBase};

    use crate::{PixelFormat, VideoFrame};

    #[test]
    fn upload_view_borrows_planes_with_zero_copy() {
        let frame = VideoFrame::allocate(
            64,
            36,
            PixelFormat::Yuv420p,
            FrameInfo::new(TimeBase::MICROSECONDS),
        )
        .expect("alloc");
        let view = frame.as_upload_view();

        assert_eq!(view.width, 64);
        assert_eq!(view.height, 36);
        assert_eq!(view.format, PixelFormat::Yuv420p);
        assert_eq!(view.planes.len(), 3);

        assert!(std::ptr::eq(
            view.planes[0].data.as_ptr(),
            frame.buffer.plane(0).expect("y").data().as_ptr()
        ));
        assert!(view.planes[0].is_tightly_packed());
        assert_eq!(view.planes[0].row_bytes, 64);
        assert_eq!(view.planes[0].height, 36);
        assert_eq!(view.planes[1].row_bytes, 32);
        assert_eq!(view.planes[1].height, 18);
    }
}

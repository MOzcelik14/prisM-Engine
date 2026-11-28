//! Pixel formats and chroma subsampling descriptors.

/// Chroma subsampling layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromaSubsampling {
    /// 4:2:0 subsampling (half horizontal and vertical chroma resolution).
    Yuv420,
    /// 4:2:2 subsampling (half horizontal chroma resolution).
    Yuv422,
    /// 4:4:4 subsampling (full chroma resolution).
    Yuv444,
    /// Luma-only monochrome.
    Monochrome,
    /// Non-subsampled RGB/RGBA layout.
    None,
}

/// Pixel memory layout supported by video frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 8-bit planar YUV 4:2:0 (`Y`, `U`, `V` planes). Primary H.264 8-bit 4:2:0 target.
    Yuv420p,
    /// 8-bit semi-planar YUV 4:2:0 (`Y` plane + interleaved `UV` plane).
    Nv12,
    /// 8-bit packed RGB (3 bytes per pixel).
    Rgb24,
    /// 8-bit packed RGBA (4 bytes per pixel).
    Rgba8,
    /// 8-bit single-plane grayscale.
    Gray8,
}

impl PixelFormat {
    /// Returns the number of planes used by this pixel format.
    pub const fn plane_count(self) -> usize {
        match self {
            Self::Yuv420p => 3,
            Self::Nv12 => 2,
            Self::Rgb24 | Self::Rgba8 | Self::Gray8 => 1,
        }
    }

    /// Returns the chroma subsampling scheme for this pixel format.
    pub const fn subsampling(self) -> ChromaSubsampling {
        match self {
            Self::Yuv420p | Self::Nv12 => ChromaSubsampling::Yuv420,
            Self::Gray8 => ChromaSubsampling::Monochrome,
            Self::Rgb24 | Self::Rgba8 => ChromaSubsampling::None,
        }
    }
}

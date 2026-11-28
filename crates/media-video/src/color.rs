//! Color space and quantization range metadata.

/// Color primaries and YCbCr matrix standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorSpace {
    /// Unspecified color space.
    #[default]
    Unspecified,
    /// ITU-R BT.601 (SDTV).
    Bt601,
    /// ITU-R BT.709 (HDTV / standard H.264).
    Bt709,
    /// ITU-R BT.2020 (UHDTV).
    Bt2020,
    /// Standard RGB.
    Srgb,
}

/// Sample value quantization range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorRange {
    /// Unspecified range.
    #[default]
    Unspecified,
    /// Studio / broadcast / TV range (e.g., 16..=235 for 8-bit luma).
    Limited,
    /// Full / PC range (0..=255 for 8-bit).
    Full,
}

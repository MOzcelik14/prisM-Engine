//! Pixel format and color space conversions.

use media_core::{MediaError, Result};

use crate::color::{ColorRange, ColorSpace};
use crate::format::PixelFormat;
use crate::frame::VideoFrame;

/// Converts a [`PixelFormat::Yuv420p`] video frame into [`PixelFormat::Rgba8`].
///
/// Respects `frame.color_space` (`Bt601` / `Bt709` / `Bt2020`, defaulting to `Bt709` when
/// unspecified) and `frame.color_range` (`Limited` / `Full`, defaulting to
/// `Limited` when unspecified). Handles both even and odd frame dimensions.
pub fn yuv420p_to_rgba8(frame: &VideoFrame) -> Result<VideoFrame> {
    if frame.format != PixelFormat::Yuv420p {
        return Err(MediaError::UnsupportedFormat(format!(
            "yuv420p_to_rgba8 expected Yuv420p, got {:?}",
            frame.format
        )));
    }

    let y_plane = frame
        .buffer
        .plane(0)
        .ok_or_else(|| MediaError::InvalidData("missing Y plane".to_owned()))?;
    let u_plane = frame
        .buffer
        .plane(1)
        .ok_or_else(|| MediaError::InvalidData("missing U plane".to_owned()))?;
    let v_plane = frame
        .buffer
        .plane(2)
        .ok_or_else(|| MediaError::InvalidData("missing V plane".to_owned()))?;

    let mut out = VideoFrame::allocate(frame.width, frame.height, PixelFormat::Rgba8, frame.info)?;
    out.color_space = ColorSpace::Srgb;
    out.color_range = ColorRange::Full;

    let width = frame.width as usize;
    let height = frame.height as usize;

    let coeffs = ColorCoeffs::from_metadata(frame.color_space, frame.color_range);

    let dst_plane = out
        .buffer
        .planes_mut()
        .get_mut(0)
        .ok_or_else(|| MediaError::InvalidData("missing RGBA destination plane".to_owned()))?;
    let dst_stride = dst_plane.stride();
    let dst_data = dst_plane.data_mut();

    for row in 0..height {
        let y_row = y_plane
            .row(row)
            .ok_or_else(|| MediaError::InvalidData("Y plane height mismatch".to_owned()))?;
        let u_row = u_plane
            .row(row / 2)
            .ok_or_else(|| MediaError::InvalidData("U plane height mismatch".to_owned()))?;
        let v_row = v_plane
            .row(row / 2)
            .ok_or_else(|| MediaError::InvalidData("V plane height mismatch".to_owned()))?;

        let dst_row = &mut dst_data[row * dst_stride..row * dst_stride + width * 4];

        for col in 0..width {
            let y_val = i32::from(y_row[col]);
            let u_val = i32::from(u_row[col / 2]);
            let v_val = i32::from(v_row[col / 2]);

            let (red, green, blue) = coeffs.yuv_to_rgb(y_val, u_val, v_val);
            let px = col * 4;
            dst_row[px] = red;
            dst_row[px + 1] = green;
            dst_row[px + 2] = blue;
            dst_row[px + 3] = 255;
        }
    }

    Ok(out)
}

#[derive(Clone, Copy)]
struct ColorCoeffs {
    y_offset: i32,
    y_scale: i32,
    cr_to_r: i32,
    cb_to_g: i32,
    cr_to_g: i32,
    cb_to_b: i32,
}

impl ColorCoeffs {
    /// Fixed-point 10-bit scale (`1 << 10 = 1024`).
    const fn from_metadata(space: ColorSpace, range: ColorRange) -> Self {
        let is_full = matches!(range, ColorRange::Full);

        match (space, is_full) {
            // BT.601 Limited (16..235 luma, 16..240 chroma)
            (ColorSpace::Bt601, false) => Self {
                y_offset: 16,
                y_scale: 1192, // 255/219 * 1024
                cr_to_r: 1634, // 1.596 * 1024
                cb_to_g: -401, // -0.391 * 1024
                cr_to_g: -833, // -0.813 * 1024
                cb_to_b: 2066, // 2.018 * 1024
            },
            // BT.601 Full (0..255)
            (ColorSpace::Bt601, true) => Self {
                y_offset: 0,
                y_scale: 1024,
                cr_to_r: 1436, // 1.402 * 1024
                cb_to_g: -352, // -0.344136 * 1024
                cr_to_g: -731, // -0.714136 * 1024
                cb_to_b: 1815, // 1.772 * 1024
            },
            // BT.2020 Limited (16..235 luma, 16..240 chroma)
            (ColorSpace::Bt2020, false) => Self {
                y_offset: 16,
                y_scale: 1192, // 255/219 * 1024
                cr_to_r: 1719, // 1.6787 * 1024
                cb_to_g: -192, // -0.1873 * 1024
                cr_to_g: -666, // -0.6504 * 1024
                cb_to_b: 2193, // 2.1418 * 1024
            },
            // BT.2020 Full (0..255)
            (ColorSpace::Bt2020, true) => Self {
                y_offset: 0,
                y_scale: 1024,
                cr_to_r: 1510, // 1.4746 * 1024
                cb_to_g: -168, // -0.1645 * 1024
                cr_to_g: -585, // -0.5714 * 1024
                cb_to_b: 1927, // 1.8814 * 1024
            },
            // BT.709 Limited (default for HD / Unspecified)
            (_, false) => Self {
                y_offset: 16,
                y_scale: 1192, // 255/219 * 1024
                cr_to_r: 1836, // 1.7927 * 1024
                cb_to_g: -218, // -0.2132 * 1024
                cr_to_g: -546, // -0.5329 * 1024
                cb_to_b: 2163, // 2.1124 * 1024
            },
            // BT.709 Full
            (_, true) => Self {
                y_offset: 0,
                y_scale: 1024,
                cr_to_r: 1613, // 1.5748 * 1024
                cb_to_g: -192, // -0.1873 * 1024
                cr_to_g: -479, // -0.4681 * 1024
                cb_to_b: 1900, // 1.8556 * 1024
            },
        }
    }

    #[inline]
    fn yuv_to_rgb(self, luma: i32, chroma_u: i32, chroma_v: i32) -> (u8, u8, u8) {
        let cy = (luma - self.y_offset) * self.y_scale;
        let cb = chroma_u - 128;
        let cr = chroma_v - 128;

        let red = (cy + self.cr_to_r * cr + 512) >> 10;
        let green = (cy + self.cb_to_g * cb + self.cr_to_g * cr + 512) >> 10;
        let blue = (cy + self.cb_to_b * cb + 512) >> 10;

        (clamp_u8(red), clamp_u8(green), clamp_u8(blue))
    }
}

#[inline]
fn clamp_u8(val: i32) -> u8 {
    u8::try_from(val.clamp(0, 255)).unwrap_or(0)
}

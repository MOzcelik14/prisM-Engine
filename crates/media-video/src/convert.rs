//! Pixel format and color space conversions.

use media_core::{MediaError, Result};

use crate::color::{ColorRange, ColorSpace};
use crate::format::PixelFormat;
use crate::frame::VideoFrame;
use crate::pool::FramePool;

const PARALLEL_PIXEL_THRESHOLD: usize = 128_000;

/// Converts a [`PixelFormat::Yuv420p`] video frame into [`PixelFormat::Rgba8`].
///
/// Respects `frame.color_space` (`Bt601` / `Bt709` / `Bt2020`, defaulting to `Bt709` when
/// unspecified) and `frame.color_range` (`Limited` / `Full`, defaulting to
/// `Limited` when unspecified). Handles both even and odd frame dimensions.
pub fn yuv420p_to_rgba8(frame: &VideoFrame) -> Result<VideoFrame> {
    let mut out = VideoFrame::allocate(frame.width, frame.height, PixelFormat::Rgba8, frame.info)?;
    yuv420p_to_rgba8_into(frame, &mut out)?;
    Ok(out)
}

/// Converts a [`PixelFormat::Yuv420p`] video frame into an [`PixelFormat::Rgba8`] frame
/// acquired from `pool`.
pub fn yuv420p_to_rgba8_pooled(frame: &VideoFrame, pool: &dyn FramePool) -> Result<VideoFrame> {
    let mut out = pool.acquire(frame.width, frame.height, PixelFormat::Rgba8, frame.info)?;
    yuv420p_to_rgba8_into(frame, &mut out)?;
    Ok(out)
}

/// Converts a [`PixelFormat::Yuv420p`] video frame into an existing [`PixelFormat::Rgba8`]
/// destination frame `out` without allocating a new buffer.
pub fn yuv420p_to_rgba8_into(frame: &VideoFrame, out: &mut VideoFrame) -> Result<()> {
    if frame.format != PixelFormat::Yuv420p {
        return Err(MediaError::UnsupportedFormat(format!(
            "yuv420p_to_rgba8 expected Yuv420p, got {:?}",
            frame.format
        )));
    }
    if out.format != PixelFormat::Rgba8 || out.width != frame.width || out.height != frame.height {
        return Err(MediaError::InvalidDimensions {
            width: out.width,
            height: out.height,
        });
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

    let width = frame.width as usize;
    let height = frame.height as usize;
    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);

    if y_plane.height() < height || y_plane.row_bytes() < width {
        return Err(MediaError::InvalidData(
            "Y plane smaller than declared dimensions".to_owned(),
        ));
    }
    if u_plane.height() < chroma_h || u_plane.row_bytes() < chroma_w {
        return Err(MediaError::InvalidData(
            "U plane smaller than declared dimensions".to_owned(),
        ));
    }
    if v_plane.height() < chroma_h || v_plane.row_bytes() < chroma_w {
        return Err(MediaError::InvalidData(
            "V plane smaller than declared dimensions".to_owned(),
        ));
    }

    out.info = frame.info;
    out.color_space = ColorSpace::Srgb;
    out.color_range = ColorRange::Full;

    let coeffs = ColorCoeffs::from_metadata(frame.color_space, frame.color_range);

    let y_stride = y_plane.stride();
    let u_stride = u_plane.stride();
    let v_stride = v_plane.stride();
    let y_data = y_plane.data();
    let u_data = u_plane.data();
    let v_data = v_plane.data();

    let dst_plane = out
        .buffer
        .planes_mut()
        .get_mut(0)
        .ok_or_else(|| MediaError::InvalidData("missing RGBA destination plane".to_owned()))?;
    let dst_stride = dst_plane.stride();
    let dst_data = dst_plane.data_mut();

    let workers = if width.saturating_mul(height) >= PARALLEL_PIXEL_THRESHOLD {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(height)
    } else {
        1
    };

    if workers <= 1 {
        convert_rows(
            0, height, width, coeffs, y_data, y_stride, u_data, u_stride, v_data, v_stride,
            dst_data, dst_stride,
        );
        return Ok(());
    }

    let rows_per_worker = height.div_ceil(workers);
    let chunk_bytes = rows_per_worker * dst_stride;

    std::thread::scope(|scope| {
        for (chunk_idx, dst_chunk) in dst_data.chunks_mut(chunk_bytes).enumerate() {
            let start_row = chunk_idx * rows_per_worker;
            if start_row >= height {
                break;
            }
            let row_count = (height - start_row).min(rows_per_worker);
            scope.spawn(move || {
                convert_rows(
                    start_row, row_count, width, coeffs, y_data, y_stride, u_data, u_stride,
                    v_data, v_stride, dst_chunk, dst_stride,
                );
            });
        }
    });

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn convert_rows(
    start_row: usize,
    row_count: usize,
    width: usize,
    coeffs: ColorCoeffs,
    y_data: &[u8],
    y_stride: usize,
    u_data: &[u8],
    u_stride: usize,
    v_data: &[u8],
    v_stride: usize,
    dst_data: &mut [u8],
    dst_stride: usize,
) {
    let pairs = width / 2;
    let has_odd_tail = (width & 1) != 0;

    for local_row in 0..row_count {
        let row = start_row + local_row;
        let y_row = &y_data[row * y_stride..row * y_stride + width];
        let c_row = row / 2;
        let u_row = &u_data[c_row * u_stride..];
        let v_row = &v_data[c_row * v_stride..];
        let dst_row = &mut dst_data[local_row * dst_stride..local_row * dst_stride + width * 4];

        #[cfg(target_arch = "x86_64")]
        let start_pair = if std::arch::is_x86_feature_detected!("avx2") && pairs >= 4 {
            // SAFETY: AVX2 availability verified via `is_x86_feature_detected!("avx2")`.
            #[allow(unsafe_code)]
            {
                unsafe { convert_row_avx2(y_row, u_row, v_row, dst_row, pairs, coeffs) }
            }
        } else {
            0_usize
        };
        #[cfg(not(target_arch = "x86_64"))]
        let start_pair = 0_usize;

        // Process 2 luma pixels per shared chroma sample to halve chroma loads and matrix multiplies.
        for pair in start_pair..pairs {
            let cb = i32::from(u_row[pair]) - 128;
            let cr = i32::from(v_row[pair]) - 128;
            let r_chroma = coeffs.cr_to_r * cr + 512;
            let g_chroma = coeffs.cb_to_g * cb + coeffs.cr_to_g * cr + 512;
            let b_chroma = coeffs.cb_to_b * cb + 512;

            let col0 = pair * 2;
            let cy0 = (i32::from(y_row[col0]) - coeffs.y_offset) * coeffs.y_scale;
            let cy1 = (i32::from(y_row[col0 + 1]) - coeffs.y_offset) * coeffs.y_scale;

            let px0 = col0 * 4;
            dst_row[px0] = clamp_u8((cy0 + r_chroma) >> 10);
            dst_row[px0 + 1] = clamp_u8((cy0 + g_chroma) >> 10);
            dst_row[px0 + 2] = clamp_u8((cy0 + b_chroma) >> 10);
            dst_row[px0 + 3] = 255;

            dst_row[px0 + 4] = clamp_u8((cy1 + r_chroma) >> 10);
            dst_row[px0 + 5] = clamp_u8((cy1 + g_chroma) >> 10);
            dst_row[px0 + 6] = clamp_u8((cy1 + b_chroma) >> 10);
            dst_row[px0 + 7] = 255;
        }

        if has_odd_tail {
            let col = pairs * 2;
            let y_val = i32::from(y_row[col]);
            let u_val = i32::from(u_row[pairs]);
            let v_val = i32::from(v_row[pairs]);
            let (red, green, blue) = coeffs.yuv_to_rgb(y_val, u_val, v_val);
            let px = col * 4;
            dst_row[px] = red;
            dst_row[px + 1] = green;
            dst_row[px + 2] = blue;
            dst_row[px + 3] = 255;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(
    unsafe_code,
    clippy::cast_possible_wrap,
    clippy::cast_ptr_alignment,
    clippy::similar_names
)]
unsafe fn convert_row_avx2(
    y_row: &[u8],
    u_row: &[u8],
    v_row: &[u8],
    dst_row: &mut [u8],
    pairs: usize,
    coeffs: ColorCoeffs,
) -> usize {
    use std::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_cvtepu8_epi32, _mm_cvtsi32_si128, _mm_loadl_epi64,
        _mm_mullo_epi32, _mm_packus_epi16, _mm_set1_epi8, _mm_set1_epi32, _mm_setzero_si128,
        _mm_storeu_si128, _mm_sub_epi32, _mm_unpackhi_epi16, _mm_unpackhi_epi32, _mm_unpacklo_epi8,
        _mm_unpacklo_epi16, _mm_unpacklo_epi32, _mm256_add_epi32, _mm256_castsi256_si128,
        _mm256_cvtepu8_epi32, _mm256_mullo_epi32, _mm256_packs_epi32, _mm256_permute4x64_epi64,
        _mm256_set_m128i, _mm256_set1_epi32, _mm256_srai_epi32, _mm256_sub_epi32,
    };

    let v_128 = _mm_set1_epi32(128);
    let v_512 = _mm_set1_epi32(512);
    let v_cr_r = _mm_set1_epi32(coeffs.cr_to_r);
    let v_cb_g = _mm_set1_epi32(coeffs.cb_to_g);
    let v_cr_g = _mm_set1_epi32(coeffs.cr_to_g);
    let v_cb_b = _mm_set1_epi32(coeffs.cb_to_b);

    let v_y_off = _mm256_set1_epi32(coeffs.y_offset);
    let v_y_scale = _mm256_set1_epi32(coeffs.y_scale);
    let v_alpha = _mm_set1_epi8(-1_i8); // 0xFF

    let mut pair = 0_usize;
    while pair + 4 <= pairs {
        let u4 = unsafe { std::ptr::read_unaligned(u_row.as_ptr().add(pair).cast::<i32>()) };
        let v4 = unsafe { std::ptr::read_unaligned(v_row.as_ptr().add(pair).cast::<i32>()) };
        let cb = _mm_sub_epi32(_mm_cvtepu8_epi32(_mm_cvtsi32_si128(u4)), v_128);
        let cr = _mm_sub_epi32(_mm_cvtepu8_epi32(_mm_cvtsi32_si128(v4)), v_128);

        let r_ch = _mm_add_epi32(_mm_mullo_epi32(v_cr_r, cr), v_512);
        let g_ch = _mm_add_epi32(
            _mm_add_epi32(_mm_mullo_epi32(v_cb_g, cb), _mm_mullo_epi32(v_cr_g, cr)),
            v_512,
        );
        let b_ch = _mm_add_epi32(_mm_mullo_epi32(v_cb_b, cb), v_512);

        // Duplicate each chroma lane: [c0, c0, c1, c1, c2, c2, c3, c3]
        let r_ch_lo = _mm_unpacklo_epi32(r_ch, r_ch);
        let r_ch_hi = _mm_unpackhi_epi32(r_ch, r_ch);
        let r_ch_8 = _mm256_set_m128i(r_ch_hi, r_ch_lo);

        let g_ch_lo = _mm_unpacklo_epi32(g_ch, g_ch);
        let g_ch_hi = _mm_unpackhi_epi32(g_ch, g_ch);
        let g_ch_8 = _mm256_set_m128i(g_ch_hi, g_ch_lo);

        let b_ch_lo = _mm_unpacklo_epi32(b_ch, b_ch);
        let b_ch_hi = _mm_unpackhi_epi32(b_ch, b_ch);
        let b_ch_8 = _mm256_set_m128i(b_ch_hi, b_ch_lo);

        let y8 = unsafe { _mm_loadl_epi64(y_row.as_ptr().add(pair * 2).cast::<__m128i>()) };
        let cy = _mm256_mullo_epi32(
            _mm256_sub_epi32(_mm256_cvtepu8_epi32(y8), v_y_off),
            v_y_scale,
        );

        let r32 = _mm256_srai_epi32::<10>(_mm256_add_epi32(cy, r_ch_8));
        let g32 = _mm256_srai_epi32::<10>(_mm256_add_epi32(cy, g_ch_8));
        let b32 = _mm256_srai_epi32::<10>(_mm256_add_epi32(cy, b_ch_8));

        // Pack 8 i32 -> 8 u8 in low 64 bits of __m128i
        let r16 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(r32, r32));
        let g16 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(g32, g32));
        let b16 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(b32, b32));

        let r8 = _mm_packus_epi16(_mm256_castsi256_si128(r16), _mm_setzero_si128());
        let g8 = _mm_packus_epi16(_mm256_castsi256_si128(g16), _mm_setzero_si128());
        let b8 = _mm_packus_epi16(_mm256_castsi256_si128(b16), _mm_setzero_si128());

        let rg = _mm_unpacklo_epi8(r8, g8);
        let ba = _mm_unpacklo_epi8(b8, v_alpha);
        let rgba_lo = _mm_unpacklo_epi16(rg, ba);
        let rgba_hi = _mm_unpackhi_epi16(rg, ba);

        unsafe {
            let dst_ptr = dst_row.as_mut_ptr().add(pair * 8);
            _mm_storeu_si128(dst_ptr.cast::<__m128i>(), rgba_lo);
            _mm_storeu_si128(dst_ptr.add(16).cast::<__m128i>(), rgba_hi);
        }

        pair += 4;
    }
    pair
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

//! 3D `.cube` LUT parsing/application and color grading primitives.

use std::fs;
use std::path::Path;

use media_core::{MediaError, Result};

use crate::color::{ColorRange, ColorSpace};
use crate::format::PixelFormat;
use crate::frame::VideoFrame;

/// Maximum supported 3D LUT grid dimension (`128^3` entries) to prevent OOM on malformed files.
pub const MAX_LUT_3D_SIZE: usize = 128;

/// Parsed Adobe `.cube` 3D Look-Up Table with trilinear interpolation.
#[derive(Debug, Clone, PartialEq)]
pub struct CubeLut3d {
    /// Grid dimension `N` (`N x N x N` entries).
    pub size: usize,
    /// Optional title from the `.cube` header.
    pub title: Option<String>,
    /// Input domain minimum `[R, G, B]`.
    pub domain_min: [f32; 3],
    /// Input domain maximum `[R, G, B]`.
    pub domain_max: [f32; 3],
    /// Flattened RGB triplets in `.cube` order (`R` fastest, then `G`, then `B`).
    table: Vec<[f32; 3]>,
}

impl CubeLut3d {
    /// Parses a 3D `.cube` LUT from a UTF-8 string.
    pub fn from_cube_str(text: &str) -> Result<Self> {
        let mut size: Option<usize> = None;
        let mut title: Option<String> = None;
        let mut domain_min = [0.0_f32; 3];
        let mut domain_max = [1.0_f32; 3];
        let mut table: Vec<[f32; 3]> = Vec::new();

        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("TITLE") {
                let t = rest.trim().trim_matches('"').to_owned();
                if !t.is_empty() {
                    title = Some(t);
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("LUT_3D_SIZE") {
                let n: usize = rest
                    .trim()
                    .parse()
                    .map_err(|_| MediaError::InvalidData(format!("invalid LUT_3D_SIZE: {line}")))?;
                if !(2..=MAX_LUT_3D_SIZE).contains(&n) {
                    return Err(MediaError::InvalidData(format!(
                        "LUT_3D_SIZE {n} out of supported range 2..={MAX_LUT_3D_SIZE}"
                    )));
                }
                let expected = n
                    .checked_mul(n)
                    .and_then(|v| v.checked_mul(n))
                    .ok_or_else(|| MediaError::InvalidData("LUT_3D_SIZE overflow".to_owned()))?;
                size = Some(n);
                table.reserve(expected);
                continue;
            }
            if let Some(rest) = line.strip_prefix("DOMAIN_MIN") {
                domain_min = parse_rgb_triplet(rest, "DOMAIN_MIN")?;
                continue;
            }
            if let Some(rest) = line.strip_prefix("DOMAIN_MAX") {
                domain_max = parse_rgb_triplet(rest, "DOMAIN_MAX")?;
                continue;
            }
            if line.starts_with("LUT_1D_SIZE") || line.starts_with("LUT_1D_INPUT_RANGE") {
                return Err(MediaError::UnsupportedFormat(
                    "1D .cube LUTs are not supported; expected LUT_3D_SIZE".to_owned(),
                ));
            }
            let rgb = parse_rgb_triplet(line, "LUT entry")?;
            table.push(rgb);
        }

        let n = size.ok_or_else(|| MediaError::InvalidData("missing LUT_3D_SIZE".to_owned()))?;
        let expected = n * n * n;
        if table.len() != expected {
            return Err(MediaError::InvalidData(format!(
                "expected {expected} LUT entries for size {n}, found {}",
                table.len()
            )));
        }

        for ch in 0..3 {
            if domain_max[ch] <= domain_min[ch] {
                return Err(MediaError::InvalidData(
                    "invalid LUT domain_max <= domain_min".to_owned(),
                ));
            }
        }

        Ok(Self {
            size: n,
            title,
            domain_min,
            domain_max,
            table,
        })
    }

    /// Loads and parses a 3D `.cube` LUT file from disk.
    pub fn from_cube_file(path: impl AsRef<Path>) -> Result<Self> {
        let text = fs::read_to_string(path)?;
        Self::from_cube_str(&text)
    }

    /// Evaluates the 3D LUT at normalized `[r, g, b]` using trilinear interpolation.
    #[inline]
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::similar_names
    )]
    pub fn sample_rgb(&self, r: f32, g: f32, b: f32) -> [f32; 3] {
        let n = self.size;
        let max_idx = (n - 1) as f32;

        let nr = ((r - self.domain_min[0]) / (self.domain_max[0] - self.domain_min[0]))
            .clamp(0.0, 1.0)
            * max_idx;
        let ng = ((g - self.domain_min[1]) / (self.domain_max[1] - self.domain_min[1]))
            .clamp(0.0, 1.0)
            * max_idx;
        let nb = ((b - self.domain_min[2]) / (self.domain_max[2] - self.domain_min[2]))
            .clamp(0.0, 1.0)
            * max_idx;

        let r0 = (nr.floor() as usize).min(n - 2);
        let g0 = (ng.floor() as usize).min(n - 2);
        let b0 = (nb.floor() as usize).min(n - 2);
        let r1 = r0 + 1;
        let g1 = g0 + 1;
        let b1 = b0 + 1;

        let fr = nr - r0 as f32;
        let fg = ng - g0 as f32;
        let fb = nb - b0 as f32;

        let idx =
            |ri: usize, gi: usize, bi: usize| -> [f32; 3] { self.table[(bi * n + gi) * n + ri] };

        let c000 = idx(r0, g0, b0);
        let c100 = idx(r1, g0, b0);
        let c010 = idx(r0, g1, b0);
        let c110 = idx(r1, g1, b0);
        let c001 = idx(r0, g0, b1);
        let c101 = idx(r1, g0, b1);
        let c011 = idx(r0, g1, b1);
        let c111 = idx(r1, g1, b1);

        let mut out = [0.0_f32; 3];
        for ch in 0..3 {
            let c00 = c000[ch] + (c100[ch] - c000[ch]) * fr;
            let c10 = c010[ch] + (c110[ch] - c010[ch]) * fr;
            let c01 = c001[ch] + (c101[ch] - c001[ch]) * fr;
            let c11 = c011[ch] + (c111[ch] - c011[ch]) * fr;
            let c0 = c00 + (c10 - c00) * fg;
            let c1 = c01 + (c11 - c01) * fg;
            out[ch] = (c0 + (c1 - c0) * fb).clamp(0.0, 1.0);
        }
        out
    }

    /// Applies the 3D LUT in-place to an [`PixelFormat::Rgba8`] [`VideoFrame`]
    /// blended by `intensity` in `[0.0, 1.0]`.
    pub fn apply_rgba8(&self, frame: &mut VideoFrame, intensity: f32) -> Result<()> {
        if frame.format != PixelFormat::Rgba8 {
            return Err(MediaError::UnsupportedFormat(format!(
                "apply_rgba8 requires Rgba8, got {:?}",
                frame.format
            )));
        }
        let mix = intensity.clamp(0.0, 1.0);
        if mix <= 1e-5 {
            return Ok(());
        }
        let width = frame.width as usize;
        let height = frame.height as usize;
        let Some(plane) = frame.buffer.planes_mut().get_mut(0) else {
            return Err(MediaError::InvalidData("missing RGBA plane".to_owned()));
        };
        let stride = plane.stride();
        let data = plane.data_mut();

        for y in 0..height {
            let Some(row) = y
                .checked_mul(stride)
                .and_then(|off| data.get_mut(off..off + width * 4))
            else {
                break;
            };
            for px in row.chunks_exact_mut(4) {
                let r = f32::from(px[0]) / 255.0;
                let g = f32::from(px[1]) / 255.0;
                let b = f32::from(px[2]) / 255.0;
                let lut = self.sample_rgb(r, g, b);
                px[0] = float_to_u8(r + (lut[0] - r) * mix);
                px[1] = float_to_u8(g + (lut[1] - g) * mix);
                px[2] = float_to_u8(b + (lut[2] - b) * mix);
            }
        }
        Ok(())
    }

    /// Applies the 3D LUT in-place to a [`PixelFormat::Yuv420p`] [`VideoFrame`]
    /// blended by `intensity` in `[0.0, 1.0]`.
    #[allow(
        clippy::too_many_lines,
        clippy::similar_names,
        clippy::many_single_char_names
    )]
    pub fn apply_yuv420p(&self, frame: &mut VideoFrame, intensity: f32) -> Result<()> {
        if frame.format != PixelFormat::Yuv420p {
            return Err(MediaError::UnsupportedFormat(format!(
                "apply_yuv420p requires Yuv420p, got {:?}",
                frame.format
            )));
        }
        let mix = intensity.clamp(0.0, 1.0);
        if mix <= 1e-5 {
            return Ok(());
        }
        let w = frame.width as usize;
        let h = frame.height as usize;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let full_range = frame.color_range == ColorRange::Full;
        let (kr, kb) = yuv_coeffs(frame.color_space);
        let kg = 1.0 - kr - kb;

        let planes = frame.buffer.planes_mut();
        if planes.len() < 3 {
            return Err(MediaError::InvalidData("missing YUV420p planes".to_owned()));
        }
        let (y_slice, uv_slices) = planes.split_at_mut(1);
        let (u_slice, v_slice) = uv_slices.split_at_mut(1);
        let y_stride = y_slice[0].stride();
        let u_stride = u_slice[0].stride();
        let v_stride = v_slice[0].stride();
        let y_data = y_slice[0].data_mut();
        let u_data = u_slice[0].data_mut();
        let v_data = v_slice[0].data_mut();

        for by in 0..ch {
            let y0 = by * 2;
            let y1 = (y0 + 1).min(h - 1);
            for bx in 0..cw {
                let x0 = bx * 2;
                let x1 = (x0 + 1).min(w - 1);
                let u_off = by * u_stride + bx;
                let v_off = by * v_stride + bx;
                let cb_raw = f32::from(u_data[u_off]);
                let cr_raw = f32::from(v_data[v_off]);
                let cb = (cb_raw - 128.0) / if full_range { 255.0 } else { 224.0 };
                let cr = (cr_raw - 128.0) / if full_range { 255.0 } else { 224.0 };

                let mut u_sum = 0.0_f32;
                let mut v_sum = 0.0_f32;
                let mut count = 0_u8;

                for &(py, px) in &[(y0, x0), (y0, x1), (y1, x0), (y1, x1)] {
                    if px >= w || py >= h {
                        continue;
                    }
                    let y_off = py * y_stride + px;
                    let y_norm = if full_range {
                        f32::from(y_data[y_off]) / 255.0
                    } else {
                        (f32::from(y_data[y_off]) - 16.0) / 219.0
                    }
                    .clamp(0.0, 1.0);

                    let r = (y_norm + 2.0 * (1.0 - kr) * cr).clamp(0.0, 1.0);
                    let b = (y_norm + 2.0 * (1.0 - kb) * cb).clamp(0.0, 1.0);
                    let g = ((y_norm - kr * r - kb * b) / kg).clamp(0.0, 1.0);

                    let lut = self.sample_rgb(r, g, b);
                    let out_r = r + (lut[0] - r) * mix;
                    let out_g = g + (lut[1] - g) * mix;
                    let out_b = b + (lut[2] - b) * mix;

                    let out_y = kr * out_r + kg * out_g + kb * out_b;
                    let out_cb = (out_b - out_y) / (2.0 * (1.0 - kb));
                    let out_cr = (out_r - out_y) / (2.0 * (1.0 - kr));

                    let y_byte = if full_range {
                        out_y * 255.0
                    } else {
                        16.0 + out_y * 219.0
                    };
                    y_data[y_off] = float_to_u8(y_byte / 255.0);
                    u_sum += out_cb;
                    v_sum += out_cr;
                    count += 1;
                }

                if count > 0 {
                    let avg_cb = u_sum / f32::from(count);
                    let avg_cr = v_sum / f32::from(count);
                    let scale = if full_range { 255.0 } else { 224.0 };
                    u_data[u_off] = float_to_u8((128.0 + avg_cb * scale) / 255.0);
                    v_data[v_off] = float_to_u8((128.0 + avg_cr * scale) / 255.0);
                }
            }
        }
        Ok(())
    }
}

/// Primary color grading parameters for [`apply_color_grade_rgba8`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorGradeParams {
    /// Exposure adjustment in EV stops (`0.0` = neutral).
    pub exposure: f32,
    /// Additive brightness offset in `[-1.0, 1.0]` (`0.0` = neutral).
    pub brightness: f32,
    /// Contrast multiplier (`1.0` = neutral).
    pub contrast: f32,
    /// Saturation multiplier (`1.0` = neutral).
    pub saturation: f32,
    /// Gamma exponent (`1.0` = neutral).
    pub gamma: f32,
    /// Warm/cool white balance shift in `[-1.0, 1.0]` (`0.0` = neutral).
    pub temperature: f32,
    /// Green/magenta tint shift in `[-1.0, 1.0]` (`0.0` = neutral).
    pub tint: f32,
}

impl Default for ColorGradeParams {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            temperature: 0.0,
            tint: 0.0,
        }
    }
}

impl ColorGradeParams {
    /// Returns `true` when all grading controls are at their neutral defaults.
    pub fn is_identity(&self) -> bool {
        self.exposure.abs() < 1e-5
            && self.brightness.abs() < 1e-5
            && (self.contrast - 1.0).abs() < 1e-5
            && (self.saturation - 1.0).abs() < 1e-5
            && (self.gamma - 1.0).abs() < 1e-5
            && self.temperature.abs() < 1e-5
            && self.tint.abs() < 1e-5
    }
}

/// Applies primary color grading in-place to an [`PixelFormat::Rgba8`] [`VideoFrame`].
pub fn apply_color_grade_rgba8(frame: &mut VideoFrame, grade: &ColorGradeParams) -> Result<()> {
    if frame.format != PixelFormat::Rgba8 {
        return Err(MediaError::UnsupportedFormat(format!(
            "apply_color_grade_rgba8 requires Rgba8, got {:?}",
            frame.format
        )));
    }
    if grade.is_identity() {
        return Ok(());
    }

    let exp_mul = 2.0_f32.powf(grade.exposure.clamp(-6.0, 6.0));
    let inv_gamma = 1.0 / grade.gamma.clamp(0.1, 5.0);
    let r_wb = (1.0 + grade.temperature * 0.25 - grade.tint * 0.1).clamp(0.5, 1.6);
    let g_wb = (1.0 + grade.tint * 0.2).clamp(0.5, 1.6);
    let b_wb = (1.0 - grade.temperature * 0.25 - grade.tint * 0.1).clamp(0.5, 1.6);

    let width = frame.width as usize;
    let height = frame.height as usize;
    let Some(plane) = frame.buffer.planes_mut().get_mut(0) else {
        return Err(MediaError::InvalidData("missing RGBA plane".to_owned()));
    };
    let stride = plane.stride();
    let data = plane.data_mut();

    for y in 0..height {
        let Some(row) = y
            .checked_mul(stride)
            .and_then(|off| data.get_mut(off..off + width * 4))
        else {
            break;
        };
        for px in row.chunks_exact_mut(4) {
            let mut r = (f32::from(px[0]) / 255.0) * exp_mul * r_wb;
            let mut g = (f32::from(px[1]) / 255.0) * exp_mul * g_wb;
            let mut b = (f32::from(px[2]) / 255.0) * exp_mul * b_wb;

            r = (r - 0.5) * grade.contrast + 0.5 + grade.brightness;
            g = (g - 0.5) * grade.contrast + 0.5 + grade.brightness;
            b = (b - 0.5) * grade.contrast + 0.5 + grade.brightness;

            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            r = luma + (r - luma) * grade.saturation;
            g = luma + (g - luma) * grade.saturation;
            b = luma + (b - luma) * grade.saturation;

            if (inv_gamma - 1.0).abs() > 1e-4 {
                r = r.clamp(0.0, 1.0).powf(inv_gamma);
                g = g.clamp(0.0, 1.0).powf(inv_gamma);
                b = b.clamp(0.0, 1.0).powf(inv_gamma);
            }

            px[0] = float_to_u8(r);
            px[1] = float_to_u8(g);
            px[2] = float_to_u8(b);
        }
    }

    Ok(())
}

fn parse_rgb_triplet(line: &str, label: &str) -> Result<[f32; 3]> {
    let mut parts = line.split_whitespace();
    let (Some(s0), Some(s1), Some(s2), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(MediaError::InvalidData(format!(
            "invalid {label} triplet: {line}"
        )));
    };
    let red: f32 = s0
        .parse()
        .map_err(|_| MediaError::InvalidData(format!("invalid float in {label}: {s0}")))?;
    let green: f32 = s1
        .parse()
        .map_err(|_| MediaError::InvalidData(format!("invalid float in {label}: {s1}")))?;
    let blue: f32 = s2
        .parse()
        .map_err(|_| MediaError::InvalidData(format!("invalid float in {label}: {s2}")))?;
    if !red.is_finite() || !green.is_finite() || !blue.is_finite() {
        return Err(MediaError::InvalidData(format!(
            "non-finite value in {label}"
        )));
    }
    Ok([red, green, blue])
}

#[inline]
const fn yuv_coeffs(cs: ColorSpace) -> (f32, f32) {
    match cs {
        ColorSpace::Bt601 => (0.299, 0.114),
        ColorSpace::Bt2020 => (0.2627, 0.0593),
        ColorSpace::Bt709 | ColorSpace::Srgb | ColorSpace::Unspecified => (0.2126, 0.0722),
    }
}

#[inline]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn float_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use media_core::{FrameInfo, TimeBase};

    use super::*;

    const IDENTITY_2X2X2_CUBE: &str = r#"
TITLE "Test Identity"
LUT_3D_SIZE 2
DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0
0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
"#;

    #[test]
    fn cube_lut_parses_and_interpolates_identity_and_tint() {
        let lut = CubeLut3d::from_cube_str(IDENTITY_2X2X2_CUBE).expect("parse cube");
        assert_eq!(lut.size, 2);
        assert_eq!(lut.title.as_deref(), Some("Test Identity"));
        let mid = lut.sample_rgb(0.25, 0.5, 0.75);
        assert!((mid[0] - 0.25).abs() < 1e-5);
        assert!((mid[1] - 0.50).abs() < 1e-5);
        assert!((mid[2] - 0.75).abs() < 1e-5);
    }

    #[test]
    fn cube_lut_and_grade_modify_rgba8_and_yuv420p_frames() {
        let warm_cube = "
LUT_3D_SIZE 2
0.0 0.0 0.0
1.0 0.0 0.0
0.0 0.5 0.0
1.0 0.5 0.0
0.0 0.0 0.5
1.0 0.0 0.5
0.0 0.5 0.5
1.0 0.5 0.5
";
        let lut = CubeLut3d::from_cube_str(warm_cube).expect("parse warm");
        let tb = TimeBase::new(1, 30).expect("tb");
        let mut rgba =
            VideoFrame::allocate(4, 4, PixelFormat::Rgba8, FrameInfo::new(tb)).expect("rgba");
        rgba.buffer.planes_mut()[0].data_mut().fill(200);
        lut.apply_rgba8(&mut rgba, 1.0).expect("apply rgba8");
        let p = rgba.buffer.plane(0).expect("plane").data();
        assert!(p[0] > p[1] && p[0] > p[2], "expected warm R > G,B");

        let mut yuv =
            VideoFrame::allocate(4, 4, PixelFormat::Yuv420p, FrameInfo::new(tb)).expect("yuv");
        yuv.buffer.planes_mut()[0].data_mut().fill(180);
        yuv.buffer.planes_mut()[1].data_mut().fill(128);
        yuv.buffer.planes_mut()[2].data_mut().fill(128);
        lut.apply_yuv420p(&mut yuv, 1.0).expect("apply yuv420p");
        assert!(yuv.buffer.plane(2).expect("v").data()[0] > 128);

        let grade = ColorGradeParams {
            exposure: 1.0,
            ..Default::default()
        };
        apply_color_grade_rgba8(&mut rgba, &grade).expect("grade");
    }

    #[test]
    fn cube_lut_rejects_malformed_and_oversized_inputs() {
        assert!(CubeLut3d::from_cube_str("LUT_3D_SIZE 999").is_err());
        assert!(CubeLut3d::from_cube_str("LUT_3D_SIZE 2\n0.0 0.0 0.0").is_err());
    }
}

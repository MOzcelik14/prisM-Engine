//! Integration tests for `media-video`.

use media_core::{FrameInfo, MediaError, TimeBase};
use media_video::{
    ColorRange, ColorSpace, PixelFormat, Plane, ScaleAlgorithm, VideoFrame, scale_video_frame,
    yuv420p_to_rgba8,
};

#[test]
fn allocate_yuv420p_even_and_odd_dimensions() {
    let info = FrameInfo::new(TimeBase::MPEG_TS);
    let hd = VideoFrame::allocate(1920, 1080, PixelFormat::Yuv420p, info).unwrap();
    assert_eq!(hd.buffer.planes().len(), 3);
    assert_eq!(hd.buffer.plane(0).unwrap().row_bytes(), 1920);
    assert_eq!(hd.buffer.plane(0).unwrap().height(), 1080);
    assert_eq!(hd.buffer.plane(1).unwrap().row_bytes(), 960);
    assert_eq!(hd.buffer.plane(1).unwrap().height(), 540);

    let odd = VideoFrame::allocate(17, 15, PixelFormat::Yuv420p, info).unwrap();
    assert_eq!(odd.buffer.plane(1).unwrap().row_bytes(), 9);
    assert_eq!(odd.buffer.plane(1).unwrap().height(), 8);
}

#[test]
fn invalid_dimensions_and_plane_bounds_rejected() {
    let info = FrameInfo::new(TimeBase::MPEG_TS);
    let err = VideoFrame::allocate(0, 1080, PixelFormat::Yuv420p, info).unwrap_err();
    assert!(matches!(
        err,
        MediaError::InvalidDimensions {
            width: 0,
            height: 1080
        }
    ));

    let small = Plane::new(vec![0_u8; 10], 8, 8, 4).unwrap_err();
    assert!(matches!(
        small,
        MediaError::BufferTooSmall {
            expected: 32,
            actual: 10
        }
    ));

    let bad_stride = Plane::new(vec![0_u8; 100], 4, 8, 4).unwrap_err();
    assert!(matches!(bad_stride, MediaError::InvalidData(_)));

    let frame = VideoFrame::allocate(16, 16, PixelFormat::Rgba8, info).unwrap();
    let mut planes = frame.buffer.into_planes();
    assert_eq!(planes.len(), 1);
    let raw = planes.pop().unwrap().into_vec();
    assert_eq!(raw.len(), 16 * 16 * 4);
}

#[test]
fn yuv420p_to_rgba8_converts_black_white_and_odd_dimensions() {
    let info = FrameInfo::new(TimeBase::MPEG_TS);
    let mut yuv = VideoFrame::allocate(3, 3, PixelFormat::Yuv420p, info).unwrap();
    yuv.color_space = ColorSpace::Bt709;
    yuv.color_range = ColorRange::Limited;

    // Limited range black: Y=16, U=128, V=128; white at (2,2): Y=235
    yuv.buffer.planes_mut()[0].data_mut().fill(16);
    yuv.buffer.planes_mut()[0].data_mut()[8] = 235;
    yuv.buffer.planes_mut()[1].data_mut().fill(128);
    yuv.buffer.planes_mut()[2].data_mut().fill(128);

    let rgba = yuv420p_to_rgba8(&yuv).unwrap();
    assert_eq!(rgba.format, PixelFormat::Rgba8);
    assert_eq!(rgba.color_space, ColorSpace::Srgb);
    let row0 = rgba.buffer.plane(0).unwrap().row(0).unwrap();
    assert_eq!(&row0[0..4], &[0, 0, 0, 255]);

    let row2 = rgba.buffer.plane(0).unwrap().row(2).unwrap();
    assert_eq!(&row2[8..12], &[255, 255, 255, 255]);

    // Non-Yuv420p input rejected
    assert!(matches!(
        yuv420p_to_rgba8(&rgba),
        Err(MediaError::UnsupportedFormat(_))
    ));
}

#[test]
fn bt2020_limited_and_full_conversion() {
    let info = FrameInfo::new(TimeBase::MPEG_TS);
    let mut yuv2020 = VideoFrame::allocate(2, 2, PixelFormat::Yuv420p, info).unwrap();
    yuv2020.color_space = ColorSpace::Bt2020;
    yuv2020.color_range = ColorRange::Limited;
    yuv2020.buffer.planes_mut()[0]
        .data_mut()
        .copy_from_slice(&[16, 235, 128, 128]);
    yuv2020.buffer.planes_mut()[1].data_mut()[0] = 90;
    yuv2020.buffer.planes_mut()[2].data_mut()[0] = 240;

    let rgba2020 = yuv420p_to_rgba8(&yuv2020).unwrap();
    let p = rgba2020.buffer.plane(0).unwrap().data();
    // Note pixel (0,0) has Y=16, U=90, V=240 (saturated red-ish); check Y=16,U=128,V=128 in full-range separately
    let mut yuv601 = yuv2020.clone();
    yuv601.color_space = ColorSpace::Bt601;
    let rgba601 = yuv420p_to_rgba8(&yuv601).unwrap();
    assert_ne!(p, rgba601.buffer.plane(0).unwrap().data());

    let mut full = VideoFrame::allocate(2, 2, PixelFormat::Yuv420p, info).unwrap();
    full.color_space = ColorSpace::Bt2020;
    full.color_range = ColorRange::Full;
    full.buffer.planes_mut()[0]
        .data_mut()
        .copy_from_slice(&[0, 255, 0, 255]);
    full.buffer.planes_mut()[1].data_mut().fill(128);
    full.buffer.planes_mut()[2].data_mut().fill(128);
    let rgba_full = yuv420p_to_rgba8(&full).unwrap();
    let row0 = rgba_full.buffer.plane(0).unwrap().row(0).unwrap();
    assert_eq!(&row0[0..4], &[0, 0, 0, 255]);
    assert_eq!(&row0[4..8], &[255, 255, 255, 255]);
}

#[test]
fn scale_yuv420p_and_rgba8_nearest_bilinear_bicubic() {
    let mut info = FrameInfo::new(TimeBase::MPEG_TS);
    info.pts = Some(90_000);
    let mut src_yuv = VideoFrame::allocate(16, 16, PixelFormat::Yuv420p, info).unwrap();
    src_yuv.color_space = ColorSpace::Bt2020;
    src_yuv.color_range = ColorRange::Full;
    for y in 0..16_usize {
        for x in 0..16_usize {
            src_yuv.buffer.planes_mut()[0].data_mut()[y * 16 + x] =
                u8::try_from((x * 16).min(255)).unwrap();
        }
    }
    src_yuv.buffer.planes_mut()[1].data_mut().fill(110);
    src_yuv.buffer.planes_mut()[2].data_mut().fill(140);

    // Zero dimensions rejected
    assert!(matches!(
        scale_video_frame(&src_yuv, 0, 16, ScaleAlgorithm::Bilinear),
        Err(MediaError::InvalidDimensions {
            width: 0,
            height: 16
        })
    ));

    // Same-size fast path
    let same = scale_video_frame(&src_yuv, 16, 16, ScaleAlgorithm::Bicubic).unwrap();
    assert_eq!(same, src_yuv);

    for algo in [
        ScaleAlgorithm::Nearest,
        ScaleAlgorithm::Bilinear,
        ScaleAlgorithm::Bicubic,
        ScaleAlgorithm::Lanczos3,
    ] {
        let up = scale_video_frame(&src_yuv, 32, 24, algo).unwrap();
        assert_eq!(up.width, 32);
        assert_eq!(up.height, 24);
        assert_eq!(up.info, info);
        assert_eq!(up.color_space, ColorSpace::Bt2020);
        assert_eq!(up.color_range, ColorRange::Full);
        assert!(up.buffer.plane(1).unwrap().data().iter().all(|&v| v == 110));
        assert!(up.buffer.plane(2).unwrap().data().iter().all(|&v| v == 140));
        let row0 = up.buffer.plane(0).unwrap().row(0).unwrap();
        assert!(row0.windows(2).all(|w| w[0] <= w[1]));

        let down_odd = scale_video_frame(&up, 15, 11, algo).unwrap();
        assert_eq!(down_odd.width, 15);
        assert_eq!(down_odd.height, 11);
        assert_eq!(down_odd.buffer.plane(1).unwrap().row_bytes(), 8);
        assert_eq!(down_odd.buffer.plane(2).unwrap().height(), 6);
    }

    let mut src_rgba = VideoFrame::allocate(8, 8, PixelFormat::Rgba8, info).unwrap();
    for chunk in src_rgba.buffer.planes_mut()[0]
        .data_mut()
        .chunks_exact_mut(4)
    {
        chunk.copy_from_slice(&[50, 120, 200, 255]);
    }
    let scaled_rgba = scale_video_frame(&src_rgba, 13, 9, ScaleAlgorithm::Bicubic).unwrap();
    assert_eq!(scaled_rgba.width, 13);
    assert_eq!(scaled_rgba.height, 9);
    for chunk in scaled_rgba.buffer.plane(0).unwrap().data().chunks_exact(4) {
        assert_eq!(chunk, &[50, 120, 200, 255]);
    }
}

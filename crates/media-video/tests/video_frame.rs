//! Integration tests for `media-video`.

use media_core::{FrameInfo, MediaError, TimeBase};
use media_video::{ColorRange, ColorSpace, PixelFormat, Plane, VideoFrame, yuv420p_to_rgba8};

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

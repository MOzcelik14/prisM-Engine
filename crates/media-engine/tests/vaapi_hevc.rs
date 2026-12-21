//! Integration test verifying `MediaSession::open_path_prefer_hw` decodes an
//! HEVC (H.265) Main MP4 on a live Linux VA-API GPU.

#![cfg(all(feature = "vaapi", target_os = "linux"))]

use std::process::Command;

use media_codecs::DecodedFrame;
use media_core::{CodecId, MediaError, MediaType};
use media_engine::MediaSession;

#[test]
fn vaapi_open_path_prefer_hw_decodes_hevc_mp4() {
    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        return;
    }

    let tmp_dir = std::env::temp_dir().join(format!("prism_vaapi_hevc_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let mp4_path = tmp_dir.join("hevc_test.mp4");

    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=0.4:size=320x240:rate=25",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error:bframes=0:keyint=10",
            "-pix_fmt",
            "yuv420p",
            mp4_path.to_str().expect("utf8 path"),
        ])
        .status();

    let Ok(status) = status else {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return;
    };
    if !status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return;
    }

    let mut session =
        MediaSession::open_path_prefer_hw(&mp4_path).expect("open_path_prefer_hw should succeed");
    let vs = session
        .media_info()
        .streams
        .iter()
        .find(|s| s.media_type == MediaType::Video)
        .expect("video stream present")
        .clone();
    assert_eq!(vs.codec.codec_id, CodecId::H265);
    assert!(session.has_decoder(vs.id));

    let mut decoded_count = 0usize;
    loop {
        match session.next_frame_for_stream(vs.id) {
            Ok(DecodedFrame::Video(vf)) => {
                assert_eq!(vf.width, 320);
                assert_eq!(vf.height, 240);
                decoded_count += 1;
            }
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected HEVC decode error: {e}"),
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(
        decoded_count >= 5,
        "expected >= 5 decoded HEVC frames, got {decoded_count}"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn vaapi_open_path_prefer_hw_decodes_hevc_with_bframes() {
    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        return;
    }

    let tmp_dir = std::env::temp_dir().join(format!("prism_vaapi_hevc_bf_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let mp4_path = tmp_dir.join("hevc_bframe.mp4");

    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=0.6:size=640x360:rate=25",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error:bframes=2:keyint=15",
            "-pix_fmt",
            "yuv420p",
            mp4_path.to_str().expect("utf8 path"),
        ])
        .status();

    let Ok(status) = status else {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return;
    };
    if !status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return;
    }

    let mut session =
        MediaSession::open_path_prefer_hw(&mp4_path).expect("open_path_prefer_hw should succeed");
    let vs = session
        .media_info()
        .streams
        .iter()
        .find(|s| s.media_type == MediaType::Video)
        .expect("video stream present")
        .clone();
    assert_eq!(vs.codec.codec_id, CodecId::H265);
    assert!(session.has_decoder(vs.id));

    let mut hw_frames: Vec<Vec<u8>> = Vec::new();
    loop {
        match session.next_frame_for_stream(vs.id) {
            Ok(DecodedFrame::Video(vf)) => {
                assert_eq!(vf.width, 640);
                assert_eq!(vf.height, 360);
                let y = vf.buffer.plane(0).expect("y").data();
                let y_nz = y.iter().filter(|&&b| b != 0).count();
                assert!(
                    y_nz > (640 * 360) / 2,
                    "HEVC frame {} mostly zero",
                    hw_frames.len()
                );
                hw_frames.push(y.to_vec());
            }
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected HEVC B-frame decode error: {e}"),
        }
    }
    let decoded_count = hw_frames.len();

    let ref_yuv = tmp_dir.join("ref.yuv");
    let ff_status = std::process::Command::new("ffmpeg")
        .args(["-y", "-i"])
        .arg(&mp4_path)
        .args(["-f", "rawvideo", "-pix_fmt", "yuv420p"])
        .arg(&ref_yuv)
        .output()
        .expect("ffmpeg reference decode");
    assert!(
        ff_status.status.success(),
        "ffmpeg reference decode failed: {}",
        String::from_utf8_lossy(&ff_status.stderr)
    );
    let ref_bytes = std::fs::read(&ref_yuv).expect("read ref.yuv");
    let y_size = 640 * 360;
    let frame_size = y_size + (y_size / 2);
    for (idx, hw_y) in hw_frames.iter().enumerate() {
        let offset = idx * frame_size;
        assert!(
            offset + y_size <= ref_bytes.len(),
            "missing ffmpeg reference frame {idx}"
        );
        let ref_y = &ref_bytes[offset..offset + y_size];
        let abs_sum: u64 = hw_y
            .iter()
            .zip(ref_y.iter())
            .map(|(&a, &b)| u64::from(a.abs_diff(b)))
            .sum();
        #[allow(clippy::cast_precision_loss)]
        let mad = abs_sum as f64 / y_size as f64;
        eprintln!("HEVC B-frame #{idx} MAD={mad:.3}");
        assert!(mad < 3.0, "HEVC B-frame #{idx} MAD too high: {mad:.3}");
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(
        decoded_count >= 5,
        "expected >= 5 decoded HEVC B-frame frames, got {decoded_count}"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn vaapi_hevc_weighted_prediction_preserves_chroma() {
    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        return;
    }

    let tmp_dir = std::env::temp_dir().join(format!("prism_vaapi_hevc_wp_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let mp4_path = tmp_dir.join("hevc_wp.mp4");

    // Fade in/out encourages x265 to emit weighted-prediction P/B slices exercising ChromaOffsetL0/L1.
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=1.0:size=640x360:rate=25,fade=t=in:st=0:d=0.4,fade=t=out:st=0.6:d=0.4",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error:weightp=1:weightb=1:bframes=2:keyint=25",
            "-pix_fmt",
            "yuv420p",
            mp4_path.to_str().expect("utf8 path"),
        ])
        .status();

    let Ok(status) = status else {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return;
    };
    if !status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return;
    }

    let mut session =
        MediaSession::open_path_prefer_hw(&mp4_path).expect("open_path_prefer_hw should succeed");
    let vs = session
        .media_info()
        .streams
        .iter()
        .find(|s| s.media_type == MediaType::Video)
        .expect("video stream present")
        .clone();
    assert_eq!(vs.codec.codec_id, CodecId::H265);
    assert!(session.has_decoder(vs.id));

    let mut hw_frames: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = Vec::new();
    loop {
        match session.next_frame_for_stream(vs.id) {
            Ok(DecodedFrame::Video(vf)) => {
                let y = vf.buffer.plane(0).expect("y").data().to_vec();
                let u = vf.buffer.plane(1).expect("u").data().to_vec();
                let v = vf.buffer.plane(2).expect("v").data().to_vec();
                hw_frames.push((y, u, v));
            }
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected HEVC weighted-pred decode error: {e}"),
        }
    }
    assert!(
        hw_frames.len() >= 20,
        "expected >= 20 decoded frames, got {}",
        hw_frames.len()
    );

    let ref_yuv = tmp_dir.join("ref.yuv");
    let ff_status = Command::new("ffmpeg")
        .args(["-y", "-i"])
        .arg(&mp4_path)
        .args(["-f", "rawvideo", "-pix_fmt", "yuv420p"])
        .arg(&ref_yuv)
        .output()
        .expect("ffmpeg reference decode");
    assert!(
        ff_status.status.success(),
        "ffmpeg reference decode failed: {}",
        String::from_utf8_lossy(&ff_status.stderr)
    );
    let ref_bytes = std::fs::read(&ref_yuv).expect("read ref.yuv");
    let y_sz = 640 * 360;
    let uv_sz = 320 * 180;
    let frame_sz = y_sz + uv_sz * 2;
    let calc_mad = |a: &[u8], b: &[u8]| -> f64 {
        let sum: u64 = a
            .iter()
            .zip(b.iter())
            .map(|(&x, &y)| u64::from(x.abs_diff(y)))
            .sum();
        #[allow(clippy::cast_precision_loss)]
        {
            sum as f64 / a.len() as f64
        }
    };

    for (idx, (hy, hu, hv)) in hw_frames.iter().enumerate() {
        let off = idx * frame_sz;
        assert!(
            off + frame_sz <= ref_bytes.len(),
            "missing reference frame {idx}"
        );
        let my = calc_mad(hy, &ref_bytes[off..off + y_sz]);
        let mu = calc_mad(hu, &ref_bytes[off + y_sz..off + y_sz + uv_sz]);
        let mv = calc_mad(hv, &ref_bytes[off + y_sz + uv_sz..off + frame_sz]);
        assert!(my < 3.0, "HEVC WP frame #{idx} Y MAD too high: {my:.3}");
        assert!(mu < 3.0, "HEVC WP frame #{idx} U MAD too high: {mu:.3}");
        assert!(mv < 3.0, "HEVC WP frame #{idx} V MAD too high: {mv:.3}");
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

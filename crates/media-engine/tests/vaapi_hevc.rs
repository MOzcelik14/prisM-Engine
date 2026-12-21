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

    let mut decoded_count = 0usize;
    loop {
        match session.next_frame_for_stream(vs.id) {
            Ok(DecodedFrame::Video(vf)) => {
                assert_eq!(vf.width, 640);
                assert_eq!(vf.height, 360);
                decoded_count += 1;
            }
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected HEVC B-frame decode error: {e}"),
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(
        decoded_count >= 5,
        "expected >= 5 decoded HEVC B-frame frames, got {decoded_count}"
    );
}

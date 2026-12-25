//! Integration test verifying `MediaSession::open_path_prefer_hw` decodes a
//! VP9 Profile 0 `WebM` on a live Linux VA-API GPU.

#![cfg(all(feature = "vaapi", target_os = "linux"))]

use std::process::Command;

use media_codecs::DecodedFrame;
use media_core::{CodecId, MediaError, MediaType};
use media_engine::MediaSession;

#[test]
fn vaapi_open_path_prefer_hw_decodes_vp9_webm() {
    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        return;
    }

    let tmp_dir = std::env::temp_dir().join(format!("prism_vaapi_vp9_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let webm_path = tmp_dir.join("vp9_test.webm");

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
            "libvpx-vp9",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-b:v",
            "500k",
            "-pix_fmt",
            "yuv420p",
            webm_path.to_str().expect("utf8 path"),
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
        MediaSession::open_path_prefer_hw(&webm_path).expect("open_path_prefer_hw should succeed");
    let vs = session
        .media_info()
        .streams
        .iter()
        .find(|s| s.media_type == MediaType::Video)
        .expect("video stream present")
        .clone();
    assert_eq!(vs.codec.codec_id, CodecId::Vp9);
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
            Err(e) => panic!("unexpected VP9 decode error: {e}"),
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(
        decoded_count >= 5,
        "expected >= 5 decoded VP9 frames, got {decoded_count}"
    );
}

#[test]
fn vaapi_open_path_prefer_hw_decodes_vp9_720p_and_odd_dims() {
    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        return;
    }

    let tmp_dir = std::env::temp_dir().join(format!("prism_vaapi_vp9_edge_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);

    for (name, size, exp_w, exp_h) in [
        ("vp9_odd.webm", "322x242", 322u32, 242u32),
        ("vp9_720p.webm", "1280x720", 1280u32, 720u32),
    ] {
        let webm_path = tmp_dir.join(name);
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=duration=0.4:size={size}:rate=25"),
                "-c:v",
                "libvpx-vp9",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-b:v",
                "800k",
                "-pix_fmt",
                "yuv420p",
                webm_path.to_str().expect("utf8 path"),
            ])
            .status();

        let Ok(status) = status else {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return;
        };
        if !status.success() {
            continue;
        }

        let mut session = MediaSession::open_path_prefer_hw(&webm_path)
            .expect("open_path_prefer_hw should succeed");
        let vs = session
            .media_info()
            .streams
            .iter()
            .find(|s| s.media_type == MediaType::Video)
            .expect("video stream present")
            .clone();
        assert_eq!(vs.codec.codec_id, CodecId::Vp9);
        assert!(session.has_decoder(vs.id));

        let mut decoded_count = 0usize;
        loop {
            match session.next_frame_for_stream(vs.id) {
                Ok(DecodedFrame::Video(vf)) => {
                    assert_eq!(vf.width, exp_w, "width mismatch for {size}");
                    assert_eq!(vf.height, exp_h, "height mismatch for {size}");
                    let y = vf.buffer.plane(0).expect("y").data();
                    let y_nz = y.iter().filter(|&&b| b != 0).count();
                    assert!(
                        y_nz > (exp_w as usize * exp_h as usize) / 2,
                        "VP9 {size} frame {decoded_count} mostly zero"
                    );
                    decoded_count += 1;
                }
                Ok(_) => {}
                Err(MediaError::EndOfStream) => break,
                Err(e) => panic!("unexpected VP9 decode error on {size}: {e}"),
            }
        }
        assert!(
            decoded_count >= 5,
            "expected >= 5 decoded VP9 frames for {size}, got {decoded_count}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

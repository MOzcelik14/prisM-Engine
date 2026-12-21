//! Integration test verifying `MediaSession::open_path_prefer_hw` decodes a
//! B-frame H.264 MP4 on a live Linux VA-API GPU.

#![cfg(all(feature = "vaapi", target_os = "linux"))]

use std::process::Command;

use media_codecs::DecodedFrame;
use media_core::{MediaError, MediaType};
use media_engine::MediaSession;

#[test]
fn vaapi_open_path_prefer_hw_decodes_bframe_h264_mp4() {
    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        return;
    }

    let tmp_dir = std::env::temp_dir().join(format!("prism_vaapi_bframe_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let mp4_path = tmp_dir.join("bframe_test.mp4");

    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=0.6:size=320x240:rate=25",
            "-c:v",
            "libx264",
            "-profile:v",
            "main",
            "-bf",
            "2",
            "-g",
            "15",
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
            Err(e) => panic!("unexpected decode error: {e}"),
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(
        decoded_count >= 10,
        "expected >= 10 decoded frames from B-frame MP4, got {decoded_count}"
    );
}

#[test]
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn vaapi_open_path_prefer_hw_decodes_1080p_high_bframe_h264() {
    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        return;
    }

    let tmp_dir =
        std::env::temp_dir().join(format!("prism_vaapi_1080p_h264_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let mp4_path = tmp_dir.join("h264_1080p_bframe.mp4");

    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=0.4:size=1920x1080:rate=25",
            "-c:v",
            "libx264",
            "-profile:v",
            "high",
            "-bf",
            "2",
            "-g",
            "15",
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
    assert!(session.has_decoder(vs.id));

    let mut sw_session = MediaSession::open_path_builtin(&mp4_path).expect("open sw");
    let mut sw_frames = Vec::new();
    loop {
        match sw_session.next_frame_for_stream(vs.id) {
            Ok(DecodedFrame::Video(vf)) => sw_frames.push(vf),
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("sw err: {e}"),
        }
    }

    let mut hw_frames = Vec::new();
    loop {
        match session.next_frame_for_stream(vs.id) {
            Ok(DecodedFrame::Video(vf)) => {
                assert_eq!(vf.width, 1920);
                assert_eq!(vf.height, 1080);
                let y = vf.buffer.plane(0).expect("y").data();
                let y_nonzero = y.iter().filter(|&&b| b != 0).count();
                assert!(
                    y_nonzero > (1920 * 1080) / 2,
                    "frame {} has mostly zero luma ({y_nonzero}), possible broken DPB/weighted_pred",
                    hw_frames.len()
                );
                hw_frames.push(vf);
            }
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected 1080p H.264 decode error: {e}"),
        }
    }
    let decoded_count = hw_frames.len();
    for (idx, (sw, hw)) in sw_frames.iter().zip(hw_frames.iter()).enumerate() {
        let sw_y = sw.buffer.plane(0).expect("sw y").data();
        let hw_y = hw.buffer.plane(0).expect("hw y").data();
        let mut diff_sum = 0u64;
        for row in 0..1080usize {
            let s0 = row * sw.buffer.plane(0).expect("sw y").stride();
            let h0 = row * hw.buffer.plane(0).expect("hw y").stride();
            for col in 0..1920usize {
                diff_sum += u64::from(sw_y[s0 + col].abs_diff(hw_y[h0 + col]));
            }
        }
        let mad = diff_sum as f64 / (1920.0 * 1080.0);
        assert!(
            mad < 5.0,
            "1080p GPU frame {idx} diverged from software decoder: MAD={mad:.3}"
        );
        assert_eq!(
            sw.info.pts, hw.info.pts,
            "PTS order mismatch at frame {idx}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(
        decoded_count >= 5,
        "expected >= 5 decoded frames from 1080p B-frame MP4, got {decoded_count}"
    );
}

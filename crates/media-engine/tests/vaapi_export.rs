//! End-to-end integration test verifying `ExportSession` with `prefer_hardware = true`
//! encodes MP4 via Linux VA-API H.264 hardware encoder and decodes back cleanly.

#![cfg(all(feature = "vaapi", target_os = "linux"))]

use media_codecs::DecodedFrame;
use media_core::{FrameInfo, MediaError, MediaType, TimeBase};
use media_engine::{CancellationToken, ExportConfig, ExportSession, MediaSession};
use media_video::{PixelFormat, VideoFrame};

#[test]
fn vaapi_export_session_encodes_mp4_and_roundtrips_on_live_gpu() {
    if !std::path::Path::new("/dev/dri/renderD128").exists() {
        return;
    }

    let tmp_dir = std::env::temp_dir().join(format!("prism_vaapi_export_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let out_mp4 = tmp_dir.join("hw_export.mp4");

    let w = 640u32;
    let h = 360u32;
    let mut cfg = ExportConfig::new(w, h, 30, 1).with_prefer_hardware(true);
    cfg.audio = None;

    let mut exporter = ExportSession::create(&out_mp4, cfg).expect("create ExportSession");
    let tb = TimeBase::new(1, 30).expect("tb");
    let token = CancellationToken::new();

    for idx in 0..12usize {
        let mut info = FrameInfo::new(tb);
        info.pts = Some(i64::try_from(idx).unwrap_or(0));
        info.duration = Some(1);
        let mut vf = VideoFrame::allocate(w, h, PixelFormat::Yuv420p, info).expect("alloc");
        {
            let y = vf.buffer.planes_mut()[0].data_mut();
            for (i, b) in y.iter_mut().enumerate() {
                *b = u8::try_from((i + idx * 19) & 0xFF).unwrap_or(0);
            }
        }
        exporter
            .push_video(&vf, Some(&token))
            .expect("push_video via VA-API");
    }
    exporter.finish(Some(&token)).expect("finish hw export");

    let mut session =
        MediaSession::open_path_prefer_hw(&out_mp4).expect("open exported MP4 via VA-API");
    let vs = session
        .media_info()
        .streams
        .iter()
        .find(|s| s.media_type == MediaType::Video)
        .expect("video stream")
        .clone();
    assert!(session.has_decoder(vs.id));

    let mut count = 0usize;
    loop {
        match session.next_frame_for_stream(vs.id) {
            Ok(DecodedFrame::Video(vf)) => {
                assert_eq!(vf.width, w);
                assert_eq!(vf.height, h);
                count += 1;
            }
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected decode error on exported MP4: {e}"),
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert_eq!(count, 12);
}

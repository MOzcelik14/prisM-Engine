//! Reference integration tests against locally generated synthetic MP4/MOV fixtures.
//!
//! Run `./scripts/gen_test_assets.sh` to generate fixtures in `target/test-assets/`.

use std::path::Path;

use media_codecs::DecodedFrame;
use media_core::MediaError;
use media_engine::MediaSession;
use media_io::FileSource;

fn asset_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-assets")
        .join(name)
}

#[test]
fn real_x264_baseline_intra_mp4_demux_and_decode() {
    let mp4_path = asset_path("synth_64x64_baseline_intra.mp4");
    if !mp4_path.exists() {
        return;
    }

    let src = FileSource::open(&mp4_path).unwrap();
    let mut session = MediaSession::open_mp4_builtin(src).unwrap();
    let info = session.media_info();
    assert_eq!(info.format_name, "mp4");
    assert_eq!(info.video_streams().count(), 1);

    let mut frames = Vec::new();
    loop {
        match session.next_frame() {
            Ok((_id, DecodedFrame::Video(vf))) => frames.push(vf),
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("decode failed on real x264 intra MP4: {e}"),
        }
    }
    assert_eq!(frames.len(), 5);
}

#[test]
fn real_x264_h264_pcm_mov_demux_and_decode() {
    let mov_path = asset_path("synth_64x64_h264_pcm.mov");
    if !mov_path.exists() {
        return;
    }

    let src = FileSource::open(&mov_path).unwrap();
    let mut session = MediaSession::open_mp4_builtin(src).unwrap();
    let info = session.media_info();
    assert_eq!(info.format_name, "mov");
    assert_eq!(info.video_streams().count(), 1);
    assert_eq!(info.audio_streams().count(), 1);

    let mut v_count = 0;
    let mut a_count = 0;
    loop {
        match session.next_frame() {
            Ok((_id, DecodedFrame::Video(_))) => v_count += 1,
            Ok((_id, DecodedFrame::Audio(_))) => a_count += 1,
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("decode failed on real MOV: {e}"),
        }
    }
    assert_eq!(v_count, 5);
    assert!(a_count > 0);
}

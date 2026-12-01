//! Unit and real-asset integration tests for `MediaClock` and `PlaybackController` A/V sync.

use std::path::{Path, PathBuf};
use std::time::Duration;

use media_core::{TimeBase, Timestamp};
use media_engine::{
    ClockSource, MediaClock, PlaybackController, PlaybackState, SyncConfig, VideoStep,
};
use media_io::FileSource;

fn asset_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-assets")
        .join(name)
}

#[test]
fn media_clock_play_pause_rate_and_audio_sync() {
    let mut ext = MediaClock::new(ClockSource::External);
    assert_eq!(ext.state(), PlaybackState::Stopped);
    assert_eq!(ext.source(), ClockSource::External);
    assert_eq!(ext.position_us(), 0);
    assert!((ext.rate() - 1.0).abs() < f64::EPSILON);

    // Stopped clock must not advance.
    ext.advance_by(Duration::from_millis(50));
    assert_eq!(ext.position_us(), 0);

    // Playing at 1.0x, 2.0x, and 0.5x rates.
    ext.play();
    assert_eq!(ext.state(), PlaybackState::Playing);
    ext.advance_by(Duration::from_millis(50));
    assert_eq!(ext.position_us(), 50_000);

    ext.set_rate(2.0).unwrap();
    ext.advance_by(Duration::from_millis(25));
    assert_eq!(ext.position_us(), 100_000);

    ext.set_rate(0.5).unwrap();
    ext.advance_by(Duration::from_millis(40));
    assert_eq!(ext.position_us(), 120_000);
    assert_eq!(ext.media_delay_to_wall(10_000), Duration::from_millis(20));
    assert_eq!(ext.media_delay_to_wall(-5_000), Duration::ZERO);

    // Paused clock holds position.
    ext.pause();
    assert_eq!(ext.state(), PlaybackState::Paused);
    ext.advance_by(Duration::from_millis(100));
    assert_eq!(ext.position_us(), 120_000);

    // Invalid rates rejected.
    assert!(ext.set_rate(0.0).is_err());
    assert!(ext.set_rate(-1.0).is_err());
    assert!(ext.set_rate(f64::NAN).is_err());

    // Position rescaling and External-source immunity to audio sync.
    ext.set_position(Timestamp::new(90_000, TimeBase::MPEG_TS))
        .unwrap();
    assert_eq!(ext.position_us(), 1_000_000);
    ext.sync_to_audio_us(999);
    assert_eq!(ext.position_us(), 1_000_000);

    ext.stop();
    assert_eq!(ext.state(), PlaybackState::Stopped);
    assert_eq!(ext.position_us(), 0);

    // Audio master clock follows audio timestamps directly.
    let mut audio = MediaClock::new(ClockSource::Audio);
    audio.sync_to_audio_us(42_000);
    assert_eq!(audio.position_us(), 42_000);
    audio
        .sync_to_audio(Timestamp::new(45_000, TimeBase::MPEG_TS))
        .unwrap();
    assert_eq!(audio.position_us(), 500_000);
}

#[test]
fn av_sync_real_h264_aac_mp4_audio_master_clock() {
    let mp4_path = asset_path("synth_64x64_h264_aac.mp4");
    if !mp4_path.exists() {
        return;
    }

    let src = FileSource::open(&mp4_path).unwrap();
    let mut ctrl = PlaybackController::open_mp4_builtin(src, SyncConfig::default()).unwrap();
    assert_eq!(ctrl.clock().source(), ClockSource::Audio);
    assert!(ctrl.video_stream_id().is_some());
    assert!(ctrl.audio_stream_id().is_some());

    ctrl.play();

    let mut audio_frames = 0_usize;
    let mut audio_eof = false;
    let mut presented_pts_us = Vec::new();
    let mut reached_eos = false;

    for _ in 0..500 {
        if !audio_eof {
            if ctrl.pull_audio().unwrap().is_some() {
                audio_frames += 1;
            } else {
                audio_eof = true;
            }
        }

        match ctrl.poll_video().unwrap() {
            VideoStep::Present { frame, .. } => {
                assert_eq!(frame.width, 64);
                assert_eq!(frame.height, 64);
                let pts = frame
                    .info
                    .pts
                    .and_then(|v| {
                        Timestamp::new(v, frame.info.time_base)
                            .rescale_to(TimeBase::MICROSECONDS)
                            .map(|t| t.value)
                    })
                    .unwrap_or(0);
                if let Some(&prev) = presented_pts_us.last() {
                    assert!(
                        pts >= prev,
                        "video PTS decreased: prev={prev} us, cur={pts} us"
                    );
                }
                presented_pts_us.push(pts);
            }
            VideoStep::Wait(wait) => {
                if audio_eof {
                    ctrl.advance_clock(wait.max(Duration::from_millis(5)));
                }
            }
            VideoStep::EndOfStream => {
                reached_eos = true;
                break;
            }
            VideoStep::Paused => panic!("controller unexpectedly paused"),
        }
    }

    assert!(reached_eos, "expected video EndOfStream");
    assert!(audio_frames > 0, "expected decoded AAC audio frames");
    assert_eq!(
        presented_pts_us.len(),
        5,
        "expected all 5 H.264 frames from 0.2s 25fps fixture"
    );
}

#[test]
fn av_sync_video_only_external_clock_pacing_and_late_drop() {
    let mp4_path = asset_path("synth_320x180_high_cqm_multiref.mp4");
    if !mp4_path.exists() {
        return;
    }

    let src = FileSource::open(&mp4_path).unwrap();
    let mut ctrl = PlaybackController::open_mp4_builtin(src, SyncConfig::default()).unwrap();
    assert_eq!(ctrl.clock().source(), ClockSource::External);
    assert!(ctrl.video_stream_id().is_some());
    assert!(ctrl.audio_stream_id().is_none());

    assert!(matches!(ctrl.poll_video().unwrap(), VideoStep::Paused));
    ctrl.play();

    // Present frame 0 (advancing if the container has a positive initial PTS offset).
    let frame0 = match ctrl.poll_video().unwrap() {
        VideoStep::Present { frame, .. } => frame,
        VideoStep::Wait(wait) => {
            ctrl.advance_clock(wait);
            match ctrl.poll_video().unwrap() {
                VideoStep::Present { frame, .. } => frame,
                other => panic!("expected Present after initial wait, got {other:?}"),
            }
        }
        other => panic!("unexpected initial VideoStep: {other:?}"),
    };
    assert_eq!(frame0.width, 320);
    assert_eq!(frame0.height, 180);

    // Frame 1 at 25 fps (~40 ms ahead) must request Wait before the clock advances.
    let wait_dur = match ctrl.poll_video().unwrap() {
        VideoStep::Wait(dur) => dur,
        other => panic!("expected Wait for next frame before clock advance, got {other:?}"),
    };
    assert!(wait_dur >= Duration::from_millis(10));

    ctrl.advance_clock(wait_dur);
    let frame1 = match ctrl.poll_video().unwrap() {
        VideoStep::Present {
            frame,
            dropped_late,
            ..
        } => {
            assert_eq!(dropped_late, 0);
            frame
        }
        other => panic!("expected Present after waiting {wait_dur:?}, got {other:?}"),
    };
    assert_eq!(frame1.width, 320);

    // Jump clock far ahead (250 ms) to exercise late-frame dropping.
    ctrl.advance_clock(Duration::from_millis(250));
    match ctrl.poll_video().unwrap() {
        VideoStep::Present {
            frame,
            dropped_late,
            ..
        } => {
            assert_eq!(frame.width, 320);
            assert!(
                dropped_late > 0,
                "expected dropped_late > 0 after 250 ms jump"
            );
            assert_eq!(ctrl.dropped_video_frames(), dropped_late as u64);
        }
        other => panic!("expected Present after clock jump, got {other:?}"),
    }
}

#[test]
fn av_sync_seek_resets_queues_and_clock() {
    let mov_path = asset_path("synth_64x64_h264_pcm.mov");
    if !mov_path.exists() {
        return;
    }

    let src = FileSource::open(&mov_path).unwrap();
    let mut ctrl = PlaybackController::open_mp4_builtin(src, SyncConfig::default()).unwrap();
    ctrl.play();

    // Consume some audio and video so clock and queues are non-zero.
    for _ in 0..8 {
        let _ = ctrl.pull_audio().unwrap();
        if let VideoStep::Wait(w) = ctrl.poll_video().unwrap() {
            ctrl.advance_clock(w);
        }
    }
    assert!(ctrl.clock().position_us() > 0);

    ctrl.seek(Timestamp::new(0, TimeBase::MICROSECONDS), true, None)
        .unwrap();
    assert_eq!(ctrl.clock().position_us(), 0);
    assert_eq!(ctrl.queued_audio_frames(), 0);

    match ctrl.poll_video().unwrap() {
        VideoStep::Present { frame, .. } => {
            assert_eq!(frame.width, 64);
            assert_eq!(frame.height, 64);
        }
        VideoStep::Wait(w) => {
            ctrl.advance_clock(w);
            assert!(matches!(
                ctrl.poll_video().unwrap(),
                VideoStep::Present { .. }
            ));
        }
        other => panic!("expected video frame after seek to 0, got {other:?}"),
    }
}

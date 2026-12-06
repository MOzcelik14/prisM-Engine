//! Integration tests verifying `triM.` migration readiness and Phase 4 exit criteria:
//! - 60+ minute synthetic A/V timeline zero-drift integer timestamp alignment
//! - Deterministic `UnsupportedFormat` / `UnsupportedCodec` error handling
//! - Multi-clip parallel decode under `Send + Sync`
//! - Sustained scrubbing/playback soak loop with deterministic repeated seeks

use std::path::{Path, PathBuf};

use media_codecs::{CodecRegistry, DecodedFrame, register_builtin_decoders};
use media_core::{CodecId, CodecParameters, MediaError, MediaType, TimeBase, Timestamp};
use media_engine::{ClockSource, MediaClock, MediaSession};
use media_io::MemorySource;

fn asset_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-assets")
        .join(name)
}

#[test]
fn av_sync_60_min_synthetic_timeline_zero_drift() {
    // 65 minutes = 3900 seconds:
    // - Audio: 48 kHz, 1024 samples/packet -> 182,813 packets (> 65 min)
    // - Video: 90 kHz, 30 fps (3000 ticks/frame) -> 117,000 frames
    let audio_tb = TimeBase::new(1, 48_000).expect("valid audio timebase");
    let video_tb = TimeBase::new(1, 90_000).expect("valid video timebase");

    let mut clock = MediaClock::new(ClockSource::Audio);
    clock.play();

    let total_audio_packets: i64 = 182_814;
    for i in 0..total_audio_packets {
        let audio_pts = Timestamp::new(i * 1024, audio_tb);
        clock
            .sync_to_audio(audio_pts)
            .expect("audio timestamp should sync");
    }

    let expected_end_us = (total_audio_packets - 1) * 1024 * 1_000_000 / 48_000;
    assert_eq!(clock.position_us(), expected_end_us);
    assert!(clock.position_us() >= 3_900_000_000);

    // Check exact integer alignment at 5-minute intervals up to 65 minutes (0..=65 min).
    for minute in (0..=65).step_by(5) {
        let audio_samples = i64::from(minute) * 60 * 48_000;
        let video_ticks = i64::from(minute) * 60 * 90_000;

        let audio_stamp = Timestamp::new(audio_samples, audio_tb);
        let video_stamp = Timestamp::new(video_ticks, video_tb);

        let audio_us = audio_stamp
            .rescale_to(TimeBase::MICROSECONDS)
            .expect("valid audio us");
        let video_us = video_stamp
            .rescale_to(TimeBase::MICROSECONDS)
            .expect("valid video us");
        assert_eq!(
            audio_us.value, video_us.value,
            "zero-drift alignment failed at minute {minute}"
        );

        clock
            .sync_to_audio(audio_stamp)
            .expect("sync at minute mark");
        assert_eq!(clock.position_us(), video_us.value);
    }
}

#[test]
fn unsupported_format_and_codec_return_deterministic_errors() {
    // Unknown container bytes should fail deterministically with UnsupportedFormat.
    let avi_header = b"RIFF\x24\x00\x00\x00AVI LIST\x00\x00\x00\x00hdrl";
    let Err(err) = MediaSession::open_auto_builtin(MemorySource::from_vec(avi_header.to_vec()))
    else {
        panic!("unknown container must not open");
    };
    assert!(
        matches!(err, MediaError::UnsupportedFormat(_)),
        "expected UnsupportedFormat, got {err:?}"
    );

    // Built-in registry should reject unsupported codecs with UnsupportedCodec.
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);

    for codec in [CodecId::Vp9, CodecId::Av1, CodecId::H265] {
        assert!(!registry.supports_decoder(&codec));
        let params = CodecParameters::new(codec.clone());
        let Err(err) = registry.create_decoder(&params) else {
            panic!("unsupported codec {codec} should fail");
        };
        assert!(
            matches!(err, MediaError::UnsupportedCodec(_)),
            "expected UnsupportedCodec for {codec}, got {err:?}"
        );
    }
}

#[test]
fn multi_clip_parallel_decode_send_sync() {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}

    let mp4_path = asset_path("synth_64x64_baseline_gop.mp4");
    if !mp4_path.exists() {
        return;
    }

    // Verify CodecRegistry is Send + Sync and multiple threads can open & decode clips concurrently.
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);
    assert_send_sync(&registry);

    let results: Vec<usize> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let path = &mp4_path;
            handles.push(scope.spawn(move || {
                let mut session =
                    MediaSession::open_path_builtin(path).expect("open mp4 in worker thread");
                let mut video_frames = 0_usize;
                while let Ok((_, frame)) = session.next_frame() {
                    if let DecodedFrame::Video(vf) = frame {
                        assert_eq!(vf.width, 64);
                        assert_eq!(vf.height, 64);
                        video_frames += 1;
                    }
                }
                video_frames
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("worker thread panicked"))
            .collect()
    });

    assert!(results[0] > 0);
    for count in &results {
        assert_eq!(*count, results[0]);
    }
}

#[test]
fn sustained_scrubbing_and_playback_soak() {
    let mp4_path = asset_path("synth_64x64_main_cabac_bframes.mp4");
    if !mp4_path.exists() {
        return;
    }

    let mut session = MediaSession::open_path_builtin(&mp4_path).expect("open mp4 for soak");
    let video_stream = session
        .media_info()
        .streams
        .iter()
        .find(|s| s.media_type == MediaType::Video)
        .expect("video stream");
    let stream_id = video_stream.id;
    let time_base = video_stream.time_base;

    let ts_from_ms = |ms: i64| -> Timestamp {
        Timestamp::new(ms, TimeBase::MILLIS)
            .rescale_to(time_base)
            .expect("rescale ms to stream time_base")
    };

    // Collect reference frame at ~0.5s first.
    let reference = session
        .seek_frame_accurate(stream_id, ts_from_ms(500), None)
        .expect("initial seek")
        .expect("target frame");

    // Perform 120 repeated scrub seeks across multiple positions without leaks or drift.
    let targets_ms = [0_i64, 250, 500, 750, 100, 500];
    for iter in 0..120 {
        let ms = targets_ms[iter % targets_ms.len()];
        let (_, frame) = session
            .seek_frame_accurate(stream_id, ts_from_ms(ms), None)
            .expect("scrub seek")
            .expect("decoded frame on scrub");

        if ms == 500 {
            match (&frame, &reference.1) {
                (DecodedFrame::Video(actual), DecodedFrame::Video(expected)) => {
                    assert_eq!(actual.buffer, expected.buffer);
                }
                _ => panic!("expected video frame on seek"),
            }
        }
    }
}

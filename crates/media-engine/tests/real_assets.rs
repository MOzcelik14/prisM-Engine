//! Reference integration tests against locally generated synthetic MP4/MOV fixtures.
//!
//! Run `./scripts/gen_test_assets.sh` to generate fixtures in `target/test-assets/`.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;

use media_audio::SampleFormat;
use media_codecs::DecodedFrame;
use media_container::{Demuxer, MkvDemuxer, Mp4Muxer, Muxer, open_demuxer};
use media_core::{CodecId, MediaError, Timestamp};
use media_engine::{
    ClockSource, MediaSession, PlaybackController, SyncConfig, VideoStep, remux_to_mp4,
};
use media_io::{FileSource, MemorySource};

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

    let yuv_path = asset_path("synth_64x64_baseline_intra.yuv");
    if yuv_path.exists() {
        let ref_yuv = std::fs::read(&yuv_path).unwrap();
        let frame_bytes = 64 * 64 * 3 / 2;
        assert_eq!(ref_yuv.len(), 5 * frame_bytes);
        for (idx, vf) in frames.iter().enumerate() {
            let off = idx * frame_bytes;
            let yp = &vf.buffer.planes()[0];
            let up = &vf.buffer.planes()[1];
            let vp = &vf.buffer.planes()[2];
            let psnr = y_psnr(yp.data(), yp.stride(), &ref_yuv[off..off + 64 * 64]);
            let psnr_u = plane_psnr(
                up.data(),
                up.stride(),
                &ref_yuv[off + 64 * 64..off + 64 * 64 + 32 * 32],
                32,
                32,
            );
            let psnr_v = plane_psnr(
                vp.data(),
                vp.stride(),
                &ref_yuv[off + 64 * 64 + 32 * 32..off + frame_bytes],
                32,
                32,
            );
            assert!(
                psnr > 25.0,
                "intra frame {idx} Y PSNR too low: {psnr:.2} dB"
            );
            assert!(
                psnr_u > 25.0,
                "intra frame {idx} U PSNR too low: {psnr_u:.2} dB"
            );
            assert!(
                psnr_v > 25.0,
                "intra frame {idx} V PSNR too low: {psnr_v:.2} dB"
            );
        }
    }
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

#[test]
fn real_x264_baseline_gop_mp4_demux_and_decode() {
    let mp4_path = asset_path("synth_64x64_baseline_gop.mp4");
    if !mp4_path.exists() {
        return;
    }

    let src = FileSource::open(&mp4_path).unwrap();
    let mut session = MediaSession::open_mp4_builtin(src).unwrap();

    let mut frames = Vec::new();
    loop {
        match session.next_frame() {
            Ok((_id, DecodedFrame::Video(vf))) => frames.push(vf),
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!(
                "decode failed on real x264 GOP MP4 after {} frames: {e}",
                frames.len()
            ),
        }
    }
    assert_eq!(frames.len(), 5);

    let yuv_path = asset_path("synth_64x64_baseline_gop.yuv");
    if yuv_path.exists() {
        let ref_yuv = std::fs::read(&yuv_path).unwrap();
        let frame_bytes = 64 * 64 * 3 / 2;
        assert_eq!(ref_yuv.len(), 5 * frame_bytes);
        for (idx, vf) in frames.iter().enumerate() {
            let off = idx * frame_bytes;
            let yp = &vf.buffer.planes()[0];
            let psnr = y_psnr(yp.data(), yp.stride(), &ref_yuv[off..off + 64 * 64]);
            assert!(psnr > 25.0, "gop frame {idx} Y PSNR too low: {psnr:.2} dB");
        }
    }
}

#[test]
fn real_x264_h264_aac_mp4_demux_and_decode() {
    let mp4_path = asset_path("synth_64x64_h264_aac.mp4");
    if !mp4_path.exists() {
        return;
    }

    let src = FileSource::open(&mp4_path).unwrap();
    let mut session = MediaSession::open_mp4_builtin(src).unwrap();
    {
        let info = session.media_info();
        assert_eq!(info.format_name, "mp4");
        assert_eq!(info.video_streams().count(), 1);
        let a_stream = info.audio_streams().next().unwrap();
        assert_eq!(a_stream.codec.codec_id, CodecId::Aac);
        assert!(
            !a_stream.codec.extra_data.is_empty(),
            "MP4 esds AudioSpecificConfig must be extracted"
        );
    }

    let mut v_frames = Vec::new();
    let mut a_samples = Vec::new();
    let mut a_count = 0_usize;
    loop {
        match session.next_frame() {
            Ok((_id, DecodedFrame::Video(vf))) => v_frames.push(vf),
            Ok((_id, DecodedFrame::Audio(af))) => {
                a_count += 1;
                assert_eq!(af.sample_rate, 48_000);
                assert_eq!(af.channel_layout.channels(), 2);
                assert_eq!(af.sample_format, SampleFormat::F32);
                let plane = af.buffer.plane(0).unwrap();
                for chunk in plane.chunks_exact(4) {
                    a_samples.push(f32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
                }
            }
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("decode failed on real H.264+AAC MP4: {e}"),
        }
    }
    assert_eq!(v_frames.len(), 5);
    assert!(a_count > 0);

    let f32_path = asset_path("synth_64x64_h264_aac.f32");
    if f32_path.exists() {
        let ref_bytes = std::fs::read(&f32_path).unwrap();
        let ref_samples: Vec<f32> = ref_bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();

        // Account for MP4/AAC encoder priming delay (typically 1024 samples = 2048 stereo floats).
        let mut best_snr = f64::NEG_INFINITY;
        for lag_frames in 0..=2048_usize {
            let off = lag_frames * 2;
            if off >= a_samples.len() {
                break;
            }
            let cmp_len = (a_samples.len() - off).min(ref_samples.len());
            if cmp_len < 4096 {
                break;
            }
            let mut sig_pow = 0.0_f64;
            let mut err_pow = 0.0_f64;
            for (&actual, &expected) in a_samples[off..off + cmp_len]
                .iter()
                .zip(&ref_samples[..cmp_len])
            {
                let e = f64::from(actual) - f64::from(expected);
                let s = f64::from(expected);
                sig_pow += s * s;
                err_pow += e * e;
            }
            if err_pow > 0.0 && sig_pow > 0.0 {
                let snr = 10.0 * (sig_pow / err_pow).log10();
                best_snr = best_snr.max(snr);
            } else if err_pow == 0.0 {
                best_snr = 99.0;
            }
        }
        assert!(
            best_snr > 30.0,
            "decoded AAC-LC SNR against ffmpeg reference too low: {best_snr:.2} dB"
        );
    }
}

fn verify_cabac_mp4_video(mp4_name: &str, yuv_name: &str, check_uv: bool) {
    verify_cabac_mp4_video_frames(mp4_name, yuv_name, check_uv, 5);
}

fn verify_cabac_mp4_video_frames(
    mp4_name: &str,
    yuv_name: &str,
    check_uv: bool,
    expected_frames: usize,
) {
    verify_cabac_mp4_video_dims(mp4_name, yuv_name, check_uv, expected_frames, 64, 64);
}

fn verify_cabac_mp4_video_dims(
    mp4_name: &str,
    yuv_name: &str,
    check_uv: bool,
    expected_frames: usize,
    width: u32,
    height: u32,
) {
    let mp4_path = asset_path(mp4_name);
    if !mp4_path.exists() {
        return;
    }

    let src = FileSource::open(&mp4_path).unwrap();
    let mut session = MediaSession::open_mp4_builtin(src).unwrap();

    let mut frames = Vec::new();
    loop {
        match session.next_frame() {
            Ok((_id, DecodedFrame::Video(vf))) => frames.push(vf),
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!(
                "decode failed on {mp4_name} after {} frames: {e}",
                frames.len()
            ),
        }
    }
    assert_eq!(frames.len(), expected_frames);

    let w = usize::try_from(width).unwrap();
    let h = usize::try_from(height).unwrap();
    let y_bytes = w * h;
    let c_w = w / 2;
    let c_h = h / 2;
    let c_bytes = c_w * c_h;
    let yuv_path = asset_path(yuv_name);
    if yuv_path.exists() {
        let ref_yuv = std::fs::read(&yuv_path).unwrap();
        let frame_bytes = y_bytes + 2 * c_bytes;
        assert_eq!(ref_yuv.len(), expected_frames * frame_bytes);
        for (idx, vf) in frames.iter().enumerate() {
            assert_eq!(vf.width, width);
            assert_eq!(vf.height, height);
            let off = idx * frame_bytes;
            let yp = &vf.buffer.planes()[0];
            let psnr = plane_psnr(yp.data(), yp.stride(), &ref_yuv[off..off + y_bytes], w, h);
            assert!(
                psnr > 25.0,
                "{mp4_name} frame {idx} Y PSNR too low: {psnr:.2} dB"
            );
            if check_uv {
                let up = &vf.buffer.planes()[1];
                let vp = &vf.buffer.planes()[2];
                let psnr_u = plane_psnr(
                    up.data(),
                    up.stride(),
                    &ref_yuv[off + y_bytes..off + y_bytes + c_bytes],
                    c_w,
                    c_h,
                );
                let psnr_v = plane_psnr(
                    vp.data(),
                    vp.stride(),
                    &ref_yuv[off + y_bytes + c_bytes..off + frame_bytes],
                    c_w,
                    c_h,
                );
                assert!(
                    psnr_u > 25.0,
                    "{mp4_name} frame {idx} U PSNR too low: {psnr_u:.2} dB"
                );
                assert!(
                    psnr_v > 25.0,
                    "{mp4_name} frame {idx} V PSNR too low: {psnr_v:.2} dB"
                );
            }
        }
    }
}

#[test]
fn real_x264_main_cabac_intra_mp4_demux_and_decode() {
    verify_cabac_mp4_video(
        "synth_64x64_main_cabac_intra.mp4",
        "synth_64x64_main_cabac_intra.yuv",
        true,
    );
}

#[test]
fn real_x264_main_cabac_gop_mp4_demux_and_decode() {
    verify_cabac_mp4_video(
        "synth_64x64_main_cabac_gop.mp4",
        "synth_64x64_main_cabac_gop.yuv",
        false,
    );
}

#[test]
fn real_x264_main_cabac_bframes_mp4_demux_and_decode() {
    verify_cabac_mp4_video_frames(
        "synth_64x64_main_cabac_bframes.mp4",
        "synth_64x64_main_cabac_bframes.yuv",
        true,
        8,
    );
}

#[test]
fn real_x264_high_default_mp4_demux_and_decode() {
    verify_cabac_mp4_video_frames(
        "synth_64x64_high_default.mp4",
        "synth_64x64_high_default.yuv",
        true,
        8,
    );
}

#[test]
fn real_x264_high_320x180_cqm_multiref_mp4_demux_and_decode() {
    verify_cabac_mp4_video_dims(
        "synth_320x180_high_cqm_multiref.mp4",
        "synth_320x180_high_cqm_multiref.yuv",
        true,
        12,
        320,
        180,
    );
}

#[test]
fn real_fmp4_h264_aac_demux_decode_and_seek() {
    verify_cabac_mp4_video_frames(
        "synth_64x64_fmp4_h264_aac.mp4",
        "synth_64x64_fmp4_h264_aac.yuv",
        true,
        8,
    );

    let mp4_path = asset_path("synth_64x64_fmp4_h264_aac.mp4");
    if !mp4_path.exists() {
        return;
    }

    let src = FileSource::open(&mp4_path).unwrap();
    let mut session = MediaSession::open_mp4_builtin(src).unwrap();
    let vid_id = session.media_info().video_streams().next().unwrap().id;

    let mut a_count = 0_usize;
    loop {
        match session.next_frame() {
            Ok((_id, DecodedFrame::Audio(_))) => a_count += 1,
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("fMP4 audio decode failed: {e}"),
        }
    }
    assert!(a_count > 0, "expected decoded AAC frames from fMP4");

    session
        .seek_keyframe(
            vid_id,
            media_core::Timestamp::new(250_000, media_core::TimeBase::MICROSECONDS),
        )
        .unwrap();
    let mut tail_v = 0_usize;
    loop {
        match session.next_frame() {
            Ok((id, DecodedFrame::Video(_))) if id == vid_id => tail_v += 1,
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("fMP4 post-seek decode failed: {e}"),
        }
    }
    assert_eq!(tail_v, 4, "expected 4 video frames in second fMP4 fragment");
}

#[test]
fn real_mkv_h264_high_aac_demux_decode_and_seek() {
    let mkv_path = asset_path("synth_64x64_h264_aac.mkv");
    if !mkv_path.exists() {
        return;
    }

    let mut session = MediaSession::open_mkv_builtin(FileSource::open(&mkv_path).unwrap()).unwrap();
    assert_eq!(session.media_info().format_name, "matroska");
    let vid_id = session.media_info().video_streams().next().unwrap().id;

    let mut v_frames = Vec::new();
    let mut a_count = 0_usize;
    loop {
        match session.next_frame() {
            Ok((id, DecodedFrame::Video(vf))) if id == vid_id => v_frames.push(vf),
            Ok((_id, DecodedFrame::Audio(_))) => a_count += 1,
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("MKV decode failed: {e}"),
        }
    }
    assert_eq!(v_frames.len(), 8);
    assert!(a_count > 0, "expected decoded AAC frames from MKV");

    let yuv_path = asset_path("synth_64x64_h264_aac_mkv.yuv");
    if yuv_path.exists() {
        let ref_yuv = std::fs::read(&yuv_path).unwrap();
        let frame_bytes = 64 * 64 * 3 / 2;
        assert_eq!(ref_yuv.len(), 8 * frame_bytes);
        for (idx, vf) in v_frames.iter().enumerate() {
            let off = idx * frame_bytes;
            let yp = &vf.buffer.planes()[0];
            let up = &vf.buffer.planes()[1];
            let vp = &vf.buffer.planes()[2];
            let psnr_y = y_psnr(yp.data(), yp.stride(), &ref_yuv[off..off + 64 * 64]);
            let psnr_u = plane_psnr(
                up.data(),
                up.stride(),
                &ref_yuv[off + 64 * 64..off + 64 * 64 + 32 * 32],
                32,
                32,
            );
            let psnr_v = plane_psnr(
                vp.data(),
                vp.stride(),
                &ref_yuv[off + 64 * 64 + 32 * 32..off + frame_bytes],
                32,
                32,
            );
            assert!(psnr_y > 25.0, "MKV frame {idx} Y PSNR {psnr_y:.2} dB");
            assert!(psnr_u > 25.0, "MKV frame {idx} U PSNR {psnr_u:.2} dB");
            assert!(psnr_v > 25.0, "MKV frame {idx} V PSNR {psnr_v:.2} dB");
        }
    }

    // Seek to second GOP keyframe region and decode to EndOfStream cleanly.
    let seek_pts = v_frames[4].info.pts.unwrap_or(160);
    session
        .seek_keyframe(vid_id, Timestamp::new(seek_pts, v_frames[4].info.time_base))
        .unwrap();
    let mut tail_v = 0_usize;
    loop {
        match session.next_frame() {
            Ok((id, DecodedFrame::Video(_))) if id == vid_id => tail_v += 1,
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("MKV post-seek decode failed: {e}"),
        }
    }
    assert!(
        (1..=8).contains(&tail_v),
        "unexpected post-seek MKV count: {tail_v}"
    );

    // Synchronized A/V playback controller over MKV.
    let mut ctrl = PlaybackController::open_mkv_builtin(
        FileSource::open(&mkv_path).unwrap(),
        SyncConfig::default(),
    )
    .unwrap();
    ctrl.play();
    let mut audio_eof = false;
    let mut presented = 0_usize;
    let mut reached_eos = false;
    for _ in 0..500 {
        if !audio_eof && ctrl.pull_audio().unwrap().is_none() {
            audio_eof = true;
        }
        match ctrl.poll_video().unwrap() {
            VideoStep::Present { .. } => presented += 1,
            VideoStep::Wait(wait) => {
                if audio_eof {
                    ctrl.advance_clock(wait.max(std::time::Duration::from_millis(5)));
                }
            }
            VideoStep::EndOfStream => {
                reached_eos = true;
                break;
            }
            VideoStep::Paused => panic!("MKV PlaybackController unexpectedly paused"),
        }
    }
    assert!(reached_eos);
    assert_eq!(presented, 8);
}

#[test]
fn real_mkv_to_mp4_remux_roundtrip_and_decode() {
    let mkv_path = asset_path("synth_64x64_h264_aac.mkv");
    if !mkv_path.exists() {
        return;
    }

    let mut mkv = MkvDemuxer::open(FileSource::open(&mkv_path).unwrap()).unwrap();
    let mut muxer = Mp4Muxer::new(Cursor::new(Vec::new()));
    let mut id_map = HashMap::new();
    for stream in &mkv.media_info().streams {
        let out_id = muxer.add_stream(stream).unwrap();
        id_map.insert(stream.id, out_id);
    }
    muxer.write_header().unwrap();

    loop {
        match mkv.next_packet() {
            Ok(mut pkt) => {
                if let Some(&new_id) = id_map.get(&pkt.stream_id) {
                    pkt.stream_id = new_id;
                    muxer.write_packet(&pkt).unwrap();
                }
            }
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("MKV read during remux failed: {e}"),
        }
    }
    muxer.finalize().unwrap();
    let mp4_bytes = muxer.into_inner().into_inner();

    let mut session = MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4_bytes)).unwrap();
    let vid_id = session.media_info().video_streams().next().unwrap().id;

    let mut v_frames = Vec::new();
    let mut a_count = 0_usize;
    loop {
        match session.next_frame() {
            Ok((id, DecodedFrame::Video(vf))) if id == vid_id => v_frames.push(vf),
            Ok((_id, DecodedFrame::Audio(_))) => a_count += 1,
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("remuxed MP4 decode failed: {e}"),
        }
    }
    assert_eq!(v_frames.len(), 8);
    assert!(a_count > 0, "expected AAC frames from remuxed MP4");

    let yuv_path = asset_path("synth_64x64_h264_aac_mkv.yuv");
    if yuv_path.exists() {
        let ref_yuv = std::fs::read(&yuv_path).unwrap();
        let frame_bytes = 64 * 64 * 3 / 2;
        assert_eq!(ref_yuv.len(), 8 * frame_bytes);
        for (idx, vf) in v_frames.iter().enumerate() {
            let off = idx * frame_bytes;
            let yp = &vf.buffer.planes()[0];
            let up = &vf.buffer.planes()[1];
            let vp = &vf.buffer.planes()[2];
            let psnr_y = y_psnr(yp.data(), yp.stride(), &ref_yuv[off..off + 64 * 64]);
            let psnr_u = plane_psnr(
                up.data(),
                up.stride(),
                &ref_yuv[off + 64 * 64..off + 64 * 64 + 32 * 32],
                32,
                32,
            );
            let psnr_v = plane_psnr(
                vp.data(),
                vp.stride(),
                &ref_yuv[off + 64 * 64 + 32 * 32..off + frame_bytes],
                32,
                32,
            );
            assert!(
                psnr_y > 25.0,
                "Remuxed MP4 frame {idx} Y PSNR {psnr_y:.2} dB"
            );
            assert!(
                psnr_u > 25.0,
                "Remuxed MP4 frame {idx} U PSNR {psnr_u:.2} dB"
            );
            assert!(
                psnr_v > 25.0,
                "Remuxed MP4 frame {idx} V PSNR {psnr_v:.2} dB"
            );
        }
    }

    let seek_pts = v_frames[4].info.pts.unwrap_or(160);
    session
        .seek_keyframe(vid_id, Timestamp::new(seek_pts, v_frames[4].info.time_base))
        .unwrap();
    let mut tail_v = 0_usize;
    loop {
        match session.next_frame() {
            Ok((id, DecodedFrame::Video(_))) if id == vid_id => tail_v += 1,
            Ok(_) => {}
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("remuxed MP4 post-seek decode failed: {e}"),
        }
    }
    assert!(
        (1..=8).contains(&tail_v),
        "unexpected post-seek count in remuxed MP4: {tail_v}"
    );
}

#[test]
fn real_open_path_auto_and_remux_helper() {
    assert!(matches!(
        open_demuxer(MemorySource::from_slice(b"not a container format")),
        Err(MediaError::UnsupportedFormat(_))
    ));

    let checks = [
        ("synth_64x64_high_default.mp4", "mp4", 8_usize),
        ("synth_64x64_h264_aac.mkv", "matroska", 8_usize),
        ("synth_64x64_h264_pcm.mov", "mov", 5_usize),
    ];
    for (filename, expected_fmt, expected_v) in checks {
        let path = asset_path(filename);
        if !path.exists() {
            continue;
        }
        let mut session = MediaSession::open_path_builtin(&path).unwrap();
        assert_eq!(session.media_info().format_name, expected_fmt);
        let mut v_count = 0_usize;
        loop {
            match session.next_frame() {
                Ok((_id, DecodedFrame::Video(_))) => v_count += 1,
                Ok(_) => {}
                Err(MediaError::EndOfStream) => break,
                Err(e) => panic!("auto path decode failed on {filename}: {e}"),
            }
        }
        assert_eq!(v_count, expected_v, "unexpected video count on {filename}");
    }

    let mkv_path = asset_path("synth_64x64_h264_aac.mkv");
    if mkv_path.exists() {
        let ctrl = PlaybackController::open_path_builtin(&mkv_path, SyncConfig::default()).unwrap();
        assert_eq!(ctrl.clock().source(), ClockSource::Audio);

        let mut src_demuxer = open_demuxer(FileSource::open(&mkv_path).unwrap()).unwrap();
        let mut out_buf = Cursor::new(Vec::new());
        let stats = remux_to_mp4(&mut src_demuxer, &mut out_buf).unwrap();
        assert_eq!(stats.streams, 2);
        assert!(stats.packets > 8);
        assert!(stats.bytes > 0);

        let mut session =
            MediaSession::open_auto_builtin(MemorySource::from_vec(out_buf.into_inner())).unwrap();
        assert_eq!(session.media_info().format_name, "mp4");
        let mut v_count = 0_usize;
        loop {
            match session.next_frame() {
                Ok((_id, DecodedFrame::Video(_))) => v_count += 1,
                Ok(_) => {}
                Err(MediaError::EndOfStream) => break,
                Err(e) => panic!("decode failed on remuxed buffer: {e}"),
            }
        }
        assert_eq!(v_count, 8);
    }
}

fn y_psnr(data: &[u8], stride: usize, ref_y: &[u8]) -> f64 {
    plane_psnr(data, stride, ref_y, 64, 64)
}

#[allow(clippy::cast_precision_loss)]
fn plane_psnr(data: &[u8], stride: usize, ref_plane: &[u8], w: usize, h: usize) -> f64 {
    let mut sse = 0_f64;
    for y in 0..h {
        for x in 0..w {
            let diff = f64::from(data[y * stride + x]) - f64::from(ref_plane[y * w + x]);
            sse += diff * diff;
        }
    }
    if sse == 0.0 {
        return 99.0;
    }
    let mse = sse / ((w * h) as f64);
    10.0 * (255.0 * 255.0 / mse).log10()
}

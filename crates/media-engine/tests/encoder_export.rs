//! End-to-end tests for native `H264Encoder`, `PcmEncoder`, `CodecRegistry`,
//! and MP4 export (`Mp4Muxer` -> `MediaSession::open_mp4_builtin`).

use std::io::Cursor;

use media_audio::{AudioFrame, ChannelLayout, SampleFormat, SampleLayout};
use media_codecs::{
    AacDecoder, AacEncoder, AacEncoderConfig, CodecRegistry, DecodedFrame, Decoder, Encoder,
    H264Encoder, H264EncoderConfig, PcmEncoder, h264::H264Decoder, register_builtin_encoders,
};
use media_container::{Mp4Muxer, Muxer};
use media_core::{
    AudioParameters, CodecId, CodecParameters, FrameInfo, MediaError, MediaType, Metadata, Stream,
    StreamId, TimeBase,
};
use media_engine::{CancellationToken, ExportConfig, ExportSession, MediaSession};
use media_io::MemorySource;
use media_video::{FramePool, PixelFormat, VideoFrame, VideoFramePool};

fn make_gradient_yuv420p(width: u32, height: u32, offset: u8, info: FrameInfo) -> VideoFrame {
    let mut frame = VideoFrame::allocate(width, height, PixelFormat::Yuv420p, info).expect("alloc");
    let w = width as usize;
    let h = height as usize;
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);

    let planes = frame.buffer.planes_mut();
    let y_stride = planes[0].stride();
    let y_data = planes[0].data_mut();
    for r in 0..h {
        for c in 0..w {
            let val = u8::try_from((r * 3 + c * 5 + usize::from(offset)) % 220 + 16).unwrap_or(16);
            y_data[r * y_stride + c] = val;
        }
    }

    let u_stride = planes[1].stride();
    let u_data = planes[1].data_mut();
    for r in 0..ch {
        for c in 0..cw {
            u_data[r * u_stride + c] = u8::try_from(100 + (r + c) % 40).unwrap_or(128);
        }
    }

    let v_stride = planes[2].stride();
    let v_data = planes[2].data_mut();
    for r in 0..ch {
        for c in 0..cw {
            v_data[r * v_stride + c] = u8::try_from(140 + (r + c) % 40).unwrap_or(128);
        }
    }

    frame
}

#[test]
fn h264_encoder_lossless_ipcm_roundtrip_odd_dimensions() {
    let tb = TimeBase::new(1, 30).expect("tb");
    let mut info = FrameInfo::new(tb);
    info.pts = Some(0);
    info.duration = Some(1);

    let src = make_gradient_yuv420p(50, 34, 7, info);
    let mut cfg = H264EncoderConfig::new(50, 34);
    cfg.qp = 0; // Lossless I_PCM
    let mut enc = H264Encoder::new(cfg).expect("new encoder");
    let params = enc.codec_parameters(30, 1);

    enc.send_frame(&DecodedFrame::Video(src.clone()))
        .expect("send");
    let pkt = enc.receive_packet().expect("pkt");

    let mut dec = H264Decoder::new(&params).expect("decoder");
    dec.send_packet(&pkt).expect("dec send");
    dec.flush().expect("dec flush");
    let DecodedFrame::Video(out) = dec.receive_frame().expect("dec frame") else {
        panic!("expected video frame");
    };

    assert_eq!(out.width, 50);
    assert_eq!(out.height, 34);
    for p in 0..3 {
        let sp = src.buffer.plane(p).expect("src plane");
        let dp = out.buffer.plane(p).expect("dst plane");
        for r in 0..sp.height() {
            assert_eq!(
                sp.row(r),
                dp.row(r),
                "lossless mismatch at plane {p} row {r}"
            );
        }
    }
}

#[test]
fn h264_encoder_i16x16_cavlc_roundtrip_psnr() {
    let tb = TimeBase::new(1, 30).expect("tb");
    let mut info = FrameInfo::new(tb);
    info.pts = Some(0);
    info.duration = Some(1);

    let src = make_gradient_yuv420p(64, 64, 13, info);
    let mut cfg = H264EncoderConfig::new(64, 64);
    cfg.qp = 18;
    let mut enc = H264Encoder::new(cfg).expect("new encoder");
    let params = enc.codec_parameters(30, 1);

    enc.send_frame(&DecodedFrame::Video(src.clone()))
        .expect("send");
    let pkt = enc.receive_packet().expect("pkt");

    let mut dec = H264Decoder::new(&params).expect("decoder");
    dec.send_packet(&pkt).expect("dec send");
    dec.flush().expect("dec flush");
    let DecodedFrame::Video(out) = dec.receive_frame().expect("dec frame") else {
        panic!("expected video frame");
    };

    assert_eq!(out.width, 64);
    assert_eq!(out.height, 64);

    let sp = src.buffer.plane(0).expect("src y");
    let dp = out.buffer.plane(0).expect("dst y");
    let mut sse = 0_u64;
    for r in 0..64 {
        let sr = sp.row(r).expect("sr");
        let dr = dp.row(r).expect("dr");
        for c in 0..64 {
            let diff = i64::from(sr[c]) - i64::from(dr[c]);
            sse += u64::try_from(diff * diff).unwrap_or(0);
        }
    }
    let mse = f64::from(u32::try_from(sse).expect("sse fits u32")) / (64.0 * 64.0);
    let psnr = if mse == 0.0 {
        99.0
    } else {
        10.0 * (255.0_f64 * 255.0 / mse).log10()
    };
    assert!(psnr >= 30.0, "expected PSNR >= 30 dB, got {psnr:.2} dB");
}

#[test]
fn end_to_end_encode_and_mux_mp4_roundtrip() {
    let mut registry = CodecRegistry::new();
    register_builtin_encoders(&mut registry);
    assert!(registry.supports_encoder(&CodecId::H264));
    assert!(registry.supports_encoder(&CodecId::Pcm));

    let v_tb = TimeBase::new(1, 30).expect("v_tb");
    let a_tb = TimeBase::new(1, 48_000).expect("a_tb");

    let mut h264_cfg = H264EncoderConfig::new(32, 32);
    h264_cfg.qp = 20;
    h264_cfg.keyframe_interval = 2;
    let mut v_enc = H264Encoder::new(h264_cfg).expect("v_enc");
    let v_params = v_enc.codec_parameters(30, 1);

    let mut pcm_params = CodecParameters::new(CodecId::Pcm);
    pcm_params.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });
    let mut a_enc = PcmEncoder::new(&pcm_params).expect("a_enc");
    let a_out_params = a_enc.codec_parameters();

    let v_stream = Stream {
        id: StreamId(1),
        index: 0,
        media_type: MediaType::Video,
        codec: v_params,
        time_base: v_tb,
        duration: Some(4),
        start_time: Some(0),
        metadata: Metadata::default(),
    };
    let a_stream = Stream {
        id: StreamId(2),
        index: 1,
        media_type: MediaType::Audio,
        codec: a_out_params,
        time_base: a_tb,
        duration: Some(6400),
        start_time: Some(0),
        metadata: Metadata::default(),
    };

    let mut mp4_buf = Cursor::new(Vec::new());
    let mut muxer = Mp4Muxer::new(&mut mp4_buf);
    muxer.add_stream(&v_stream).expect("add video stream");
    muxer.add_stream(&a_stream).expect("add audio stream");
    muxer.write_header().expect("write header");

    for idx in 0..4_i64 {
        let mut v_info = FrameInfo::new(v_tb);
        v_info.pts = Some(idx);
        v_info.duration = Some(1);
        let vf = make_gradient_yuv420p(32, 32, u8::try_from(idx * 17).unwrap_or(0), v_info);
        v_enc.send_frame(&DecodedFrame::Video(vf)).expect("v send");
        let mut v_pkt = v_enc.receive_packet().expect("v pkt");
        v_pkt.stream_id = StreamId(1);
        muxer.write_packet(&v_pkt).expect("mux video");

        let mut a_info = FrameInfo::new(a_tb);
        a_info.pts = Some(idx * 1600);
        a_info.duration = Some(1600);
        let af = AudioFrame::allocate(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::F32,
            SampleLayout::Planar,
            1600,
            a_info,
        )
        .expect("af");
        a_enc.send_frame(&DecodedFrame::Audio(af)).expect("a send");
        let mut a_pkt = a_enc.receive_packet().expect("a pkt");
        a_pkt.stream_id = StreamId(2);
        muxer.write_packet(&a_pkt).expect("mux audio");
    }

    muxer.finalize().expect("finalize mp4");

    let mp4_bytes = mp4_buf.into_inner();
    let mut session =
        MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4_bytes)).expect("open exported");
    assert_eq!(session.media_info().streams.len(), 2);

    let mut decoded_video = 0_usize;
    let mut decoded_audio = 0_usize;
    while let Ok((_, frame)) = session.next_frame() {
        match frame {
            DecodedFrame::Video(vf) => {
                assert_eq!(vf.width, 32);
                assert_eq!(vf.height, 32);
                decoded_video += 1;
            }
            DecodedFrame::Audio(af) => {
                assert_eq!(af.sample_rate, 48_000);
                assert_eq!(af.num_samples, 1600);
                decoded_audio += 1;
            }
        }
    }
    assert_eq!(decoded_video, 4);
    assert_eq!(decoded_audio, 4);
}

#[test]
fn aac_encoder_to_decoder_sine_roundtrip() {
    let mut registry = CodecRegistry::new();
    register_builtin_encoders(&mut registry);
    assert!(registry.supports_encoder(&CodecId::Aac));

    let sample_rate = 48_000_u32;
    let tb = TimeBase::new(1, sample_rate).expect("tb");
    let mut enc = AacEncoder::new(AacEncoderConfig::new(sample_rate, 2)).expect("aac enc");
    let params = enc.codec_parameters();
    let mut dec = AacDecoder::new(&params).expect("aac dec");

    // Feed 3 frames (3072 samples) of 440 Hz stereo sine wave
    for frame_idx in 0..3_i64 {
        let mut info = FrameInfo::new(tb);
        info.pts = Some(frame_idx * 1024);
        info.duration = Some(1024);
        let mut af = AudioFrame::allocate(
            sample_rate,
            ChannelLayout::Stereo,
            SampleFormat::F32,
            SampleLayout::Planar,
            1024,
            info,
        )
        .expect("af");
        for ch in 0..2 {
            let plane = &mut af.buffer.planes_mut()[ch];
            for (i, chunk) in plane.chunks_exact_mut(4).enumerate() {
                let n =
                    u16::try_from(frame_idx * 1024 + i64::try_from(i).unwrap_or(0)).unwrap_or(0);
                let t = f32::from(n) / 48_000.0_f32;
                let val = 0.4_f32 * (2.0_f32 * std::f32::consts::PI * 440.0_f32 * t).sin();
                chunk.copy_from_slice(&val.to_le_bytes());
            }
        }
        enc.send_frame(&DecodedFrame::Audio(af)).expect("enc send");
        let pkt = enc.receive_packet().expect("enc pkt");
        dec.send_packet(&pkt).expect("dec send");
    }
    enc.flush().expect("enc flush");
    dec.flush().expect("dec flush");

    let mut total_energy = 0.0_f64;
    let mut decoded_frames = 0_usize;
    while let Ok(DecodedFrame::Audio(out)) = dec.receive_frame() {
        assert_eq!(out.sample_rate, sample_rate);
        assert_eq!(out.num_samples, 1024);
        let p0 = out.buffer.plane(0).expect("ch0");
        for chunk in p0.chunks_exact(4) {
            let s = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            assert!(s.is_finite());
            total_energy += f64::from(s) * f64::from(s);
        }
        decoded_frames += 1;
    }
    assert_eq!(decoded_frames, 3);
    assert!(
        total_energy > 1.0,
        "expected non-silent decoded sine energy, got {total_energy}"
    );
}

#[test]
fn export_session_h264_aac_mp4_roundtrip_and_cancel() {
    let mut cfg = ExportConfig::new(32, 32, 30, 1);
    cfg.video.qp = 20;
    cfg.audio = Some(AacEncoderConfig::new(48_000, 2));

    let mut buf = Cursor::new(Vec::new());
    let mut session = ExportSession::new(&mut buf, cfg.clone()).expect("export session");
    let v_tb = TimeBase::new(1, 30).expect("v_tb");
    let a_tb = TimeBase::new(1, 48_000).expect("a_tb");

    for idx in 0..3_i64 {
        let mut v_info = FrameInfo::new(v_tb);
        v_info.pts = Some(idx);
        v_info.duration = Some(1);
        let vf = make_gradient_yuv420p(32, 32, u8::try_from(idx * 23).unwrap_or(0), v_info);
        session.push_video(&vf, None).expect("push video");

        let mut a_info = FrameInfo::new(a_tb);
        a_info.pts = Some(idx * 1024);
        a_info.duration = Some(1024);
        let af = AudioFrame::allocate(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::F32,
            SampleLayout::Planar,
            1024,
            a_info,
        )
        .expect("af");
        session.push_audio(&af, None).expect("push audio");
    }

    let stats = session.finish(None).expect("finish");
    assert_eq!(stats.video_packets, 3);
    assert_eq!(stats.audio_packets, 3);

    let mp4_bytes = buf.into_inner();
    let mut dec_session = MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4_bytes.clone()))
        .expect("open exported");
    let mut v_count = 0_usize;
    let mut a_count = 0_usize;
    while let Ok((_, frame)) = dec_session.next_frame() {
        match frame {
            DecodedFrame::Video(_) => v_count += 1,
            DecodedFrame::Audio(_) => a_count += 1,
        }
    }
    assert_eq!(v_count, 3);
    assert_eq!(a_count, 3);

    // Verify pooled RGBA decode + zero-copy GPU FrameUploadView on exported MP4
    let pool = VideoFramePool::new(4, 16 * 1024 * 1024);
    let mut pooled_session =
        MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4_bytes)).expect("open pooled");
    let (_, rgba_frame) = pooled_session
        .next_video_frame_rgba_pooled(&pool)
        .expect("next_video_frame_rgba_pooled");
    let upload_view = rgba_frame.as_upload_view();
    assert_eq!(upload_view.format, PixelFormat::Rgba8);
    assert_eq!(upload_view.planes.len(), 1);
    pool.release(rgba_frame);
    assert_eq!(pool.stats().cached_frames, 1);

    // Verify cooperative cancellation aborts deterministically
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut cancel_buf = Cursor::new(Vec::new());
    let mut cancel_session = ExportSession::new(&mut cancel_buf, cfg).expect("cancel session");
    let vf = make_gradient_yuv420p(32, 32, 0, FrameInfo::new(v_tb));
    let err = cancel_session
        .push_video(&vf, Some(&cancel))
        .expect_err("cancelled export should fail");
    assert!(matches!(err, MediaError::Cancelled));
}

#[test]
fn export_session_writes_mkv_and_wav_export_session_roundtrips() {
    use media_engine::{ExportContainer, WavExportSession};

    let mut cfg = ExportConfig::new(32, 32, 30, 1);
    cfg.container = ExportContainer::Mkv;
    cfg.audio = Some(AacEncoderConfig::new(48_000, 2));

    let v_tb = TimeBase::new(1, 30).unwrap();
    let a_tb = TimeBase::new(1, 48_000).unwrap();
    let mut mkv_buf = Cursor::new(Vec::new());
    let mut session = ExportSession::new(&mut mkv_buf, cfg).expect("mkv export session");
    for i in 0..2_i64 {
        let mut info = FrameInfo::new(v_tb);
        info.pts = Some(i);
        info.duration = Some(1);
        session
            .push_video(
                &make_gradient_yuv420p(32, 32, u8::try_from(i * 20).unwrap_or(0), info),
                None,
            )
            .expect("push video");

        let mut a_info = FrameInfo::new(a_tb);
        a_info.pts = Some(i * 1024);
        a_info.duration = Some(1024);
        let af = AudioFrame::allocate(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::F32,
            SampleLayout::Interleaved,
            1024,
            a_info,
        )
        .unwrap();
        session.push_audio(&af, None).expect("push audio");
    }
    let stats = session.finish(None).expect("finish mkv");
    assert_eq!(stats.video_packets, 2);
    assert_eq!(stats.audio_packets, 2);

    let mut dec_mkv = MediaSession::open_mkv_builtin(MemorySource::from_vec(mkv_buf.into_inner()))
        .expect("open exported mkv");
    let mut v_cnt = 0_usize;
    let mut a_cnt = 0_usize;
    while let Ok((_, frame)) = dec_mkv.next_frame() {
        match frame {
            DecodedFrame::Video(_) => v_cnt += 1,
            DecodedFrame::Audio(_) => a_cnt += 1,
        }
    }
    assert_eq!(v_cnt, 2);
    assert_eq!(a_cnt, 2);

    let mut wav_buf = Cursor::new(Vec::new());
    let mut wav = WavExportSession::new(&mut wav_buf, 48_000, 2).expect("wav session");
    let mut a_info = FrameInfo::new(a_tb);
    a_info.pts = Some(0);
    a_info.duration = Some(1024);
    let wav_af = AudioFrame::allocate(
        48_000,
        ChannelLayout::Stereo,
        SampleFormat::F32,
        SampleLayout::Interleaved,
        1024,
        a_info,
    )
    .unwrap();
    wav.push_audio(&wav_af, None).expect("push wav audio");
    assert_eq!(wav.finish(None).expect("finish wav"), 1);

    let mut dec_wav = MediaSession::open_auto_builtin(MemorySource::from_vec(wav_buf.into_inner()))
        .expect("open exported wav");
    let (_, frame) = dec_wav.next_frame().expect("decode wav");
    assert!(matches!(frame, DecodedFrame::Audio(_)));
}

#[test]
fn export_session_writes_webm_av1_opus_and_roundtrips() {
    use media_core::CodecId;
    use media_engine::CancellationToken;

    let tmp_dir = std::env::temp_dir();
    let webm_path = tmp_dir.join(format!("prism_test_export_{}.webm", std::process::id()));

    let cfg = ExportConfig::new_webm(64, 64, 30, 1);
    let v_tb = TimeBase::new(1, 30).unwrap();
    let a_tb = TimeBase::new(1, 48_000).unwrap();

    let mut session = ExportSession::create(&webm_path, cfg.clone()).expect("webm export session");
    for i in 0..4_i64 {
        let mut info = FrameInfo::new(v_tb);
        info.pts = Some(i);
        info.duration = Some(1);
        session
            .push_video(
                &make_gradient_yuv420p(64, 64, u8::try_from(i * 25).unwrap_or(0), info),
                None,
            )
            .expect("push webm video");

        let mut a_info = FrameInfo::new(a_tb);
        a_info.pts = Some(i * 960);
        a_info.duration = Some(960);
        let mut af = AudioFrame::allocate(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::F32,
            SampleLayout::Interleaved,
            960,
            a_info,
        )
        .unwrap();
        if let Some(plane) = af.buffer.planes_mut().first_mut() {
            for (idx, chunk) in plane.chunks_exact_mut(8).enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let sample = ((idx as f32) * 0.05).sin() * 0.25;
                let bytes = sample.to_le_bytes();
                chunk[..4].copy_from_slice(&bytes);
                chunk[4..].copy_from_slice(&bytes);
            }
        }
        session.push_audio(&af, None).expect("push webm audio");
    }

    let stats = session.finish(None).expect("finish webm");
    assert_eq!(stats.video_packets, 4);
    assert_eq!(stats.audio_packets, 4);

    let mut dec = MediaSession::open_path_builtin(&webm_path).expect("open exported webm");
    assert_eq!(dec.media_info().format_name, "webm");
    assert!(
        dec.media_info()
            .streams
            .iter()
            .any(|s| s.codec.codec_id == CodecId::Av1)
    );
    assert!(
        dec.media_info()
            .streams
            .iter()
            .any(|s| s.codec.codec_id == CodecId::Opus)
    );

    let mut v_cnt = 0_usize;
    let mut a_cnt = 0_usize;
    while let Ok((_, frame)) = dec.next_frame() {
        match frame {
            DecodedFrame::Video(vf) => {
                assert_eq!((vf.width, vf.height), (64, 64));
                v_cnt += 1;
            }
            DecodedFrame::Audio(_) => a_cnt += 1,
        }
    }
    assert_eq!(v_cnt, 4);
    assert!(a_cnt >= 4);

    if let Ok(out) = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=format_name:stream=codec_name",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(&webm_path)
        .output()
        && out.status.success()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("webm"), "ffprobe output: {stdout}");
        assert!(stdout.contains("av1"), "ffprobe output: {stdout}");
        assert!(stdout.contains("opus"), "ffprobe output: {stdout}");
    }

    let _ = std::fs::remove_file(&webm_path);

    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut cancel_buf = Cursor::new(Vec::new());
    let mut cancel_sess = ExportSession::new(&mut cancel_buf, cfg).expect("cancel webm session");
    let mut info = FrameInfo::new(v_tb);
    info.pts = Some(0);
    let err = cancel_sess
        .push_video(&make_gradient_yuv420p(64, 64, 0, info), Some(&cancel))
        .expect_err("cancelled webm export must fail");
    assert!(matches!(err, media_core::MediaError::Cancelled));
}

#[test]
fn h264_encoder_p_frame_compression_and_roundtrip() {
    use media_codecs::h264::H264Decoder;
    use media_codecs::{Decoder, Encoder, H264Encoder, H264EncoderConfig};
    use media_core::PacketFlags;

    let mut cfg = H264EncoderConfig::new(64, 64);
    cfg.qp = 26;
    cfg.keyframe_interval = 30;
    let mut enc = H264Encoder::new(cfg).expect("h264 encoder");
    let params = enc.codec_parameters(30, 1);
    let mut dec = H264Decoder::new(&params).expect("h264 decoder");

    let tb = TimeBase::new(1, 30).unwrap();
    let mut src_frames = Vec::new();
    let mut packets = Vec::new();

    for i in 0..6_i64 {
        let mut info = FrameInfo::new(tb);
        info.pts = Some(i);
        info.duration = Some(1);
        let bias = match i {
            0 | 1 => 10_u8,
            2 | 3 => 14_u8,
            _ => 80_u8,
        };
        let vf = make_gradient_yuv420p(64, 64, bias, info);
        enc.send_frame(&DecodedFrame::Video(vf.clone()))
            .expect("send frame");
        let pkt = enc.receive_packet().expect("receive packet");
        src_frames.push(vf);
        packets.push(pkt);
    }

    assert!(packets[0].flags.contains(PacketFlags::KEYFRAME));
    assert!(!packets[1].flags.contains(PacketFlags::KEYFRAME));
    assert!(
        packets[1].data.len() * 4 < packets[0].data.len(),
        "expected P-skip frame ({} B) to be <25% of IDR ({} B)",
        packets[1].data.len(),
        packets[0].data.len()
    );

    for (idx, pkt) in packets.iter().enumerate() {
        dec.send_packet(pkt).expect("decode p-slice packet");
        let DecodedFrame::Video(decoded) = dec.receive_frame().expect("receive decoded frame")
        else {
            panic!("expected video frame");
        };
        assert_eq!((decoded.width, decoded.height), (64, 64));
        let orig_y = src_frames[idx].buffer.planes()[0].data();
        let dec_y = decoded.buffer.planes()[0].data();
        let sad: u64 = orig_y
            .iter()
            .zip(dec_y.iter())
            .map(|(&a, &b)| u64::from(a.abs_diff(b)))
            .sum();
        #[allow(clippy::cast_precision_loss)]
        let mad = sad as f64 / orig_y.len() as f64;
        assert!(mad < 8.0, "frame {idx} MAD too high: {mad:.2}");
    }
}

#[test]
fn mp4_faststart_places_moov_before_mdat_and_roundtrips() {
    fn top_level_boxes(data: &[u8]) -> Vec<[u8; 4]> {
        let mut boxes = Vec::new();
        let mut off = 0_usize;
        while off + 8 <= data.len() {
            let size32 =
                u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
            let fourcc = [data[off + 4], data[off + 5], data[off + 6], data[off + 7]];
            boxes.push(fourcc);
            let box_len = if size32 == 1 {
                if off + 16 > data.len() {
                    break;
                }
                usize::try_from(u64::from_be_bytes([
                    data[off + 8],
                    data[off + 9],
                    data[off + 10],
                    data[off + 11],
                    data[off + 12],
                    data[off + 13],
                    data[off + 14],
                    data[off + 15],
                ]))
                .unwrap_or(data.len())
            } else {
                usize::try_from(size32).unwrap_or(data.len())
            };
            if box_len < 8 {
                break;
            }
            off = off.saturating_add(box_len);
        }
        boxes
    }

    let v_tb = TimeBase::new(1, 30).unwrap();
    let a_tb = TimeBase::new(1, 48_000).unwrap();

    let run_export = |faststart: bool| -> Vec<u8> {
        let cfg = ExportConfig::new(32, 32, 30, 1).with_faststart(faststart);
        let mut buf = Cursor::new(Vec::new());
        let mut session = ExportSession::new(&mut buf, cfg).expect("export session");
        for i in 0..3_i64 {
            let mut info = FrameInfo::new(v_tb);
            info.pts = Some(i);
            info.duration = Some(1);
            session
                .push_video(
                    &make_gradient_yuv420p(32, 32, u8::try_from(i * 20).unwrap_or(0), info),
                    None,
                )
                .expect("push video");

            let mut a_info = FrameInfo::new(a_tb);
            a_info.pts = Some(i * 1024);
            a_info.duration = Some(1024);
            let af = AudioFrame::allocate(
                48_000,
                ChannelLayout::Stereo,
                SampleFormat::F32,
                SampleLayout::Interleaved,
                1024,
                a_info,
            )
            .unwrap();
            session.push_audio(&af, None).expect("push audio");
        }
        session.finish(None).expect("finish");
        buf.into_inner()
    };

    let faststart_bytes = run_export(true);
    let fs_boxes = top_level_boxes(&faststart_bytes);
    assert_eq!(fs_boxes, vec![*b"ftyp", *b"moov", *b"mdat"]);

    let mut dec = MediaSession::open_mp4_builtin(MemorySource::from_vec(faststart_bytes))
        .expect("open faststart mp4");
    let mut v_cnt = 0_usize;
    let mut a_cnt = 0_usize;
    while let Ok((_, frame)) = dec.next_frame() {
        match frame {
            DecodedFrame::Video(_) => v_cnt += 1,
            DecodedFrame::Audio(_) => a_cnt += 1,
        }
    }
    assert_eq!(v_cnt, 3);
    assert_eq!(a_cnt, 3);

    let progressive_bytes = run_export(false);
    let prog_boxes = top_level_boxes(&progressive_bytes);
    assert_eq!(prog_boxes, vec![*b"ftyp", *b"mdat", *b"moov"]);
}

#[test]
fn ogg_opus_export_session_roundtrips_and_probes() {
    use media_core::CodecId;
    use media_engine::OggOpusExportSession;

    let a_tb = TimeBase::new(1, 48_000).unwrap();
    let mut ogg_buf = Vec::new();
    let mut sess = OggOpusExportSession::new(&mut ogg_buf, 2, 96_000).expect("ogg opus session");
    for i in 0..5_i64 {
        let mut a_info = FrameInfo::new(a_tb);
        a_info.pts = Some(i * 960);
        a_info.duration = Some(960);
        let mut af = AudioFrame::allocate(
            48_000,
            ChannelLayout::Stereo,
            SampleFormat::F32,
            SampleLayout::Interleaved,
            960,
            a_info,
        )
        .unwrap();
        if let Some(plane) = af.buffer.planes_mut().first_mut() {
            for (idx, chunk) in plane.chunks_exact_mut(8).enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let sample = ((idx as f32) * 0.08).sin() * 0.2;
                let bytes = sample.to_le_bytes();
                chunk[..4].copy_from_slice(&bytes);
                chunk[4..].copy_from_slice(&bytes);
            }
        }
        sess.push_audio(&af, None).expect("push opus audio");
    }
    let pkts = sess.finish(None).expect("finish ogg opus");
    assert_eq!(pkts, 5);
    assert!(ogg_buf.starts_with(b"OggS"));

    let mut dec = MediaSession::open_auto_builtin(MemorySource::from_vec(ogg_buf))
        .expect("open exported ogg");
    assert_eq!(dec.media_info().format_name, "ogg");
    assert_eq!(dec.media_info().streams[0].codec.codec_id, CodecId::Opus);

    let mut a_cnt = 0_usize;
    while let Ok((_, frame)) = dec.next_frame() {
        if matches!(frame, DecodedFrame::Audio(_)) {
            a_cnt += 1;
        }
    }
    assert_eq!(a_cnt, 5);
}

#[test]
fn h264_encoder_p_frame_odd_pixel_motion_roundtrip() {
    use media_codecs::h264::H264Decoder;
    use media_codecs::{Decoder, Encoder, H264Encoder, H264EncoderConfig};

    let mut cfg = H264EncoderConfig::new(64, 64);
    cfg.qp = 24;
    cfg.keyframe_interval = 30;
    let mut enc = H264Encoder::new(cfg).expect("h264 encoder");
    let params = enc.codec_parameters(30, 1);
    let mut dec = H264Decoder::new(&params).expect("h264 decoder");

    let tb = TimeBase::new(1, 30).unwrap();
    let make_shifted = |shift_x: usize, shift_y: usize, pts: i64| -> VideoFrame {
        let mut info = FrameInfo::new(tb);
        info.pts = Some(pts);
        info.duration = Some(1);
        let mut vf = VideoFrame::allocate(64, 64, PixelFormat::Yuv420p, info).unwrap();
        let planes = vf.buffer.planes_mut();
        let y_stride = planes[0].stride();
        let y_data = planes[0].data_mut();
        for y in 0..64 {
            for x in 0..64 {
                let sx = (x + shift_x) % 64;
                let sy = (y + shift_y) % 64;
                y_data[y * y_stride + x] =
                    u8::try_from(((sx * 3 + sy * 5) % 200) + 24).unwrap_or(128);
            }
        }
        vf
    };

    let f0 = make_shifted(0, 0, 0);
    let f1 = make_shifted(3, 1, 1);
    for vf in [&f0, &f1] {
        enc.send_frame(&DecodedFrame::Video(vf.clone()))
            .expect("send frame");
        let pkt = enc.receive_packet().expect("receive packet");
        dec.send_packet(&pkt).expect("decode packet");
        let DecodedFrame::Video(decoded) = dec.receive_frame().expect("decoded frame") else {
            panic!("expected video");
        };
        let orig_y = vf.buffer.planes()[0].data();
        let dec_y = decoded.buffer.planes()[0].data();
        let sad: u64 = orig_y
            .iter()
            .zip(dec_y.iter())
            .map(|(&a, &b)| u64::from(a.abs_diff(b)))
            .sum();
        #[allow(clippy::cast_precision_loss)]
        let mad = sad as f64 / orig_y.len() as f64;
        assert!(
            mad < 8.0,
            "pts {} MAD too high: {mad:.2}",
            vf.info.pts.unwrap_or(0)
        );
    }
}

//! Unit and signal-processing tests for the native AAC-LC decoder (`prism-aac`).
#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]

use std::f64::consts::PI;

use media_codecs::aac::AudioSpecificConfig;
use media_codecs::aac::dsp::imdct_fast;
use media_codecs::aac::tables::{generate_kbd_window, generate_sine_window};
use media_codecs::{AacDecoder, Decoder};
use media_core::{AudioParameters, CodecId, CodecParameters, MediaError};

#[test]
fn audio_specific_config_parses_standard_and_rejects_unsupported() {
    // AOT=2 (AAC-LC), sfi=3 (48kHz), ch=2 -> 00010 0011 0010 000 = 0x11, 0x90
    let stereo_48k = AudioSpecificConfig::parse(&[0x11, 0x90]).unwrap();
    assert_eq!(stereo_48k.audio_object_type, 2);
    assert_eq!(stereo_48k.sampling_frequency_index, 3);
    assert_eq!(stereo_48k.sample_rate, 48_000);
    assert_eq!(stereo_48k.channel_configuration, 2);
    assert_eq!(stereo_48k.frame_length, 1024);

    // AOT=2 (AAC-LC), sfi=4 (44.1kHz), ch=1 -> 00010 0100 0001 000 = 0x12, 0x08
    let mono_44k1 = AudioSpecificConfig::parse(&[0x12, 0x08]).unwrap();
    assert_eq!(mono_44k1.sampling_frequency_index, 4);
    assert_eq!(mono_44k1.sample_rate, 44_100);
    assert_eq!(mono_44k1.channel_configuration, 1);

    // AOT=1 (AAC Main) must be rejected as unsupported
    assert!(matches!(
        AudioSpecificConfig::parse(&[0x09, 0x90]),
        Err(MediaError::UnsupportedFormat(_))
    ));

    // Container fallback without extra_data
    let mut params = CodecParameters::new(CodecId::Aac);
    params.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });
    let dec = AacDecoder::new(&params).unwrap();
    assert_eq!(dec.codec_id(), CodecId::Aac);
    assert_eq!(dec.config().sample_rate, 48_000);
    assert_eq!(dec.config().channel_configuration, 2);
}

#[test]
fn imdct_fast_matches_direct_cosine_definition_for_long_and_short() {
    for m in [128_usize, 1024_usize] {
        let n = 2 * m;
        let mut spec = vec![0.0_f64; m];
        for (k, slot) in spec.iter_mut().enumerate() {
            *slot = ((k as f64) * 0.37).sin() * 2.5 + ((k as f64) * 0.11).cos();
        }

        let mut fast = vec![0.0_f64; n];
        imdct_fast(&spec, &mut fast);

        let n0 = (m as f64) * 0.5 + 0.5;
        let scale = 2.0 / (n as f64);
        let mut max_err = 0.0_f64;
        for (i, &actual) in fast.iter().enumerate() {
            let mut sum = 0.0_f64;
            for (k, &x_k) in spec.iter().enumerate() {
                let ang = (2.0 * PI / (n as f64)) * (i as f64 + n0) * (k as f64 + 0.5);
                sum += x_k * ang.cos();
            }
            let expected = scale * sum;
            max_err = max_err.max((actual - expected).abs());
        }
        assert!(
            max_err < 1e-4,
            "IMDCT-{n} max error too large: {max_err:.3e}"
        );
    }
}

fn forward_mdct(samples: &[f64], win: &[f32]) -> Vec<f64> {
    let n = samples.len();
    let m = n / 2;
    let n0 = (m as f64) * 0.5 + 0.5;
    let mut out = vec![0.0_f64; m];
    for (k, slot) in out.iter_mut().enumerate() {
        let mut sum = 0.0_f64;
        for i in 0..n {
            let ang = (2.0 * PI / (n as f64)) * (i as f64 + n0) * (k as f64 + 0.5);
            sum += samples[i] * f64::from(win[i]) * ang.cos();
        }
        *slot = 2.0 * sum;
    }
    out
}

#[test]
fn mdct_imdct_overlap_add_perfectly_reconstructs_sine_with_sine_and_kbd_windows() {
    let n = 2048_usize;
    let m = 1024_usize;
    let total_samples = 5 * m;
    let signal: Vec<f64> = (0..total_samples)
        .map(|i| (2.0 * PI * 440.0 * (i as f64) / 48_000.0).sin() * 0.75)
        .collect();

    for (name, win) in [
        ("sine", generate_sine_window(n)),
        ("kbd", generate_kbd_window(n, 4.0)),
    ] {
        let mut overlap = vec![0.0_f64; m];
        let mut reconstructed = Vec::new();
        let mut td = vec![0.0_f64; n];

        for frame_idx in 0..4 {
            let start = frame_idx * m;
            let block = &signal[start..start + n];
            let spec = forward_mdct(block, &win);
            imdct_fast(&spec, &mut td);

            let mut pcm = Vec::with_capacity(m);
            for i in 0..m {
                pcm.push(overlap[i] + td[i] * f64::from(win[i]));
                overlap[i] = td[m + i] * f64::from(win[m + i]);
            }
            if frame_idx >= 1 {
                reconstructed.extend_from_slice(&pcm);
            }
        }

        // Skip initial 1-frame MDCT priming delay (`signal[m .. 4*m]`).
        let mut max_err = 0.0_f64;
        for (i, &sample) in reconstructed.iter().enumerate() {
            max_err = max_err.max((sample - signal[m + i]).abs());
        }
        assert!(
            max_err < 1e-5,
            "{name} TDAC reconstruction error too large: {max_err:.3e}"
        );
    }
}

#[test]
fn aac_decoder_preserves_high_frequency_long_window_bands() {
    // 8 kHz at 48 kHz lands around MDCT bin 341, well above the old `.min(128)` truncation bug.
    let tmp_path = std::env::temp_dir().join(format!("prism_aac_hf_{}.aac", std::process::id()));
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=8000:sample_rate=48000:duration=0.25",
            "-ac",
            "2",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-f",
            "adts",
        ])
        .arg(&tmp_path)
        .status();
    let Ok(status) = status else {
        let _ = std::fs::remove_file(&tmp_path);
        return;
    };
    if !status.success() {
        let _ = std::fs::remove_file(&tmp_path);
        return;
    }
    let adts = std::fs::read(&tmp_path).expect("read adts");
    let _ = std::fs::remove_file(&tmp_path);

    let mut params = CodecParameters::new(CodecId::Aac);
    params.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });
    let mut dec = AacDecoder::new(&params).expect("AacDecoder::new");

    let mut pos = 0usize;
    let mut pkt_idx = 0i64;
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    while pos + 7 <= adts.len() {
        if adts[pos] != 0xFF || (adts[pos + 1] & 0xF0) != 0xF0 {
            break;
        }
        let frame_len = ((usize::from(adts[pos + 3] & 0x03)) << 11)
            | (usize::from(adts[pos + 4]) << 3)
            | (usize::from(adts[pos + 5]) >> 5);
        if frame_len < 7 || pos + frame_len > adts.len() {
            break;
        }
        let mut pkt = media_core::Packet::new(
            media_core::StreamId(0),
            adts[pos..pos + frame_len].to_vec(),
            media_core::TimeBase::new(1, 48_000).expect("time base"),
        );
        pkt.pts = Some(pkt_idx * 1024);
        pkt_idx += 1;
        pos += frame_len;
        dec.send_packet(&pkt).expect("send_packet");
        while let Ok(media_codecs::DecodedFrame::Audio(af)) = dec.receive_frame() {
            if pkt_idx <= 3 {
                continue; // skip encoder/decoder priming frames
            }
            for plane in af.buffer.planes() {
                for chunk in plane.chunks_exact(4) {
                    let s = f64::from(f32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
                    sum_sq += s * s;
                    count += 1;
                }
            }
        }
    }
    assert!(count > 4096, "expected decoded AAC samples, got {count}");
    let rms = (sum_sq / count as f64).sqrt();
    assert!(
        rms > 0.05,
        "8 kHz AAC tone was attenuated/truncated (rms={rms:.5})"
    );
}

[English](README.md) | [Türkçe](README.tr.md)

<p align="center">
  <img src="assets/prism-engine-logo.svg" alt="prisM. Engine Logo" width="148" />
</p>

<h1 align="center">prisM. Engine</h1>

<p align="center">
  <strong>A pure-Rust, zero-FFmpeg modular multimedia engine for high-performance demuxing, decoding, encoding, A/V synchronization, and real-time export.</strong>
</p>

<p align="center">
  <a href="https://github.com/MOzcelik14/prisM-Engine/actions/workflows/ci.yml"><img src="https://github.com/MOzcelik14/prisM-Engine/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <img src="https://img.shields.io/badge/rust-1.85%2B-orange.svg" alt="MSRV 1.85+" />
  <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0" />
  <img src="https://img.shields.io/badge/ffmpeg-not%20required-brightgreen.svg" alt="Zero FFmpeg Dependency" />
</p>

---

**prisM. Engine** is an independent, production-oriented multimedia foundation written in Rust (Edition 2024). It is designed specifically for video editing, playback, and media conversion applications—primarily [**triM**](https://github.com/MOzcelik14/triM) (non-linear video editor)—without spawning external `ffmpeg`, `ffprobe`, or `ffplay` processes. (Dedicated DAW/audio-production suites such as **steM** and photo/image editors such as **beaM** maintain their own specialized engines.)

## Key Capabilities

- **Zero FFmpeg Runtime Dependency** — Native demuxers, muxers, decoders, encoders, resamplers, and color-space converters run in-process with deterministic error handling and cooperative cancellation.
- **Frame-Accurate Seeking & A/V Sync** — `MediaSession` and `PlaybackController` provide keyframe + decode-to-target frame-accurate seeking, master-clock audio/video synchronization, and late-frame drop handling.
- **Zero-Copy GPU Handoff & Pooled Memory** — `VideoFramePool` and `UploadView` reuse decoded YUV/RGBA planes across frames, eliminating per-frame heap churn during scrubbing and playback.
- **SIMD-Accelerated Color & Scaling** — Runtime-dispatched AVX2 `yuv420p_to_rgba8` conversion supporting BT.601, BT.709, and BT.2020 (limited & full range), plus nearest, bilinear, and bicubic scaling.
- **Bounded & Panic-Safe I/O** — Strict allocation caps, checked time-base rescaling, `missing_docs` and `clippy::pedantic` enforcement across the entire workspace.

---

## Supported Formats & Codecs

### Containers

| Format | Demux | Mux | Probe | Notes |
| :--- | :---: | :---: | :---: | :--- |
| **MP4 / MOV / M4A / fMP4** | Yes | Yes | Yes | `Mp4Demuxer`, `Mp4Muxer`, fragmented `moof`/`traf` support, lossless remux |
| **Matroska / WebM** | Yes | — | Yes | `MkvDemuxer` with EBML/Cluster parsing, cues seeking, MKV → MP4 remux |
| **WAV** | Yes | — | Yes | `WavDemuxer` (PCM integer & IEEE float) |
| **FLAC** | Yes | — | Yes | `FlacDemuxer` |
| **Ogg** | Yes | — | Yes | `OggDemuxer` (Vorbis, FLAC, Opus packet framing & granule seeking) |
| **MP3** | Yes | — | Yes | `Mp3Demuxer` (ID3v2 skip + MPEG frame/Xing/VBRI header parsing) |

### Video Codecs

| Codec | Decode | Encode | Details |
| :--- | :---: | :---: | :--- |
| **H.264 / AVC** | Yes | Yes | Native Baseline, Main & High profile decoder (CAVLC & CABAC, B-frames, 8×8 transforms, deblocking, pooled DPB) + native H.264 encoder |

### Audio Codecs

| Codec | Decode | Encode | Details |
| :--- | :---: | :---: | :--- |
| **AAC-LC** | Yes | Yes | Native AAC-LC decoder (MDCT/IMDCT, TNS, Huffman codebooks) + native AAC-LC encoder |
| **PCM** | Yes | Yes | S16LE, S24LE, S32LE, F32LE planar & interleaved |
| **FLAC** | Yes | — | Native pure-Rust FLAC decoder |
| **MP3** | Yes | — | Pure-Rust MPEG-1/2 Layer III decoder (`symphonia-bundle-mp3`) |
| **Vorbis** | Yes | — | Pure-Rust Ogg & Matroska Vorbis decoder (`symphonia-codec-vorbis`) |
| **ALAC** | Yes | — | Pure-Rust Apple Lossless decoder (`symphonia-codec-alac`) |

---

## Architecture

```text
Application (triM / video tools / ...)
    │
    ▼
media-engine      High-level MediaSession, ExportSession, PlaybackController, Remuxer, CancellationToken
    ├── media-container   Demuxer / Muxer / Probe traits (MP4, MOV, fMP4, MKV, WAV, FLAC, Ogg, MP3)
    ├── media-codecs      Decoder / Encoder / CodecRegistry (H.264, AAC, PCM, FLAC, MP3, Vorbis, ALAC)
    ├── media-video       VideoFrame, VideoFramePool, UploadView, PixelFormat, AVX2 YUV→RGBA, Scaler
    ├── media-audio       AudioFrame, AudioBuffer, SampleFormat, ChannelLayout, Windowed-Sinc Resampler
    └── media-io          MediaSource, FileSource, MemorySource, StreamSource, ByteReader, BitReader
    │
    ▼
media-core        Packet, FrameInfo, TimeBase, Timestamp, Stream, MediaInfo, MediaError
```

### Workspace Crates

| Crate | Responsibility |
| :--- | :--- |
| [`media-core`](crates/media-core) | Container- and codec-agnostic primitives (`Packet`, `CodecId`, `TimeBase`, `Timestamp`, `MediaInfo`, `MediaError`) |
| [`media-io`](crates/media-io) | Seekable/streaming I/O sources (`FileSource`, `MemorySource`, `StreamSource`), `ByteReader`, `BitReader` |
| [`media-container`](crates/media-container) | Format probing, `Demuxer`/`Muxer` traits, MP4/MOV/fMP4/MKV/WAV/FLAC/Ogg/MP3 implementations |
| [`media-video`](crates/media-video) | Video planes, `VideoFramePool`, zero-copy `UploadView`, AVX2 YUV420p → RGBA8, image scaling |
| [`media-audio`](crates/media-audio) | Interleaved/planar audio frames, format conversion, windowed-sinc resampling |
| [`media-codecs`](crates/media-codecs) | `Decoder`/`Encoder` traits, `CodecRegistry`, native H.264/AAC/PCM/FLAC + Symphonia MP3/Vorbis/ALAC |
| [`media-engine`](crates/media-engine) | Unified `MediaSession`, `ExportSession`, `PlaybackController`, `remux_to_mp4`, `CancellationToken` |

For an in-depth architectural walkthrough, see [ARCHITECTURE.md](ARCHITECTURE.md).

---

## Quick Start

Add the crates you need from Git (or path):

```toml
[dependencies]
media-core = { git = "https://github.com/MOzcelik14/prisM-Engine.git", branch = "main" }
media-engine = { git = "https://github.com/MOzcelik14/prisM-Engine.git", branch = "main" }
media-video = { git = "https://github.com/MOzcelik14/prisM-Engine.git", branch = "main" }
```

### Demux, Seek & Decode a Media File

```rust
use std::time::Duration;
use media_core::{MediaType, Timestamp};
use media_engine::MediaSession;
use media_video::VideoFramePool;

fn main() -> media_core::Result<()> {
    let mut session = MediaSession::open_path_builtin("sample.mp4")?;
    let video_stream = session
        .media_info()
        .streams
        .iter()
        .find(|s| s.media_type == MediaType::Video)
        .expect("video stream");

    let stream_id = video_stream.id;
    let target = Timestamp::from_duration(Duration::from_secs(5), video_stream.time_base)?;
    session.seek_frame_accurate(stream_id, target, None)?;

    let pool = VideoFramePool::default();
    let rgba_frame = session.next_video_frame_rgba_pooled(&pool, None)?;
    println!("Decoded RGBA frame: {}x{}", rgba_frame.width(), rgba_frame.height());
    Ok(())
}
```

### Encode & Export to MP4

```rust
use media_core::{FrameInfo, TimeBase};
use media_engine::{ExportConfig, ExportSession};
use media_video::{PixelFormat, VideoFrame};

fn export_clip(path: &str) -> media_core::Result<()> {
    let mut config = ExportConfig::new(1280, 720, 30, 1);
    config.audio = None; // or configure AAC/PCM audio export

    let mut export = ExportSession::create(path, config)?;
    let tb = TimeBase::new(1, 30)?;

    for pts in 0..30_i64 {
        let mut info = FrameInfo::new(tb);
        info.pts = Some(pts);
        info.duration = Some(1);
        let frame = VideoFrame::allocate(1280, 720, PixelFormat::Yuv420p, info)?;
        export.push_video(&frame, None)?;
    }

    let stats = export.finish(None)?;
    println!("Exported {} video frames", stats.video_frames);
    Ok(())
}
```

---

## Building & Testing

**Prerequisites:** Stable Rust toolchain (MSRV **1.85+**, Edition 2024), `rustfmt`, and `clippy`.

```bash
# Verify formatting
cargo fmt --all -- --check

# Run strict Clippy checks across all targets
cargo clippy --workspace --all-targets -- -D warnings

# Run all unit, integration, and real-asset tests
cargo test --workspace --all-targets

# Run documentation tests
cargo test --doc --workspace
```

---

## Contributing & Security

Contributions are welcome in both English and Turkish. Please review [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md) before opening a pull request.

## License

Dual-licensed under either:

- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))
- **MIT License** ([LICENSE-MIT](LICENSE-MIT))

at your option.

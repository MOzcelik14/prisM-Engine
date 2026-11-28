[English](trim-requirements.md) | [Türkçe](trim-requirements.tr.md)

# triM. Integration Requirements & Gap Analysis

This document captures the technical requirements derived from inspecting **triM.** (a non-linear video editor in Rust) and maps them against **prisM. Engine** (Phase 0).  
**Constraint:** **prisM. Engine** remains strictly independent of **triM.**; no application-specific logic or GPL-3.0 code is imported.

---

## 1. Summary of triM.'s Current Architecture (Observed)

| Area | Current triM. Mechanism | Primary Formats / Targets |
| :--- | :--- | :--- |
| **Media Probing** | Spawns `ffprobe` (`trim-media/src/analyzer.rs`) | Duration, dimensions, fps, codecs, audio channels/rate, optional SMPTE `timecode_start` |
| **Scrubbing / Single-Frame** | Spawns `ffmpeg` (`-ss ... -vframes 1 -pix_fmt rgba`) | `RGBA8` (`640x360` preview or scaled) into `FrameBufferPool` |
| **Playback Loop** | Background `ffmpeg` rawvideo stdout pipe (`PlaybackStreamer`) -> `mpsc::sync_channel` | `Arc<RgbaImage>` + `LruCache<(path, ms), Arc<RgbaImage>>` |
| **GPU Handoff** | `trim-render` (`glow` OpenGL 3.3 / GLES 3.0) | `tex_image_2d` / `tex_sub_image_2d` with `glow::RGBA8` |
| **Audio Playback** | `AudioStreamPlayer` (`pw-cat`/`paplay`/`aplay` or `ffplay`) | **48 kHz, 16-bit signed LE (`s16le`), stereo interleaved PCM** |
| **Proxy / Thumb / Wave** | `trim-media/src/{proxy,thumbnail,waveform}.rs` | 720p proxy for `>=1440p`, timeline thumbnails, audio peaks |
| **Export** | `trim-export` (`ffmpeg` filtergraph + presets) | MP4 (`H.264` + `AAC`), hardware accel options, cancellation, loudness norm |

---

## 2. Requirements & Gap Analysis

### 2.1 Frame-Accurate Seeking & Random Access
- **triM. Need:** Scrubbing and timeline cuts require landing on an exact target frame, not merely the preceding keyframe. Multi-track playback needs fast GOP-aware seeking without restarting external processes.
- **Engine Today:** `Demuxer::seek(stream_id, timestamp, SeekMode)` exists with `KeyframeBefore` / `KeyframeAfter` interfaces. No keyframe index or decode-until-target helper exists yet.
- **Gap:** Demuxer implementations (Phase 2) must build an in-memory keyframe index (e.g., from MP4 `stss`) and expose keyframe positions; a higher-level seek helper (Phase 3) must decode forward from the preceding keyframe and discard pre-target frames.

### 2.2 Exact Integer Time End-to-End (No Float Drift)
- **triM. Need:** `trim-core` uses `FrameRate { num, den }` and `RationalTime { frames, rate }`, but `MediaItem` and `PlaybackStreamer` still convert to `f64` seconds (`(src_t * 1000.0).round() as u64`), risking frame drift on NTSC rates (`24000/1001`, `30000/1001`, `60000/1001`).
- **Engine Today:** `TimeBase`, `Rational`, and `Timestamp::rescale_to` use exact 128-bit integer arithmetic (`i128`).
- **Gap:** Add `TimeBase` <-> `Rational` conversions and checked integer `Timestamp` arithmetic (`checked_add` / `checked_sub`) so timeline frame numbers map losslessly to container PTS ticks.

### 2.3 Decoder Session Lifecycle & Scrubbing Reuse
- **triM. Need:** Continuous playback and rapid timeline scrubbing must reuse a single open demuxer/decoder session (`open`, `seek`, `decode_next`, `flush`, `cancel`) instead of spawning per-seek processes.
- **Engine Today:** `Decoder` has `send_packet`, `receive_frame`, `flush`, and `reset`.
- **Gap:** No unified media session / cancellation handle exists yet (proposed for Phase 2/3 pipeline layer).

### 2.4 Frame Buffer Pooling & Zero-Copy GPU Handoff
- **triM. Need:** `FrameBufferPool` recycles `Vec<u8>` allocations across decode and UI/GPU threads to avoid per-frame heap churn. `trim-render` currently expects `RGBA8` textures.
- **Engine Today:** `VideoFrame` and `Plane` own `Vec<u8>` buffers with explicit `stride` and `row_bytes`, targeting `PixelFormat::Yuv420p` for H.264.
- **Gap:**
  1. `Plane` / `PixelBuffer` need `into_vec()` / `into_planes()` to allow external pools to reclaim `Vec<u8>` allocations without copying.
  2. `media-video` will need `Yuv420p -> Rgba8` conversion (or `trim-render` can upload `Y/U/V` planes directly using `Plane::stride()` and `ColorSpace`/`ColorRange`).

### 2.5 Audio Decode & Sample-Accurate A/V Sync
- **triM. Need:** `AudioStreamPlayer` consumes `48 kHz`, `s16le` (`SampleFormat::I16`), stereo (`ChannelLayout::Stereo`), `SampleLayout::Interleaved`. Audio clips must stay sample-accurate with video PTS.
- **Engine Today:** `AudioFrame` supports `I16`/`F32`, `Interleaved`/`Planar`, `ChannelLayout`, and `FrameInfo` timestamps.
- **Gap:** Audio decoders (AAC/PCM) and resampler/format converter (`F32 Planar -> I16 Interleaved 48kHz`) are planned for Phase 4.

### 2.6 Concurrency, Cancellation, Progress & Error Taxonomy
- **triM. Need:** Decoding, proxy generation, and export run on background threads (`Send + Sync`), support mid-task cancellation, report progress, and distinguish recoverable states from fatal errors.
- **Engine Today:** `MediaSource`, `Demuxer`, `Decoder`, `Encoder` are `Send`; `CodecRegistry` factories are `Send + Sync`. `MediaError` has `NeedMoreData`, `EndOfStream`, and `UnsupportedCodec`.
- **Gap:** Add `MediaError::is_recoverable()` / `is_unsupported_codec()` helpers now; design a lightweight `CancellationToken` + `ProgressCallback` trait in a future ADR.

### 2.7 Proxy, Thumbnail & Waveform Hooks
- **triM. Need:** Generating 720p proxies, timeline thumbnails, and audio peak waveforms without duplicating demux/decode logic.
- **Engine Today:** No dedicated hooks yet; these can be built cleanly on top of `Demuxer` + `Decoder` (e.g., keyframe-only thumbnail stepping, audio-only stream decoding for waveforms).

### 2.8 Export (Encode / Mux) Needs
- **triM. Need:** `H.264` + `AAC` into `MP4`, preset/CRF control, hardware encoder selection, metadata preservation, and cancellation.
- **Engine Today:** `Muxer` and `Encoder` traits exist as Phase 0 interfaces; implementation is scheduled for Phase 5.

### 2.9 Fallback Strategy (Strangler Pattern)
- **triM. Need:** During incremental migration, **triM.** will query **prisM. Engine** first and fall back to its legacy backend for unsupported containers or codecs (e.g., H.265, ProRes, MKV).
- **Engine Today:** `CodecRegistry::create_decoder` returns `MediaError::UnsupportedCodec(CodecId)`.
- **Gap:** Add `CodecRegistry::supports_decoder(&CodecId) -> bool` and `MediaError::is_unsupported_codec()` so the host application can probe support synchronously before opening a pipeline.

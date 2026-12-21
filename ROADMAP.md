[English](ROADMAP.md) | [Türkçe](ROADMAP.tr.md)

# Roadmap

This roadmap outlines the phased engineering milestones for **prisM. Engine**, prioritized around **triM.**'s migration needs (playback, frame-accurate scrubbing, A/V sync, and export) while keeping the engine completely application-agnostic. Dates are intentionally omitted; progression is gated by measurable exit criteria.

## Phase 0 — Foundation (Complete)
- Cargo workspace (`media-core`, `media-io`, `media-container`, `media-video`, `media-audio`, `media-codecs`)
- Core types (`Packet`, `Frame`, `TimeBase`, `Timestamp`, `Stream`, `MediaInfo`, `MediaError`)
- Bounded I/O abstractions and container/codec traits
- Bilingual documentation and Linux CI

**Exit Criteria:** Workspace builds with `-D warnings`, Clippy pedantic passes, and all unit/integration/doc tests pass.

## Phase 1 — Media I/O & Bitstream Parsing (Complete)
- Buffered streaming and non-seekable `MediaSource` support
- Bitstream reader (`BitReader`) with Exp-Golomb (`ue(v)`, `se(v)`) support for H.264 SPS/PPS/slice headers
- Adversarial, truncated, and overflow-boundary test suites

**Exit Criteria:** `BitReader` passes 100% of Exp-Golomb and byte-alignment test vectors; malformed/truncated inputs return deterministic `MediaError` values with zero panics.

## Phase 2 — Container Support (MP4/MOV, fMP4, MKV/WebM Demuxing — Complete)
- ISO BMFF box parser (`ftyp`, `moov`, `trak`, `mdia`, `stbl`, `mdat`) and Fragmented MP4 (`moof`, `traf`, `trun`, `mvex`)
- Matroska / `WebM` EBML demuxer (`MkvDemuxer`, Xiph/Fixed/EBML lacing, unknown-size clusters)
- Sample table indexing (`stts`, `stsc`, `stsz`, `stco`/`co64`, `ctts`, `stss`) and unified `probe_container` / `open_demuxer`
- `Demuxer` implementation for MP4/MOV/MKV with SMPTE `timecode` metadata extraction
- In-memory keyframe index and GOP-aware keyframe seeking (`SeekMode::KeyframeBefore`)

**Exit Criteria:** Probing and demuxing all MP4/MOV/fMP4/MKV test assets matches reference packet counts, PTS/DTS values, and keyframe positions bit-for-bit; truncated/corrupted boxes fail gracefully without unbounded allocations.

## Phase 3 — Video Decoding & Color Conversion (Complete)
- [x] `Yuv420p -> Rgba8` color conversion in `media-video` (BT.601 / BT.709 / BT.2020, Limited / Full range) and `scale_video_frame` (Nearest / Bilinear / Bicubic)
- [x] H.264/AVC NAL, RBSP, AVCC (`avcC`), Annex-B, SPS, PPS (multi-PPS), SliceHeader, and CABAC arithmetic decoder
- [x] **H.264/AVC 8-bit 4:2:0** Baseline, Main (CABAC B-frames + POC reordering), and High Profile (8x8 DCT, `Intra_8x8`, explicit/implicit weighted prediction, custom scaling lists, frame cropping, deblocking, and DPB)
- [x] Frame-accurate seek helper (`MediaSession::seek_frame_accurate` in `media-engine`)
- [x] Reusable decoder session lifecycle (`reset` across scrubbing)

**Exit Criteria:** Decoded `Yuv420p` frames match reference decoder output bit-exact (or PSNR/exactness threshold for any documented rounding) across all H.264 test clips; cold keyframe-to-target seek completes under 50 ms on 1080p intra/short-GOP test clips in release builds.

## Phase 4 — Audio Infrastructure & A/V Sync (Complete)
- [x] Sample format conversion & resampling (`convert_audio_frame`, `to_playback_s16le_48k_stereo`, 16-tap Hann windowed sinc resampler)
- [x] `PcmDecoder` (`U8`/`I16`/`I32`/`F32`) and native `AacDecoder` (AAC-LC) registered in `CodecRegistry`
- [x] Audio packet framing, sample-accurate PTS tracking, `MediaClock`, and `PlaybackController`
- [x] 60+ minute synthetic A/V timeline zero-drift integer timestamp alignment test

**Exit Criteria:** Decoded audio matches reference PCM within `<= 1 LSB` (or exact for integer PCM) and maintains zero-drift integer timestamp alignment with video streams over 60+ minute synthetic timeline tests.

---

## Milestone: `triM.` Playback & Scrubbing Migration Readiness (Complete)
Before enabling `prisM. Engine` behind `triM.`'s backend trait (strangler pattern):
- [x] MP4/MOV/fMP4/MKV + H.264/AVC + AAC/PCM decode pipeline works end-to-end without spawning `ffmpeg`/`ffprobe`
- [x] Unsupported codecs/containers deterministically return `MediaError::UnsupportedCodec` / `UnsupportedFormat` so `triM.` falls back cleanly
- [x] Sustained scrubbing/playback soak test shows bounded RSS growth (no per-frame heap leak)
- [x] Multi-clip parallel decode verified under `Send + Sync`

---

## Phase 5 — Encoding & Muxing (Export Path — Complete)
- [x] ISO BMFF `Mp4Muxer`, `remux_to_mp4` / `remux_path_to_mp4`, and `prism_tool` CLI example
- [x] Native `Encoder` pipeline: `H264Encoder` (Baseline `I_PCM` lossless + `I_16x16` CAVLC with `avcC`), `AacEncoder` (AAC-LC `SCE`/`CPE` with `AudioSpecificConfig`), `PcmEncoder`, and `CodecRegistry::register_builtin_encoders`
- [x] High-level `ExportSession` with QP/quality control, cooperative `CancellationToken` hooks, and stream metadata preservation

**Exit Criteria:** Exported MP4 files are playable and pass container/bitstream validation without errors; mid-export cancellation cleans up resources deterministically.

## Phase 6 — Performance & Buffer Pooling (Complete)
- [x] Frame buffer pooling (`FramePool` trait, `VideoFramePool`, `PooledVideoFrame`, `_into`/`_pooled` convert & scale APIs, `MediaSession::next_video_frame_rgba_pooled`)
- [x] Zero-copy GPU plane handoff (`FrameUploadView`, `PlaneDescriptor`, `VideoFrame::as_upload_view`)
- [x] Multithreaded row-strip video color conversion, fixed-point Bilinear scaling, and precomputed-tap scaling (`std::thread::scope`)
- [x] Zero-dependency release benchmark suite (`cargo bench -p media-engine`) and CI smoke check

**Exit Criteria:** Measurable throughput and memory-churn improvements over Phase 3/4 baselines tracked in CI/benchmarks.

## Phase 7 — Full Application Integration (In Progress)
- [x] Initial `feat/prism-engine-integration` branch opened and verified for **triM.** (`trim-media` native probe + frame decode + continuous forward playback with FFmpeg fallback); **prisM. Engine** focuses strictly on video/media editing and conversion apps like **triM.** (dedicated DAWs like **steM.** and photo editors like **beaM.** are out of scope)
- [x] Migrated **triM.** H.264/AAC/MP4/MKV/WAV/Opus/AV1 paths to **prisM. Engine** (`ThumbnailGenerator`, `WaveformGenerator`, `trim-export` via `ExportSession` / `MkvMuxer` / `WavExportSession`, `proxy.rs`, and `PersistentSeekDecoder`) with FFmpeg fallback for unsupported formats
- [x] `CabacMbState` reuse, DPB frame pooling (`drain_frames` + `apply_mmco` + IDR recycling), pure-Rust `OpusDecoder`/`OpusEncoder`, `Av1Decoder` (`rav1d` auto-threaded) / `Av1Encoder` (`rav1e`), `FlacEncoder` + `FlacExportSession`, `MkvMuxer`/`WebmMuxer`/`OggMuxer`/`WavMuxer`, and `MP4` fast-start (`moov`-before-`mdat`)
- [x] `H264Encoder` Baseline P-slice + half-pel motion estimation, SIMD-friendly SAD fast-paths, `hw.rs` hardware backend probe + `CodecRegistry` preference, `MediaSession::extract_thumbnail_strip` / `extract_waveform`, keyframe-aligned `remux_with_options`, `EbuR128Meter` + `SoftLimiter`, `CubeLut3d` + `Lanczos3`, RGBA8 compositing/transitions (`composite_rgba8`, `render_transition_rgba8`), `VideoStabilizer` (deshake), `detect_scene_cuts` / `detect_silence`, and SRT/WebVTT `SubtitleTrack`
- [x] Linux `--features vaapi` zero-subprocess hardware decode & encode (`MediaSession::open_path_prefer_hw` with `VaApiH264Decoder` B-frames/POC/SPS cropping, `VaApiHevcDecoder`, `VaApiVp9Decoder`, plus `VaApiH264Encoder` / `ExportConfig::with_prefer_hardware`), verified on live Intel iHD 24.1.0 GPU
- [ ] Cross-platform GPU backends (Windows NVDEC/D3D11VA, macOS VideoToolbox) and VA-API HEVC/AV1 hardware encoding for 4K+ real-time editing and export

**Exit Criteria:** **triM.** runs end-to-end editing workflows on supported formats with zero runtime FFmpeg dependency.

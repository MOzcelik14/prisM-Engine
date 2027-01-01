# Changelog

All notable changes to **prisM. Engine** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project uses **CalVer** (`YYYY.MM.MICRO`) with [Conventional Commits](https://www.conventionalcommits.org/).

## [Unreleased]

## [2027.1.0] - 2027-01-01

### Added
- Linux VA-API zero-copy DRM PRIME DMA-BUF export (`vaExportSurfaceHandle` / `DRM_PRIME_2`) in `media-codecs` (`DmaBufExport`, `DmaBufLayer`, `DmaBufObject`, `DmaBufPlane`, `VaApiDisplay::export_surface_dmabuf`, `VaApiContext::export_surface_dmabuf`) with RAII `OwnedFd` management and live-GPU test (`vaapi_export_surface_dmabuf_separate_and_composed_layers`).
- Cross-platform GitHub Actions CI matrix (`ubuntu-latest`, `windows-latest`, `macos-latest`) in `.github/workflows/ci.yml`, plus Linux `--features vaapi` clippy and `RUSTDOCFLAGS="-D warnings" cargo doc` checks.
- Deterministic zero-dependency adversarial fuzz-style resilience test suite (`crates/media-engine/tests/fuzz_resilience.rs`) covering container demuxers (`MP4`/`MKV`/`FLAC`/`Ogg`/`WAV`) and built-in decoders (`H.264`, `AAC`, `AV1`).

### Fixed
- Fixed Rust 1.101 clippy errors (`ifs_as_logical_ops` in `vaapi_hevc.rs` and `cabac_mb.rs`; `needless_range_loop` in `vaapi_vp9.rs`) and removed unused `workspace.package.description` manifest field in `Cargo.toml`.
- Fixed broken intra-doc links in `media-codecs` (`aac/encoder.rs`, `av1_enc.rs`, `h264/encoder.rs`, `opus_enc.rs`).
- Removed remaining non-test `.unwrap()` calls in `av1.rs` (`TimeBase::MPEG_TS`) and `flac.rs` (`last().is_none_or(...)`).

## [2026.12.0] - 2026-12-21

### Added
- Initial Cargo workspace with Rust edition 2024 (`media-core`, `media-io`, `media-container`, `media-video`, `media-audio`, `media-codecs`).
- Core media types (`Packet`, `Frame`, `TimeBase`, `Timestamp`, `Stream`, `MediaInfo`, `MediaError`).
- Bounded I/O abstractions (`MediaSource`, `FileSource`, `MemorySource`, `ByteReader`).
- Container (`Demuxer`, `Muxer`, `ProbeResult`) and codec (`Decoder`, `Encoder`, `CodecRegistry`) interfaces.
- Video (`VideoFrame`, `Plane`, `PixelFormat`, `ColorSpace`) and audio (`AudioFrame`, `AudioBuffer`, `SampleFormat`, `ChannelLayout`) frame structures.
- Integration test suites across core crates and GitHub Actions CI for Linux.
- Bilingual documentation (`en` / `tr-TR`) and Architecture Decision Records (ADRs).
- Dual licensing under `MIT OR Apache-2.0` (`LICENSE-MIT`, `LICENSE-APACHE`).
- Consumer alignment & gap analysis for **triM.** (`docs/integration/trim-requirements.md`, ADRs `0003` & `0004`, `docs/testing/test-assets-plan.md`), updated `ROADMAP` with measurable exit criteria, and non-breaking helpers (`MediaError::is_recoverable`, `is_unsupported_codec`, `is_unsupported`, `TimeBase::from_rational`/`as_rational`, `Timestamp::checked_add`/`checked_sub`, `Stream::start_timecode`, `Plane::into_vec`, `PixelBuffer::into_planes`, `CodecRegistry::supports_decoder`).
- Phase 1 Media I/O & Bitstream Parsing: non-seekable `StreamSource`, `ByteReader::{read_u24_be, read_i16_be, read_i32_be}`, and zero-copy MSB-first `BitReader` with ITU-T H.264 Exp-Golomb (`ue(v)`, `se(v)`) decoding and adversarial/overflow tests.
- Phase 2 Container Support: `probe_mp4` signature probing, bounded ISO BMFF box parser (`ftyp`, `moov`, `mvhd`, `trak`, `tkhd`, `mdia`, `mdhd`, `hdlr`, `stbl`, `stsd`/`avcC`, `stts`, `ctts`, `stsc`, `stsz`, `stco`/`co64`, `stss`), and `Mp4Demuxer` with DTS-ordered packet reading and keyframe seeking.
- Phase 3 (In Progress): `yuv420p_to_rgba8` color conversion in `media-video` (BT.601/BT.709, Limited/Full) and H.264/AVC bitstream foundation in `media-codecs` (`AvccConfig`, Annex-B/AVCC NAL splitting, RBSP unescaping, `SequenceParameterSet`, `PictureParameterSet`, `SliceHeader`, and `CabacDecoder`).
- Phase 3 (Continued): H.264 integer inverse transforms (`idct_4x4`, `hadamard_4x4`, `hadamard_2x2`, `dequant_4x4`), intra prediction (`Intra_16x16`, `Intra_4x4`, `Intra_Chroma`), `CAVLC` residual decoding, and `H264Decoder` (`Decoder` + `register_builtin_decoders`) with end-to-end `I_PCM` IDR decoding.
- Phase 4 (In Progress): `convert_audio_frame` and `to_playback_s16le_48k_stereo` in `media-audio`, plus `PcmDecoder` (`U8`/`I16`/`I32`/`F32`) in `media-codecs` registered via `register_builtin_decoders`.
- Added `media-engine` facade crate (`MediaSession`, `CancellationToken`, frame-accurate `seek_frame_accurate`, and end-to-end MP4 + H.264 + PCM pipeline integration tests).
- Added H.264 `DecodedPictureBuffer` (`dpb.rs`), ITU-T H.264 in-loop deblocking filter (`deblock.rs`), quarter-pel luma / eighth-pel chroma motion compensation (`inter.rs`), and CAVLC P-slice (`P_Skip`, `P_L0_16x16`) decoding in `H264Decoder`.
- Replaced simplified CAVLC VLC logic with exact ITU-T H.264 §9.2 lookup tables (`cavlc_tables.rs`, Tables 9-5 and 9-7..9-10) and added `scripts/gen_test_assets.sh` + `real_assets.rs` verifying end-to-end demux/decode on `libx264` MP4 and `MOV` (`H.264` + `pcm_s16le`) fixtures.
- Completed H.264 Main Profile (CABAC B-frames + POC reordering) and High Profile (`8x8` DCT, `Intra_8x8`, explicit/implicit weighted prediction, custom scaling lists, frame cropping, multi-PPS lookup).
- Added native `AacDecoder` (AAC-LC), 16-tap Hann `WindowedSinc` audio resampler, `MediaClock`, and `PlaybackController` for A/V synchronization.
- Added Fragmented MP4 (`moof`/`traf`/`trun`) demuxing, Matroska/`WebM` (`MkvDemuxer`) EBML demuxing, `Mp4Muxer` with H.264/AAC remuxing, unified `probe_container`/`open_demuxer`, `MediaSession::open_auto*`/`open_path_builtin`, and `prism_tool` CLI example.
- Added BT.2020 color conversion (`yuv420p_to_rgba8`) and `scale_video_frame` (`Nearest`, `Bilinear`, `Bicubic`).
- Added `triM.` readiness verification (`readiness.rs`: 60+ min zero-drift A/V sync, deterministic unsupported format/codec errors, `Send + Sync` parallel decode, scrubbing soak test), `FramePool` / `VideoFramePool` / `PooledVideoFrame` buffer pooling in `media-video`, and zero-dependency release benchmarks (`engine_bench`).
- Added multithreaded row-strip processing (`std::thread::scope`), chroma-paired 10-bit fixed-point YUV->RGBA conversion, precomputed horizontal scaling taps, and `_into` / `_pooled` variants for `yuv420p_to_rgba8` and `scale_video_frame`.
- Added Phase 5 native encoder foundation in `media-codecs`: `BitWriter`, `H264Encoder` (Baseline `I_PCM` lossless + `I_16x16` CAVLC with `avcC` extradata), `PcmEncoder`, `CodecRegistry` encoder registration (`EncoderFactory`, `register_builtin_encoders`), and end-to-end MP4 encode/mux/decode roundtrip tests (`encoder_export.rs`).
- Completed Phase 5 export path with native `AacEncoder` (AAC-LC `SCE`/`CPE`, fast radix-2 `mdct_fast`, `AudioSpecificConfig`), `MediaError::Cancelled`, and `ExportSession` (`H.264` + `AAC-LC` MP4 export with cooperative `CancellationToken` and metadata preservation).
- Completed Phase 6 performance & GPU handoff: zero-copy `FrameUploadView` / `PlaneDescriptor` (`VideoFrame::as_upload_view`), fixed-point integer Bilinear scaling, `MediaSession::next_video_frame_rgba_pooled`, and CI release benchmark smoke step.
- Added native `WebM` (`AV1` + `Opus`) export (`WebmMuxer`, `Av1Encoder`, `OpusEncoder`, `ExportContainer::Webm`, `ExportConfig::new_webm`), `OggMuxer` + `OggOpusExportSession`, and `MP4` fast-start (`moov`-before-`mdat`).
- Added Baseline P-slice (`P_Skip`, `P_L0_16x16` 1-px & half-pel ME, CAVLC residual) and SIMD-friendly interior SAD fast-paths in `H264Encoder`, plus `rav1d` auto-threading in `Av1Decoder` and `hw.rs` hardware backend probing with `PreferHardware` registry fallback.
- Added pure-Rust RFC 9639 `FlacEncoder` (`CONSTANT`, `FIXED` + Rice, `VERBATIM`, CRC-8/16) and `FlacExportSession`.
- Added `MediaSession::extract_thumbnail_strip` (keyframe/adaptive/frame-accurate), `MediaSession::extract_waveform` (streaming min/max/RMS), and `RemuxContainer` + keyframe-aligned range trimming (`remux_with_options`).
- Added `EbuR128Meter` (ITU-R BS.1770-4 K-weighted gated LUFS), `SoftLimiter`, `AudioCompressor`, and `apply_fade_interleaved_f32` in `media-audio`.
- Added `CubeLut3d` (`.cube` parser + trilinear interpolation), `ColorGradeParams`, `ScaleAlgorithm::Lanczos3`, `composite_rgba8` (`BlendMode`), `render_transition_rgba8` (`TransitionKind`), `gaussian_blur_rgba8`, and `sharpen_rgba8` in `media-video`.
- Added `detect_scene_cuts` (64x36 luma MAD) and `detect_silence` (streaming RMS) in `media-engine`.
- Added zero-dependency SRT/WebVTT subtitle parsing, formatting, and time shifting (`SubtitleTrack` / `SubtitleCue`) in `media-container`.
- Added pure-Rust 2D translation `VideoStabilizer` (deshake with SAD motion estimation, EMA trajectory smoothing, and border-safe auto-zoom bilinear warp) in `media-video`.
- Added optional Linux `--features vaapi` `libva-drm` hardware decode backend in `media-codecs` (`VaApiDisplay`, `VaApiConfig`, `VaApiSurfaces`, `VaApiContext`, `VaApiBuffer`, `VaApiImage`), `hvcC` MP4 extradata extraction in `media-container`, and `MediaSession::open_path_prefer_hw` in `media-engine`:
  - `VaApiH264Decoder` (`prism-vaapi-h264`): H.264 Main/High with B-frame `RefPicList1`, POC reordering, and SPS display-dimension cropping (verified on live Intel iHD 24.1.0 at `320x240` and `1920x1080`).
  - `VaApiHevcDecoder` (`prism-vaapi-hevc`): HEVC (H.265) Main long-format decode with `pred_weight_table`, DPB/POC reordering, and B-frame support (verified on live Intel iHD 24.1.0).
  - `VaApiVp9Decoder` (`prism-vaapi-vp9`): VP9 Profile 0 superframe and uncompressed header decode with display-dimension cropping (verified on live Intel iHD 24.1.0 including non-multiple-of-16 `322x242` and `1280x720`).
  - `VaApiH264Encoder` (`VaApiH264EncoderConfig`) and `ExportConfig::with_prefer_hardware(true)`: Linux VA-API High Profile H.264 hardware encoding (`EncSliceLP`/`EncSlice` CQP with packed SPS/PPS/Slice headers and `avcC` MP4 output, verified end-to-end on live Intel iHD 24.1.0).

### Fixed
- Fixed `VaApiH264Decoder` returning coded macroblock height (`1088`) instead of SPS-cropped display height (`1080`) on 1080p High Profile streams via shared `crop_yuv420p` cropping (also applied to `VaApiVp9Decoder`).
- Fixed `surface_idx` reset bug across `VaApiH264Decoder`, `VaApiHevcDecoder`, and `VaApiVp9Decoder`, and wired `pred_weight_table` in `VaApiH264Decoder`.
- Fixed `VaApiH264Decoder` B-frame `reorder_buf` POC keying (verified `1920x1080` High `bframes=2` `MAD < 5.0` vs software decoder).
- Fixed concurrent `vaInitialize`/`vaTerminate` driver corruption in `vaapi.rs` via `VA_LIFECYCLE_LOCK`.
- Fixed `VaApiHevcDecoder` slice RPS (`ShortTermRps`), `ref_pic_lists_modification` (`RefPicList`), and `POC` reference-update rules for B-frames (verified `MAD=0.000` vs `ffmpeg`).
- Fixed `VaApiHevcDecoder` `ChromaOffsetL0`/`ChromaOffsetL1` calculation in `parse_pred_weight_table` to use full `ChromaWeight = (1 << chroma_log2_wd) + delta_chroma_weight` (eliminating `+127` chroma shifts on weighted-prediction HEVC slices; regression test `vaapi_hevc_weighted_prediction_preserves_chroma`).
- Fixed `AacDecoder` clamping long-window (`1024`-bin) scalefactor bands to `128` in `dequantize_and_pns` and `apply_stereo_tools`, restoring full `3–24 kHz` frequency response (regression test `aac_decoder_preserves_high_frequency_long_window_bands`).

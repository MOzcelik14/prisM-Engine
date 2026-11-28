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

## Phase 2 — Container Support (MP4/MOV Demuxing — Complete)
- ISO BMFF box parser (`ftyp`, `moov`, `trak`, `mdia`, `stbl`, `mdat`)
- Sample table indexing (`stts`, `stsc`, `stsz`, `stco`/`co64`, `ctts`, `stss`)
- `Demuxer` implementation for MP4/MOV with SMPTE `timecode` metadata extraction
- In-memory keyframe index and GOP-aware keyframe seeking (`SeekMode::KeyframeBefore`)

**Exit Criteria:** Probing and demuxing all MP4/MOV test assets matches reference packet counts, PTS/DTS values, and keyframe positions bit-for-bit; truncated/corrupted boxes fail gracefully without unbounded allocations.

## Phase 3 — Video Decoding & Color Conversion (In Progress)
- [x] `Yuv420p -> Rgba8` color conversion in `media-video` (BT.601 / BT.709, Limited / Full range)
- [x] H.264/AVC NAL, RBSP, AVCC (`avcC`), Annex-B, SPS, PPS, SliceHeader, and CABAC arithmetic decoder
- [x] **H.264/AVC 8-bit 4:2:0** macroblock reconstruction (`I_PCM`, `I_16x16`, `I_4x4`, `P_Skip`, `P_L0_16x16`, quarter-pel motion compensation, in-loop deblocking, and DPB)
- [x] Frame-accurate seek helper (`MediaSession::seek_frame_accurate` in `media-engine`)
- [x] Reusable decoder session lifecycle (`reset` across scrubbing)

**Exit Criteria:** Decoded `Yuv420p` frames match reference decoder output bit-exact (or PSNR/exactness threshold for any documented rounding) across all H.264 test clips; cold keyframe-to-target seek completes under 50 ms on 1080p intra/short-GOP test clips in release builds.

## Phase 4 — Audio Infrastructure & A/V Sync (In Progress)
- [x] Sample format conversion & resampling (`convert_audio_frame`, `to_playback_s16le_48k_stereo`: `F32 Planar -> 48 kHz stereo I16 Interleaved`)
- [x] `PcmDecoder` (`U8`/`I16`/`I32`/`F32`) registered in `CodecRegistry`
- [ ] Audio packet framing and sample-accurate PTS tracking
- [ ] `AAC` audio decoder in MP4

**Exit Criteria:** Decoded audio matches reference PCM within `<= 1 LSB` (or exact for integer PCM) and maintains zero-drift integer timestamp alignment with video streams over 60+ minute synthetic timeline tests.

---

## Milestone: `triM.` Playback & Scrubbing Migration Readiness
Before enabling `prisM. Engine` behind `triM.`'s backend trait (strangler pattern):
- MP4/MOV + H.264/AVC + AAC/PCM decode pipeline works end-to-end without spawning `ffmpeg`/`ffprobe`
- Unsupported codecs/containers deterministically return `MediaError::UnsupportedCodec` / `UnsupportedFormat` so `triM.` falls back cleanly
- Sustained scrubbing/playback soak test shows bounded RSS growth (no per-frame heap leak)
- Multi-clip parallel decode verified under `Send + Sync`

---

## Phase 5 — Encoding & Muxing (Export Path)
- Native `Encoder` pipeline (`H.264` + `AAC`) and `Muxer` implementation (`MP4`)
- Bitrate/CRF control, cancellation hooks, and metadata preservation

**Exit Criteria:** Exported MP4 files are playable and pass container/bitstream validation without errors; mid-export cancellation cleans up resources deterministically.

## Phase 6 — Performance & Buffer Pooling
- Frame buffer pooling (`FramePool` trait) and zero-copy GPU plane handoff
- SIMD acceleration and multithreaded slice/frame processing
- Automated benchmarks and regression tracking

**Exit Criteria:** Measurable throughput and memory-churn improvements over Phase 3/4 baselines tracked in CI/benchmarks.

## Phase 7 — Full Application Integration
- Full integration with **triM.** (playback, scrubbing, proxies/thumbnails/waveforms, export), **steM.**, and **beaM.**
- Hardware-accelerated backends via `CodecRegistry` (and `media-ffi` where justified)

**Exit Criteria:** **triM.** runs end-to-end editing workflows on supported formats with zero runtime FFmpeg dependency.

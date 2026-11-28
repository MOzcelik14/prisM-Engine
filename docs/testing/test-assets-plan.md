[English](test-assets-plan.md) | [Türkçe](test-assets-plan.tr.md)

# Test Assets Plan (Licensing-Clean)

To validate MP4/MOV demuxing (Phase 2), H.264 8-bit 4:2:0 decoding (Phase 3), and AAC/PCM audio decoding (Phase 4) without introducing copyright or licensing issues, **prisM. Engine** uses **synthetic, reproducibly generated** and **open conformance** test assets.

## 1. Synthetic Clips (Generated Locally / in CI Dev Scripts)
Generated externally during development/CI using `ffmpeg` (never at engine runtime) with deterministic parameters:

| Asset Name | Container / Codecs | Purpose |
| :--- | :--- | :--- |
| `synth_320x240_30fps_intra.mp4` | MP4 / H.264 Baseline (all-IDR) + silent PCM/AAC | Fast sanity check, intra-only decoding, keyframe index |
| `synth_320x240_24000_1001_gop.mp4` | MP4 / H.264 Main (CABAC, B-frames, 23.976 fps) + AAC 48kHz stereo | DPB reordering, `ctts` PTS/DTS offset, NTSC rational timebase, A/V sync |
| `synth_odd_dims_322x182.mp4` | MP4 / H.264 High 4:2:0 (non-multiple-of-16 dimensions) | Cropping rectangle (`frame_cropping_flag`), plane stride handling |
| `synth_color_bt709_limited.mp4` | MP4 / H.264 + SMPTE `tmcd` track | `Yuv420p -> Rgba8` color accuracy & SMPTE start timecode parsing |
| `adversarial_truncated_*.mp4` | Truncated / corrupted boxes & NALUs | Zero-panic, bounded-allocation, deterministic `MediaError` checks |

## 2. External Conformance Vectors (Optional)
- **ITU-T H.264 Conformance Bitstreams** (publicly distributed standard test vectors) for verifying CAVLC, CABAC, deblocking, and DPB reference management against reference YUV hashes (SHA-256).

## 3. Repository Hygiene
- Do **not** commit large binary media files directly into Git history.
- Provide a reproducible generation script (`scripts/gen_test_assets.sh` in Phase 2) and store expected reference SHA-256 / frame-count manifests in Git.

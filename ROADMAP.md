[English](ROADMAP.md) | [Türkçe](ROADMAP.tr.md)

# Roadmap

This roadmap outlines the phased engineering milestones for **prisM. Engine**. Dates are intentionally omitted; progression is driven by correctness, test coverage, and architectural verification rather than arbitrary deadlines.

## Phase 0 — Foundation (Current)
- Cargo workspace setup (`media-core`, `media-io`, `media-container`, `media-video`, `media-audio`, `media-codecs`)
- Core types (`Packet`, `Frame`, `TimeBase`, `Timestamp`, `Stream`, `MediaInfo`, `MediaError`)
- Bounded I/O abstractions and codec/container traits
- Bilingual documentation and Architecture Decision Records (ADRs)
- Linux CI (`rustfmt`, `clippy`, unit/integration/doc tests)

## Phase 1 — Media I/O
- Buffered streaming and non-seekable source support
- Bitstream reader (`BitReader`) with Exp-Golomb (`ue(v)`, `se(v)`) support for video headers
- Adversarial and truncated input test suites

## Phase 2 — Container Support
- ISO BMFF (MP4/MOV) box parser (`ftyp`, `moov`, `trak`, `mdia`, `stbl`, `mdat`)
- Sample table indexing (`stts`, `stsc`, `stsz`, `stco`/`co64`, `ctts`, `stss`)
- MP4/MOV demuxer implementing `media-container::Demuxer`
- Keyframe-accurate container seeking

## Phase 3 — Video Decoding
- First codec target: **H.264/AVC 8-bit 4:2:0**
- Annex-B / AVCC NAL unit parsing
- SPS, PPS, and slice header decoding
- CAVLC and CABAC entropy decoding
- Intra/inter prediction, inverse transform, dequantization, and deblocking filter
- Decoded Picture Buffer (DPB) and reference frame management
- Reference output verification against external test vectors

## Phase 4 — Audio Infrastructure
- Audio packet framing and synchronization
- Initial audio codec support (e.g., AAC / PCM / FLAC)
- Sample format conversion and channel layout remapping

## Phase 5 — Encoding
- Native encoder pipeline architecture (`media-codecs::Encoder`)
- Container muxing implementation (`media-container::Muxer`)
- Bitrate control and packetization

## Phase 6 — Performance
- SIMD acceleration (platform-aware paths)
- Multithreaded frame/slice processing
- Buffer pooling and zero-copy optimizations
- Automated benchmarks and regression tracking

## Phase 7 — Application Integration
- Integration with **triM** (video editing), **steM** (audio production), **beaM** (image processing), and other prisM Suite applications
- Stable public engine facade and C/FFI API if required by downstream consumers

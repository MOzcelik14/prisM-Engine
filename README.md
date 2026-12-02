[English](README.md) | [Türkçe](README.tr.md)

<p align="center">
  <img src="assets/prism-engine-logo.svg" alt="prisM. Engine Logo" width="160" />
</p>

# prisM. Engine

> **Status: Active Development (Phases 0–6 Complete, Phase 7 In Progress).**  
> **prisM. Engine** now powers native MP4/MOV/fMP4/MKV demuxing, H.264 (Baseline/Main/High) & AAC-LC/PCM decoding/encoding, A/V sync, and zero-copy GPU plane handoff, with `triM`, `steM`, and `beaM` integration underway.

**prisM. Engine** is a modular, independent multimedia engine designed for high-performance media processing. It is being built primarily in Rust to serve as the shared media infrastructure for the **prisM Suite** ecosystem (including **triM** for video editing, **steM** for audio production, and **beaM** for image processing), while remaining strictly decoupled from application-specific business logic.

---

## Philosophy

- **Rust-first:** Memory safety, strong type guarantees, explicit resource ownership, and predictable concurrency form the core architectural layer.
- **FFI-friendly:** Native C/C++ or platform-specific acceleration libraries can be integrated when technically justified, isolated behind safe Rust boundaries.
- **FFmpeg-independent:** FFmpeg is **not** a runtime dependency. The engine will never spawn `ffmpeg`, `ffprobe`, or `ffplay` subprocesses.
- **Modular & Cross-platform:** Clean crate boundaries across Linux, Windows, and macOS.

---

## Architecture Overview

```text
Application (triM / steM / beaM / ...)
    |
    v
prisM. Engine Public API (planned)
    |
    +---- media-container (Demuxer / Muxer / Probe traits)
    +---- media-codecs    (Decoder / Encoder / Registry)
    +---- media-video     (VideoFrame / Plane / PixelFormat)
    +---- media-audio     (AudioFrame / AudioBuffer / SampleFormat)
    +---- media-io        (MediaSource / FileSource / MemorySource / ByteReader)
    |
    v
media-core (Packet / Frame / TimeBase / Timestamp / Stream / MediaInfo / MediaError)
```

For a detailed technical breakdown, see [ARCHITECTURE.md](ARCHITECTURE.md).

### Workspace Crates

| Crate | Responsibility | Current Status |
| :--- | :--- | :--- |
| `media-core` | Core types (`Packet`, `Frame`, `TimeBase`, `Timestamp`, `Stream`, `MediaInfo`, `MediaError`) | Phase 0 implemented |
| `media-io` | I/O traits, readers, and bitstream parser (`MediaSource`, `FileSource`, `MemorySource`, `StreamSource`, `ByteReader`, `BitReader`) | Phase 1 implemented |
| `media-engine` | High-level session facade (`MediaSession`, frame-accurate seeking, `CancellationToken`) | Phase 4 implemented |
| `media-container` | Container interfaces and MP4/MOV demuxer (`Demuxer`, `Muxer`, `ProbeResult`, `Mp4Demuxer`, `probe_mp4`) | Phase 2 implemented |
| `media-video` | Video buffers and formats (`VideoFrame`, `Plane`, `PixelFormat`, `ColorSpace`) | Phase 0 implemented |
| `media-audio` | Audio buffers and formats (`AudioFrame`, `AudioBuffer`, `SampleFormat`, `ChannelLayout`) | Phase 0 implemented |
| `media-codecs` | Codec traits and registry (`Decoder`, `Encoder`, `CodecRegistry`) | Phase 0 interfaces |

> Note: `media-ffi` is intentionally deferred until a concrete foreign-library integration requirement exists.

---

## Current Implementation Status

- **Implemented:** Cargo workspace (Rust edition 2024), foundational data types, checked time-base rescaling, bounded I/O readers, video/audio frame allocation with overflow checks, container/codec trait boundaries, unit/integration tests, and Linux CI.
- **Not yet implemented:** MP4/MOV demuxing, H.264/AVC decoding, audio decoding, encoding, color/pixel conversion pipelines, and hardware acceleration.

---

## Building and Testing

### Prerequisites

- Stable Rust toolchain (MSRV 1.85+, tested with `rust-toolchain.toml` stable)
- `rustfmt` and `clippy`

### Commands

```bash
# Check formatting
cargo fmt --all -- --check

# Run Clippy with warnings treated as errors
cargo clippy --workspace --all-targets -- -D warnings

# Build all workspace crates
cargo build --workspace --all-targets

# Run unit and integration tests
cargo test --workspace --all-targets

# Run documentation tests
cargo test --doc --workspace
```

---

## Roadmap

See [ROADMAP.md](ROADMAP.md) for the phased development plan, starting with **Phase 1 (Media I/O)**, **Phase 2 (MP4/MOV Demuxing)**, and **Phase 3 (H.264/AVC 8-bit 4:2:0 Decoding)**.

---

## Contributing

Contributions are welcome in both English and Turkish. Please read [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md) before opening a pull request.

---

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option.

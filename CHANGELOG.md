# Changelog

All notable changes to **prisM. Engine** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Conventional Commits](https://www.conventionalcommits.org/).

## [Unreleased]

### Added
- Initial Cargo workspace with Rust edition 2024 (`media-core`, `media-io`, `media-container`, `media-video`, `media-audio`, `media-codecs`).
- Core media types (`Packet`, `Frame`, `TimeBase`, `Timestamp`, `Stream`, `MediaInfo`, `MediaError`).
- Bounded I/O abstractions (`MediaSource`, `FileSource`, `MemorySource`, `ByteReader`).
- Container (`Demuxer`, `Muxer`, `ProbeResult`) and codec (`Decoder`, `Encoder`, `CodecRegistry`) interfaces.
- Video (`VideoFrame`, `Plane`, `PixelFormat`, `ColorSpace`) and audio (`AudioFrame`, `AudioBuffer`, `SampleFormat`, `ChannelLayout`) frame structures.
- Integration test suites across core crates and GitHub Actions CI for Linux.
- Bilingual documentation (`en` / `tr-TR`) and Architecture Decision Records (ADRs).
- Dual licensing under `MIT OR Apache-2.0` (`LICENSE-MIT`, `LICENSE-APACHE`).

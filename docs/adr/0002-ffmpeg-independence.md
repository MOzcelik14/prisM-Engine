[English](0002-ffmpeg-independence.md) | [Türkçe](0002-ffmpeg-independence.tr.md)

# ADR 0002: FFmpeg Independence

## Status
Accepted

## Context
Many multimedia tools wrap `ffmpeg`/`ffprobe` CLI binaries or bind directly to `libav*` as their primary architecture. Doing so couples the engine to external process management, licensing constraints, and opaque internal state.

## Decision
1. **FFmpeg is not a runtime dependency** of **prisM. Engine**.
2. The engine will **never** spawn `ffmpeg`, `ffprobe`, or `ffplay` subprocesses.
3. FFmpeg may be used externally during development for reference decoding/encoding, test fixture generation, output verification, and benchmark comparisons.

## Consequences
- Predictable, embeddable library behavior across desktop and sandboxed environments.
- Full control over memory ownership, frame lifecycle, error reporting, and licensing.
- Higher initial engineering investment for demuxers (MP4/MOV) and codecs (H.264/AVC), mitigated by phased milestones.

[English](0001-rust-first-architecture.md) | [Türkçe](0001-rust-first-architecture.tr.md)

# ADR 0001: Rust-First, FFI-Friendly Architecture

## Status
Accepted

## Context
**prisM. Engine** must power high-performance video editing, playback, and media-conversion applications (such as **triM**) across Linux, Windows, and macOS while processing untrusted binary media streams safely.

## Decision
1. **Rust is the primary implementation language** for all core types, I/O, container parsing, frame buffers, and native codecs.
2. **FFI is supported at well-defined boundaries**, not avoided dogmatically. When a C/C++ library or platform SDK provides a clear technical advantage (e.g., hardware acceleration or specialized codecs), it may be wrapped in a dedicated `media-ffi` crate behind safe Rust traits (`media-codecs::Decoder` / `Encoder`).
3. **No speculative FFI:** `media-ffi` is deferred until an actual integration requirement exists.

## Consequences
- Strong memory safety and explicit resource ownership across the core pipeline.
- Clean separation between safe public APIs and any future `unsafe` foreign bindings.
- Zero external C/C++ build-toolchain complexity during Phase 0–2.

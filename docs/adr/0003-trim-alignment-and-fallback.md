[English](0003-trim-alignment-and-fallback.md) | [Türkçe](0003-trim-alignment-and-fallback.tr.md)

# ADR 0003: Consumer Alignment & Strangler Fallback Contract

## Status
Accepted (Phase 0 alignment) / Proposals noted for Phase 2–4

## Context
**triM.** (GPL-3.0-or-later) will be the first real consumer of **prisM. Engine** (MIT OR Apache-2.0), migrating incrementally via a strangler pattern behind a backend trait. The engine must serve NLE requirements (exact integer time, frame-accurate seeking, clean fallback) without leaking any **triM.**-specific types, business logic, or GPL-3.0 code.

## Decision
1. **Strict independence:** **prisM. Engine** never depends on **triM.** and exposes only domain-neutral multimedia primitives.
2. **Deterministic fallback contract:**
   - `CodecRegistry::supports_decoder(&CodecId)` lets consumers check codec support before opening a pipeline.
   - `MediaError::is_unsupported()` / `is_unsupported_codec()` and `is_recoverable()` give host apps an unambiguous signal to fall back to a legacy backend on `UnsupportedCodec` / `UnsupportedFormat`.
3. **Exact integer time:** `TimeBase::from_rational` / `as_rational` and `Timestamp::checked_add` / `checked_sub` enable lossless frame-to-PTS mapping without `f64` drift.
4. **Deferred proposals (for Phase 2–4):**
   - A `MediaSession` / `SeekablePipeline` helper for frame-accurate GOP-aware seeking (decode forward from keyframe and discard pre-target frames).
   - A lightweight `CancellationToken` (e.g., `Arc<AtomicBool>`-backed) and `ProgressCallback` trait for long-running proxy/export operations.

## Consequences
- **triM.** can adopt **prisM. Engine** per-codec/per-container without an all-or-nothing rewrite.
- Engine licensing remains cleanly `MIT OR Apache-2.0`.

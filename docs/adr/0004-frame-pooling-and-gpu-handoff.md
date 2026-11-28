[English](0004-frame-pooling-and-gpu-handoff.md) | [Türkçe](0004-frame-pooling-and-gpu-handoff.tr.md)

# ADR 0004: Frame Buffer Pooling & GPU Handoff Strategy

## Status
Accepted (Phase 0 ownership hooks) / Proposed (`FramePool` & color conversion for Phase 3/6)

## Context
Video editors decode and upload frames continuously at 24–60+ fps. Allocating and freeing multi-megabyte frame buffers on every decoded frame causes allocator churn, while **prisM. Engine**'s H.264 decoder outputs `PixelFormat::Yuv420p` whereas consumers like **triM.**'s `GpuCompositor` currently upload `RGBA8` textures.

## Decision
1. **Zero-copy buffer reclamation (Implemented):** `Plane::into_vec(self)` and `PixelBuffer::into_planes(self)` allow consumers to reclaim owned `Vec<u8>` allocations into their own bounded buffer pools without extra copies.
2. **Color conversion & GPU handoff (Proposed for Phase 3):**
   - Provide a `Yuv420p -> Rgba8` converter in `media-video` (respecting `ColorSpace` and `ColorRange`) so `RGBA8`-only GPU renderers work out of the box.
   - Keep `Plane::stride()` and `Plane::row_bytes()` explicit so GPU renderers can also upload `Y`, `U`, `V` planes directly in a fragment shader (`GL_UNPACK_ROW_LENGTH`) without CPU color conversion.
3. **Engine-level `FramePool` trait (Proposed for Phase 6):** Introduce an optional `FramePool` / `BufferAllocator` trait passed to decoders so DPB reference frames and output frames reuse pre-allocated slabs.

## Consequences
- Zero external pool dependency or lock contention imposed in Phase 0.
- Smooth upgrade path from CPU `Yuv420p -> Rgba8` to direct planar GPU texture upload.

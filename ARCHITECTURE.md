[English](ARCHITECTURE.md) | [Türkçe](ARCHITECTURE.tr.md)

# Architecture

## 1. Workspace Design

**prisM. Engine** is organized as a modular Cargo workspace using Rust edition 2024. Each crate has a single, well-defined responsibility and strict dependency direction so that higher-level layers can evolve independently without circular coupling.

```text
media-codecs  --->  media-video, media-audio  --->  media-core
media-container --> media-io                  --->  media-core
```

### Crate Responsibilities

- **`media-core`**: Zero-dependency foundational vocabulary (`Packet`, `Frame`, `FrameInfo`, `TimeBase`, `Timestamp`, `Rational`, `Stream`, `StreamId`, `MediaInfo`, `Metadata`, `CodecId`, `CodecParameters`, `MediaError`).
- **`media-io`**: Byte-level input abstractions (`MediaSource`, `FileSource`, `MemorySource`) and `ByteReader`, enforcing explicit bounds on allocations parsed from untrusted media streams.
- **`media-container`**: Demuxing (`Demuxer`), muxing (`Muxer`), seeking (`SeekMode`), and format probing (`ProbeResult`, `ProbeConfidence`).
- **`media-video`**: Video-specific frame and pixel representations (`VideoFrame`, `PixelBuffer`, `Plane`, `PixelFormat`, `ChromaSubsampling`, `ColorSpace`, `ColorRange`).
- **`media-audio`**: Audio-specific frame and sample representations (`AudioFrame`, `AudioBuffer`, `SampleFormat`, `SampleLayout`, `ChannelLayout`).
- **`media-codecs`**: Push/pull codec traits (`Decoder`, `Encoder`), `DecodedFrame`, capability metadata (`CodecCapabilities`, `CodecDescriptor`), and `CodecRegistry`.

### Deferred Crate: `media-ffi`

`media-ffi` is **not** created during Phase 0. Speculative FFI wrappers without a concrete foreign library target add maintenance overhead without architectural value. When a C/C++ codec or platform SDK integration is justified, `media-ffi` will be introduced to isolate `unsafe` bindings and expose safe `media-codecs::Decoder` / `Encoder` implementations.

---

## 2. Media Data Flow

```text
MediaSource (FileSource / MemorySource)
    |
    v
Demuxer::next_packet()  --->  Packet (compressed bytes + pts/dts + time_base)
    |
    v
Decoder::send_packet(&packet)
Decoder::receive_frame() ---> DecodedFrame::Video(VideoFrame) | DecodedFrame::Audio(AudioFrame)
```

---

## 3. Frame and Packet Lifecycle

1. **Demuxing**: The demuxer reads container framing via `MediaSource` / `ByteReader`, extracts elementary stream payloads into owned `Packet` buffers, and attaches container-level `pts`, `dts`, `duration`, `time_base`, and `PacketFlags` (such as `KEYFRAME`).
2. **Decoding**: The caller submits `Packet` references to `Decoder::send_packet`. Because codecs like H.264 reorder frames using a Decoded Picture Buffer (DPB), `receive_frame` may return `MediaError::NeedMoreData` until sufficient reference frames or AU boundaries are available.
3. **Draining & Seeking**: At end-of-stream, `Decoder::flush` signals that buffered frames should be drained until `MediaError::EndOfStream`. On seek, `Demuxer::seek` repositions the container and `Decoder::reset` clears stale DPB state.

---

## 4. Container / Codec Separation

Containers (e.g., MP4/MOV) and codecs (e.g., H.264/AVC) are strictly decoupled:
- `media-container` never depends on `media-codecs`, `media-video`, or `media-audio`.
- Demuxers emit `CodecParameters` (including out-of-band `extra_data` such as `avcC`) and `Packet` values.
- Codecs consume `CodecParameters` and `Packet` values without knowing which container delivered them.

---

## 5. Rust / FFI Boundaries

- Public APIs across all crates are 100% safe Rust.
- `unsafe_code` is set to `warn` at the workspace level.
- Any future `unsafe` block (SIMD intrinsics or C/C++ FFI) must be small, isolated, and documented with a `// SAFETY:` comment explaining all invariants.
- Foreign library types must never leak into public engine APIs.

---

## 6. Error Handling

All fallible operations return `media_core::Result<T>` (`Result<T, MediaError>`).
- `std::io::ErrorKind::UnexpectedEof` maps directly to `MediaError::UnexpectedEof`.
- Malformed headers, out-of-range strides, zero/overflowing dimensions, and oversized allocation requests fail deterministically with `MediaError::InvalidData`, `InvalidDimensions`, or `BufferTooSmall`.
- Flow-control states (`NeedMoreData`, `EndOfStream`) are explicit error variants rather than panics or sentinel values.

---

## 7. Memory Ownership & Bounded Allocation

- `Packet`, `VideoFrame`, and `AudioFrame` own their backing `Vec<u8>` / `Plane` allocations explicitly.
- `ByteReader::read_vec_bounded(len, max_bytes)` prevents adversarial container box sizes from triggering OOM allocations.
- `Plane::new`, `VideoFrame::allocate`, and `AudioFrame::allocate` use checked integer arithmetic (`checked_mul`, `div_ceil`) to prevent integer overflow.

---

## 8. Concurrency Strategy

- Core traits (`MediaSource`, `Demuxer`, `Decoder`, `Encoder`) require `Send`, allowing pipelines to move demuxers and decoders onto dedicated worker threads.
- `CodecRegistry` factories require `Send + Sync` so a shared registry can instantiate independent decoder instances across threads.
- Future multithreaded decoding (frame-level and slice-level parallelism) will be encapsulated inside codec implementations without complicating the public `Decoder` trait.

---

## 9. Future Hardware Acceleration

Hardware acceleration backends (e.g., VA-API, VideoToolbox, Direct3D/MediaFoundation, Vulkan Video) will plug into `CodecRegistry` with `CodecCapabilities { hardware_accelerated: true, .. }`. Applications will be able to query or prioritize backends via `CodecDescriptor` without changing pipeline code.

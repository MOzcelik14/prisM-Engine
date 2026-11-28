[English](SECURITY.md) | [Türkçe](SECURITY.tr.md)

# Security Policy

## Threat Model

Multimedia parsers, demuxers, and decoders routinely process untrusted binary inputs from local files or network streams. Accordingly, **prisM. Engine** treats malformed, truncated, and adversarial media inputs as first-class security concerns:

- **Memory safety:** Implemented in safe Rust by default (`unsafe_code = "warn"`).
- **Bounded allocations:** Container and bitstream parsers must enforce explicit allocation limits (e.g., `ByteReader::read_vec_bounded`) rather than trusting length prefixes directly.
- **Integer overflow protection:** Dimension, stride, timestamp, and buffer size calculations must use checked arithmetic.
- **No shell/subprocess execution:** The engine never invokes external media binaries (`ffmpeg`, `ffprobe`, etc.).

## Reporting a Vulnerability

If you discover a memory safety issue, out-of-bounds read/write, unbounded allocation (DoS), or parser crash:

1. **Do not** open a public issue with exploit details before coordination.
2. Report the issue privately to the repository maintainer (`MOzcelik14`) via GitHub Security Advisories (`Security` tab -> `Report a vulnerability`).
3. Include a minimal reproducible sample or byte sequence, affected crate/version, and observed behavior.

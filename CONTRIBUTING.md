[English](CONTRIBUTING.md) | [Türkçe](CONTRIBUTING.tr.md)

# Contributing to prisM. Engine

Thank you for your interest in **prisM. Engine**. Contributions and technical discussions are welcome in both **English** and **Turkish**.

## Engineering Standards

1. **Correctness before optimization:** Every new parser, demuxer, or codec component must handle malformed, truncated, and adversarial inputs safely without panicking.
2. **No FFmpeg runtime dependence:** Do not introduce dependencies or subprocess calls to `ffmpeg`, `ffprobe`, or `ffplay`.
3. **Minimal dependencies:** External crates must be justified in terms of licensing, maintenance, security, and portability.
4. **Unsafe Rust policy:** `unsafe` is only permitted when technically justified (e.g., isolated FFI or SIMD) and must include a `// SAFETY:` comment documenting all invariants.
5. **Source code language:** All identifiers, types, comments, docstrings, error messages, and commit messages must be in **English**.

## Bilingual Documentation Policy

All major documentation (`README`, `ARCHITECTURE`, `ROADMAP`, `CONTRIBUTING`, `SECURITY`, and ADRs) is maintained in both English and Turkish (`.tr.md`). When updating any of these documents, update both language versions together to keep technical claims synchronized.

## Commit Conventions

Use [Conventional Commits](https://www.conventionalcommits.org/):
- `feat:` new feature or crate capability
- `fix:` bug fix
- `docs:` documentation or ADR updates
- `refactor:` internal restructuring without behavior change
- `test:` adding or improving tests
- `build:` workspace, dependency, or toolchain changes
- `ci:` CI workflow updates
- `perf:` performance improvements

## Pre-Submission Checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo test --doc --workspace
```

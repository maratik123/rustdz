# Plan: pure-Rust zstd (rustdz)

## Goals

- API-compatible with `zstd` (zstd-rs): same names and behavior.
- 100% safe Rust, no C/FFI.
- DoD: every test that passes via the zstd-rs API passes via rustdz; every Zstandard test passes.

## Structure

- `lib` — public API (compress/decompress, Compressor/Decompressor, dict API).
- `format` — Zstandard format (magic, frame header, content size, checksum).
- `compress` — hash tables, match finding, entropy coding (Huffman/FSE/tANS).
- `decompress` — decoding.
- `dict` — dictionary.
- `error` — errors (`thiserror` enum internally; `std::io::Error` at the zstd-rs compatibility boundary).
- `tests/` — ported zstd-rs tests + Zstandard test vectors.

## Status

Phase 1 (Foundation) done; Phase 2 (Decompression) done (2.1.1–2.1.10). Note: 2.2 (ported decompression tests) remains pending. Phase 3 (Compression) in progress. See `docs/conventions.md` for lints, product-code rules and verification.

## Roadmap

See `docs/roadmap.md` for the phased plan (foundation → decompression → compression → dictionary → feature parity с zstd-rs → full DoD).

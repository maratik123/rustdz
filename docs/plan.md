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
- `error` — errors (`thiserror` enum; returned directly from public API; `io::Error` only at the `std::io::Read`/`std::io::Write` trait boundary).
- `tests/` — ported zstd-rs tests + Zstandard test vectors.

## Status

Phase 1 (Foundation) done; Phase 2 (Decompression) done (2.1–2.4). Phase 3 (Compression) done. Phase 4 (Dictionary API) done — see `docs/4-dictionary.md`. Phase 5 (Feature parity with zstd-rs) done — see `docs/5-parity.md`. See `docs/conventions.md` for lints, product-code rules and verification.

## Public API notes

- `decompress` and `format` are public modules (adopted API, not hidden);
  `bulk` and `stream` expose the supported high-level entry points
  (`bulk::decompress`, `bulk::Decompressor`, `stream::read::Decoder`).
- `compress_bound` and `compression_level_range()` are implemented (Phase 3) —
  public for API parity with `zstd`.
- RFC 9659 (HTTP "zstd" content coding) requires decoders to support Window_Size
  up to and including 8 MB; rustdz does not enforce this cap — it is the
  responsibility of consumers of the library. The existing 8 MB-window test
  fixtures (large-l3-w23, multi-block-l3-w23) confirm the library supports an
  8 MB window; callers implementing HTTP zstd content coding must enforce the
  8 MB ceiling themselves.

## Roadmap

See `docs/roadmap.md` for the phased plan (foundation → decompression → compression → dictionary → feature parity с zstd-rs → full DoD).

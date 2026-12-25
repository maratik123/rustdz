# RFC amendments (divergences from RFC 8878)

The C reference implementation (`zstd-rs/zstd-safe/zstd-sys/zstd`) is the
authoritative source for rustdz. Where the RFC disagrees with the C implementation,
follow the C implementation and record the divergence here.

## Content size encoding: multi-segment frames with a known small size

- **RFC 8878** (Table 7): any size may be written with any compatible variant
  ("It's allowed to represent a small size (for example 18) using any compatible
  variant"), so a small size in a multi-segment frame may be written as the 4-byte
  field with a direct value.
- **C reference** (`ZSTD_writeFrameHeader`): the FCS flag code is computed purely
  from the size — `pledged >= 256`, `pledged >= 65536+256`, `pledged >= 0xFFFFFFFF`
  — and flag 0 (< 256) writes a 1-byte field only when `singleSegment` is set;
  otherwise the size is reported as "unknown" (no content-size field is written).
- **rustdz**: follows the C reference. A multi-segment frame with a known size
  below 256 is encoded as FCS 0 with no field (size treated as unknown), not as a
  4-byte field.

Notes:
- Parsing must remain permissive: a 4-byte field is read directly (0..=2^32−1),
  and small values are accepted, so a multi-segment frame that stores a small size
  via the 4-byte variant (permitted by RFC 8878) can still be parsed and sized
  correctly.
- The 4-byte write boundary ends at 0xFFFFFFFE; 0xFFFFFFFF and above use the 8-byte
  field (flag 3), matching the C reference.

## RFC 9659 8 MB window cap — not enforced

- **RFC 9659** (HTTP "zstd" content coding): encoders MUST NOT generate frames
  requiring a larger window than 8 MB; decoders MUST support a Window_Size up to
  and including 8 MB (windowLog 23).
- **C reference** (`zstd-rs/.../zstd`): does NOT enforce this cap either.
  `ZSTD_c_windowLog` is clamped between `ZSTD_WINDOWLOG_ABSOLUTEMIN` (10) and
  `ZSTD_WINDOWLOG_MAX` (31 on 64-bit; 30 on 32-bit) — no 8 MB ceiling exists.
  RFC 8878 likewise allows window sizes up to 128 MB / 32-bit windows.
- **rustdz**: matches the C reference. rustdz does NOT enforce the 8 MB cap;
  it is the responsibility of consumers of the library (HTTP "zstd" content
  coding callers must enforce the 8 MB ceiling themselves). The 8 MB window is
  covered by tests (large-l3-w23, multi-block-l3-w23) purely as evidence of
  support, not as enforcement.

Notes:
- No enforcement was added to rustdz (no `ZSTD_c_windowLog`-style ceiling,
  no public API change). Divergence status: **no divergence from the C
  reference**; RFC 9659's cap is a consumer-side requirement, not a library
  enforcement.

## Public API divergences (rustdz vs zstd-rs)

These are not RFC 8878 divergences but rustdz-vs-zstd-rs API/behavior divergences, recorded for parity documentation:

- **Error model**: `Error::NotYetImplemented` is a new public error variant. It replaced `InvalidArgument("parameter not implemented")` for unimplemented parameter/feature arms; non-implemented variants return `NotYetImplemented` (out-of-range/invalid values return `InvalidArgument`). The `Unsupported` variant was removed entirely. Experimental exposure (e.g. `EncoderDictionary::new/try_new`, experimental variants) is never gated behind a feature; it is documented in rustdoc instead and does not produce an error.
- **NbWorkers removed**: `NbWorkers` is gone from `CParameter` (public API change). `multithread()` remains the single MT toggle; MT state is set through the `multithread(Option<u32>)` method, not a parameter.
- **JobSize / OverlapSizeLog — MT-only**: these parameters are accepted and clamped but silently ignored in the single-thread path (no error). Bounds mirror the C reference: `JobSize` is clamped to 512 KiB..256 MB on 64-bit (1 GB on 32-bit) / `OverlapSizeLog` to 0..9; `0` means "use the default".
- **Row-scaffold limitation**: resolved in 9.2 (per-job persistent tag tables and hash cache for greedy/lazy/lazy2 row paths). No future divergence.

## Known latent bug (C reference): unchecked Greedy-strategy table repeat

- **Symptom**: encoding a multi-block frame with a Greedy strategy (`strategy < ZSTD_lazy`) can fail in the FSE sequence encoder. The repeated-table path has no fit-check: `ZSTD_selectEncodingType` (`lib/compress/zstd_compress_sequences.c`, Greedy branch) returns `set_repeat` whenever `*repeatMode == FSE_repeat_valid && nbSeq < 1000`, without checking that the previous block's CTable can encode this block's symbols; `ZSTD_buildCTable` (`set_repeat` case) then copies the previous table verbatim; `FSE_encodeSymbol` (`lib/common/fse.h`) reads `symbolTT[symbol]` for the current symbol, which is out of range when the block's highest code exceeds the repeated table's `maxSymbolValue` (UB; rustdz surfaced it as `Error::InvalidHuffmanTable`).
- **Lazy/Lazy2 strategies** avoid this because they call `ZSTD_fseBitCost(prevCTable, count, max)` and treat errors as "repeat not viable", falling back to basic/compressed.
- **rustdz**: fixed locally (9.1.3-era sequence code path in `src/compress/sequences/mod.rs`): the Greedy branch now returns `set_repeat` only when the current block's codes fit the repeated table (`max <= prev_ctable.max_symbol_value`), otherwise it falls through to basic/compressed; `build_table`'s Repeat arm additionally falls back to a fresh Basic table instead of cloning an unchecked table. Single-block output is unchanged; all golden fixtures stay green.
- **Not reported**: the C reference issue draft is preserved in the Phase 9 wrap-up (see `docs/9-parity.md`) but was not filed externally (owner decision pending).

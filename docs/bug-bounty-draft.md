# Meta Bug Bounty draft — unchecked Greedy-strategy table repeat (internal draft, NOT for public use)

Status: **draft for the Meta Bug Bounty submission** (https://www.facebook.com/whitehat).
Do NOT publish publicly — zstd's SECURITY.md forbids GitHub issues for security issues.
Do NOT file an issue anywhere else.

## Summary

In the zstd C reference implementation (libzstd), the greedy/dfast branch of
`ZSTD_selectEncodingType` can select `set_repeat` (reuse the previous block's
encoding table) without verifying that the reused table can encode the current
block's symbols. The reused table is memcpy'd verbatim and later used by
`FSE_encodeSymbol`, which indexes a symbol table with no bounds check. When the
current block contains a code higher than the reused table's `maxSymbolValue`,
this is an out-of-range read (undefined behavior).

This is latent: no crash was observed with a correctly sized reproducer (Greedy
strategy, window log 16, level 3, 160 KiB text input) — the C library encodes
cleanly in that case. rustdz hit the exact same code path and surfaced it as an
`InvalidHuffmanTable` error (fixed at `ed77661`).

## Exact conditions to reach the branch

The bug lives in `ZSTD_selectEncodingType` (`lib/compress/zstd_compress_sequences.c`),
branch `if (strategy < ZSTD_lazy)` (i.e. strategies `ZSTD_fast=1`, `ZSTD_dfast=2`,
`ZSTD_greedy=3`), reached from `ZSTD_buildBlockEntropyStats_sequences` in
`lib/compress/zstd_compress.c` (the LL/Off/ML tables, called three times).

All conditions must hold:

1. **Strategy < ZSTD_lazy** (fast/dfast/greedy). The Lazy/Lazy2 branch (else branch)
   is guarded by `ZSTD_fseBitCost(prevCTable, count, max)` and correctly treats a
   table that cannot encode `max` as "not viable"; the Greedy branch has no equivalent.
2. **Multi-block frame** — the previous block selected `set_repeat`, so
   `*repeatMode == FSE_repeat_valid` when the current block builds its entropy
   tables (`nextEntropy->litlength_repeatMode = prevEntropy->litlength_repeatMode`
   at zstd_compress.c:2758/2791/2821). Initial state (reset) is `FSE_repeat_none`
   (zstd_compress.c:1973–1976), so a valid repeatMode can only arise from an earlier
   block in the same frame that used `set_repeat`.
3. **nbSeq < 1000** (`staticFse_nbSeq_max`) — the greedy branch's repeat condition
   `(*repeatMode == FSE_repeat_valid) && (nbSeq < staticFse_nbSeq_max)`
   (zstd_compress_sequences.c:188–191).
4. **`isDefaultAllowed`** must hold — always true for the LL and ML tables; for the
   Off/OF table only when `max <= DefaultMaxOff`
   (zstd_compress.c:2780: `(max <= DefaultMaxOff) ? ZSTD_defaultAllowed : ZSTD_defaultDisallowed`).
5. **`mostFrequent != nbSeq`** — otherwise the branch returns `set_rle` before reaching
   the repeat condition (zstd_compress_sequences.c:168–175).
6. **The current block's highest code exceeds the previous table's
   `maxSymbolValue`** — i.e. `HIST_countFast_wksp(...)` yields a `max` greater than
   the repeated table's supported symbol range. The greedy branch never compares
   `max` against the repeated table (`ZSTD_getFSEMaxSymbolValue(prevCTable)`),
   so it selects `set_repeat` anyway.
7. Downstream: `ZSTD_buildCTable` (`set_repeat` case, zstd_compress_sequences.c:262–266)
   memcpy's the previous table verbatim (`ZSTD_memcpy(nextCTable, prevCTable, prevCTableSize)`)
   without validating fit; then `FSE_encodeSymbol`
   (`lib/common/fse.h:454`, `FSE_symbolCompressionTransform symbolTT[statePtr->symbolTT + symbol]`)
   indexes `symbolTT[symbol]` for symbols up to `max` — out of range when
   `max > maxSymbolValue` of the repeated table. `ZSTD_fseBitCost` (line 105–135)
   does the same bounds check for the Lazy path and returns `ERROR(GENERIC)`, which
   is why Lazy/Lazy2 are safe.

Worst observed shape: LL code 40 in a later block vs a previous LL table whose
`maxSymbolValue` was 20 (rustdz's multi-block Greedy row case). The current block
raises its highest code in a subsequent block; the repeated table does not change.

## Why no crash was observed with the 160 KiB reproducer

The real libzstd encodes the reproducer cleanly because the reachable sequence sets
in that input do not leave the `max` out of bounds (or a fallback is selected). The
hazard is the unchecked branch itself, not a reachable crash in that input.

## Suggested fix (C reference)

Mirror the Lazy path in the Greedy branch: return `set_repeat` only when
`*repeatMode == FSE_repeat_valid && ZSTD_getFSEMaxSymbolValue(prevCTable) >= max && nbSeq < staticFse_nbSeq_max`,
otherwise fall through to `set_basic`/`set_compressed` (the fall-through is already
  in place: `*repeatMode = FSE_repeat_check; return set_compressed;`), and ensure the
  `set_repeat` case in `ZSTD_buildCTable` cannot be reached with an unchecked table
  (defensive: clamp or error out).

## rustdz-side mitigation (reference for the fix)

Fixed locally (`ed77661`, `src/compress/sequences/mod.rs`): the Greedy branch
returns `set_repeat` only when the current block's codes fit the repeated table
(`max <= prev_ctable.max_symbol_value`); otherwise it falls through, and
`build_table`'s Repeat arm falls back to a fresh Basic table instead of cloning an
unchecked table. Regression test: `tests/greedy_row_multiblock_bug.rs`.
Single-block output is unchanged; all golden fixtures stay green.

## Reproducer / verification context

- C reference tree: `zstd-rs/zstd-safe/zstd-sys/zstd` (gitignored, read-only).
- Instrumented debug build under `target/` (ASan/UBSan) with a correctly sized
  reproducer: `srcSize == allocation`, strategy Greedy + windowLog 16 + level 3,
  160 KiB text data — encodes cleanly (`encoded 2641 bytes (success)`), exit 0.
- rustdz reproduction: multi-block Greedy row encode previously reported
  `Error::InvalidHuffmanTable`; the fix in `ed77661` makes it pass.

# Meta Bug Bounty draft — unchecked Greedy-strategy table repeat (internal draft, NOT for public use)

Status: **internal draft** (Meta Bug Bounty route: https://www.facebook.com/whitehat).
Do NOT publish publicly — zstd's SECURITY.md forbids GitHub issues for security issues.
Do NOT file an issue anywhere else.

**Correction (2026-12-25, after full trace)**: the purelibzstd unchecked greedy-repeat branch is NOT reliably triggerable to produce an out-of-range read. The only source of `FSE_repeat_valid` is the dictionary init (`ZSTD_dictNCountRepeat`, zstd_compress.c:5022/5026/5029); in normal frames `repeatMode` starts at `FSE_repeat_none` (zstd_compress.c:1974-1976) and is never promoted to Valid (the lazy branch keeps it as passed; only offcode is demoted `Valid -> Check` after each block — zstd_compress.c:4136). The dictionary path is also safe: `ZSTD_dictNCountRepeat` returns Valid only when the dictionary table covers the full symbol range and all normalized counts are non-zero, and the table is built with `maxSymbolValue == MaxLL/MaxML` (zstd_compress.c:5079/5082/5094) — so `max <= maxSymbolValue` by construction. No crash was observed: a correctly sized ASan/UBSan reproducer (Greedy + windowLog 16 + level 3, 160 KiB text, multi-block) encodes cleanly, exit 0.

The practical failure mode (rustdz multi-block Greedy row encode) is caused by a rustdz port divergence, not by a libzstd defect: rustdz's `FseEntropy::confirm_after_block` promotes litlength/matchlength repeatMode `Check -> Valid` after a compressed block (`src/compress/sequences/mod.rs:717-725`), which the C reference never does (see `docs/rfc-amendments.md`). That turned the unchecked greedy branch into a live bug for rustdz; `ed77661` fixed it with a fit-check + Basic-table fallback.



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

The unchecked branch is unreachable in the normal (non-dictionary) flow — `repeatMode`
starts at `FSE_repeat_none` and never becomes Valid there (the lazy branch does not
promote it; only dictionaries initialize Valid, and those tables are full-range). The
branch is therefore a latent code hazard, not a demonstrated exploit in libzstd.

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

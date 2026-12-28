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

- **Error model**: `Error::NotYetImplemented` is a new public error variant. It replaced `InvalidArgument("parameter not implemented")` for unimplemented parameter/feature arms; non-implemented variants return `NotYetImplemented` (out-of-range/invalid values return `InvalidArgument`). The `Unsupported` variant was removed entirely. Experimental exposure (e.g. `EncoderDictionary::try_new`, `DecoderDictionary::try_new`, experimental variants) is never gated behind a feature; it is documented in rustdoc instead and does not produce an error.
- **Dictionary panic versions removed**: `EncoderDictionary::copy`/`new` and `DecoderDictionary::copy`/`new` were deliberately removed from rustdz; only the `Result`-returning `try_copy`/`try_new` remain (`src/dict/mod.rs:216, 297, 240, 320`). The zstd-rs panic versions are not ported. This is a known divergence; feature-parity by meaning is unaffected (the `try_*` constructors provide the same construction and error path).
- **NbWorkers removed**: `NbWorkers` is gone from `CParameter` (public API change). `multithread()` remains the single MT toggle; MT state is set through the `multithread(Option<u32>)` method, not a parameter.
- **JobSize / OverlapSizeLog — MT-only**: these parameters are accepted and clamped but silently ignored in the single-thread path (no error). Bounds mirror the C reference: `JobSize` is clamped to 512 KiB..256 MB on 64-bit (1 GB on 32-bit) / `OverlapSizeLog` to 0..9; `0` means "use the default".
- **Row-scaffold limitation**: resolved in 9.2 (per-job persistent tag tables and hash cache for greedy/lazy/lazy2 row paths). No future divergence.

## Greedy-strategy unchecked table-repeat branch (C reference) — analyzed, NOT exploitable

The C reference's Greedy branch of `ZSTD_selectEncodingType` (`lib/compress/zstd_compress_sequences.c:188-191`) selects `set_repeat` whenever `*repeatMode == FSE_repeat_valid && nbSeq < 1000`, without checking that the repeated CTable can encode the current block's symbols. Traced fully in December 2026:

- In the normal (non-dictionary) multi-block flow, `FSE repeatMode` starts at `FSE_repeat_none` (`ZSTD_reset_compressedBlockState`, zstd_compress.c:1974-1976) and is never promoted to `FSE_repeat_valid` — the Lazy branch keeps whatever repeatMode was passed in (initialize to none, promote to check on set_compressed), and the only repeatMode-writing path that sets `FSE_repeat_valid` is the dictionary init (`ZSTD_dictNCountRepeat`, zstd_compress.c:5022/5026/5029). So the unchecked greedy branch can never fire in a plain multi-block frame.
- In the dictionary case the branch does fire, but a valid repeatMode there requires the dictionary table to span the full symbol range (MaxLL=35 / MaxML=52, and OF full range up to the small `offcodeMax`), and the table is built with `maxSymbolValue == MaxLL/MaxML` (zstd_compress.c:5079/5082/5094); `HIST_countFast_wksp` caps `max` at the same range — so `max <= maxSymbolValue` by construction.
- No crash was observed: a correctly sized ASan/UBSan reproducer (Greedy, windowLog 16, level 3, 160 KiB text, multi-block) encodes cleanly under ASan, exit 0.
- **Lazy/Lazy2** avoid the hazard because they call `ZSTD_fseBitCost(prevCTable, count, max)` and treat errors as "repeat not viable".
- The practical significance of the unchecked branch is that it is rustdz-reachable if `FSE repeatMode` can be Valid with an undersized table — which is exactly what rustdz's own port divergence did (see next section).

## rustdz port divergence (2026-12-25): Check->Valid promotion in confirm_after_block

- **rustdz** (`src/compress/sequences/mod.rs`, `FseEntropy::confirm_after_block`) promotes litlength/matchlength repeatMode `Check -> Valid` after a compressed block. The C reference never does this: it leaves LL/ML repeatMode at `FSE_repeat_check`/`FSE_repeat_none` across blocks (see zstd_compress.c:4136-4137 — only **offcode** is demoted `Valid -> Check`).
- **Effect**: after the first block, rustdz sees `repeat_mode == Valid` for LL/ML, which makes the Greedy branch's `(*repeat_mode == Valid) && nb_seq < 1000` check pass with a table whose `max_symbol_value` can be smaller than the current block's highest code. The unchecked `set_repeat` then clones the table and `FSE_encodeSymbol` indexes out of range — the multi-block Greedy row encode failure.
- **rustdz fix (`ed77661`)**: the Greedy branch now requires `max <= prev_ctable.max_symbol_value` before returning Repeat; `build_table`'s Repeat arm additionally falls back to a fresh Basic table. The unchecked-repeat hazard is now closed for rustdz. All golden fixtures remain green.
- **Open question (not decided)**: whether to also remove the spurious Check->Valid promotion (make rustdz faithful to the C reference) or keep it as an intentional rustdz optimization. Removing it would change golden fixtures; left to the owner.
- **C reference**: not reported externally (zstd SECURITY.md forbids public issues).

## MT pool LIFO: second-frame byte-exact at `nbWorkers > 1` is unachievable by definition

This is not an RFC 8878 divergence: it is a C-reference nondeterminism that
rustdz deliberately does not reproduce.

- **First frame on a fresh pool is deterministic.** `ZSTDMT_createCCtxPool`
  (`zstdmt_compress.c:380-402`) creates a pool capped at `totalCCtx =
  nbWorkers`, initially holding one fresh `CCtx` (`availCCtx = 1`).
  `ZSTDMT_getCCtx` (`:435-447`) returns a pooled `CCtx` or creates a new
  fresh one when the pool is empty. Every `CCtx` is zeroed at creation
  (`ZSTD_initCCtx`, `zstd_compress.c:111`), so each first-frame job
  advances its salt from `(hashSalt, hashSaltEntropy) = (0, 0)` to
  `FIRST_HASH_SALT` (`advance_hash_salt(0, 0)`), regardless of which job
  grabs which `CCtx`. Assignment is irrelevant on the first frame.
- **Non-determinism arises only on a reused `CCtx`.** `ZSTDMT_releaseCCtx`
  (`:450-464`) appends the finished `CCtx` at `cctxs[availCCtx++]`
  (capped at `totalCCtx`; overflow frees it), and `ZSTDMT_getCCtx`
  pops `cctxs[availCCtx--]` — the *last released* `CCtx` first, i.e.
  LIFO by job completion order. The next job's `compressBegin`
  (`zstdmt_compress.c:727, 740`) calls `ZSTD_reset_matchState` →
  `ZSTD_advanceHashSalt` (`zstd_compress.c:2029-2031, 2087-2089`),
  inheriting that `CCtx`'s previous `hashSalt` and accumulated
  `hashSaltEntropy`. `hashSaltEntropy` is never cleared anywhere in the
  C reference: it only accumulates in `ZSTD_RowFindBestMatch`
  (`zstd_lazy.c:1259`) and is consumed by the next advance. So on a
  reused pool, which job inherits which predecessor's salt depends on
  thread completion order — a race, not a function of the input.
- **Only row strategies are affected.** The salt advance runs only
  inside `if (ZSTD_rowMatchFinderUsed(...))` (`zstd_compress.c:2082`),
  which is true only for `ZSTD_greedy` / `ZSTD_lazy` / `ZSTD_lazy2`
  (`ZSTD_rowMatchFinderSupported`, `:238-245`). Non-row strategies do
  not use `hashSalt`/`hashSaltEntropy` at all.
- **rustdz**: deterministic job-index assignment (`MtSaltPool`,
  `src/compress/mt/encode.rs`): each job index keeps its own
  `(hashSalt, hashSaltEntropy)` entry across frames, starting from
  `(0, 0)` for a never-seen job. This reproduces the first frame
  exactly and the salt *progression* on reuse, but not the C pool's
  completion-order assignment.
- **Byte-exact is guaranteed only for `nbWorkers = 1`.** A single-CCtx
  pool has no assignment choice, so the second frame is deterministic
  in both implementations. Golden: `tests/data/audit/stream-mt-second-l5-w17-greedy-t1.zst`
  (sha256 `7a340859df740af57e2be84c7f3b49122888d6041a5bf61a27ef290dc19b1b4a`,
  generator `tests/data/scripts/generate-13-2.2.sh`, test
  `stream_mt_second_frame_nb_workers_1_byte_exact` in
  `tests/golden_13_2_2.rs`).
- **Byte-exact at `nbWorkers > 1` is unachievable by definition in
  C, not a rustdz bug.** Two runs of the same C input with
  `nbWorkers > 1` can legitimately produce different second frames
  (different LIFO inheritance), so there is no single golden to match.
  Rust's job-index model is the documented divergence (13.2.3).

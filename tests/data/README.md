# Test fixtures

Pre-compressed zstd frames produced by the zstd CLI, used by `tests/external_fixtures.rs`.

## How they were created

Regenerate with:

```sh
./scripts/generate.sh
```

Requirements: git, zstd, python3, sha256sum. The script is deterministic:
same commit + same zstd version + same level => same bytes.

- `.rs` fixtures (`lib.rs`, `error.rs`, `decompress.rs`, `format.rs`) are taken
  from commit `be8a9c5a7d8458b0f287dfdfdfedce938d3a30d7` via `git show`.
- `binary.bin` (4 MiB) and `large.bin` (16 MiB) are generated with a fixed
  splitmix64 PRNG (seed `0x5EED`): a 4 KiB random block repeated with a
  per-block counter, so the data is binary-like but compresses well.
- All fixtures are compressed with `zstd -19 -q --single-thread`.

`manifest.txt` records, per `.zst` file, the sha256 of the original content and
of the `.zst` file itself.

## Byte-exact parity fixtures (`parity/`)

Golden `.zst` frames produced by the C reference implementation
(`zstd-rs/zstd-safe/zstd-sys/zstd`, single-threaded, `ZSTD_c_nbWorkers=0`),
used by byte-exact parity tests (3.1.10). Generation is deterministic:
same C source + same compiler/flags => byte-identical frames.

Requirements: git, gcc, python3. `zstd-rs/` is gitignored (not tracked);
the script copies it into `target/ref-build/` (also gitignored).

Reproduce / regenerate:

```sh
./scripts/generate-goldens.sh
```

The script copies the C source into `target/ref-build/`, amalgamates
`zstd-in.c` via `build/single_file_libs/combine.py`, compiles a generator
with `gcc -O2`, and writes frames into `tests/data/parity/`.

Matrix (per docs/3.1.7-parity-fixtures.md):

- Levels 0/1/10/22 (default 3) at `W17` (128 KB); multi-block input at `L3`
  with `W13`/`W14`/`W17`/`W23`; `L3 × W23` on ~1 MiB large input; `L3 × W17` on
  empty and single-block input; text payload at `L0/L1/L10/L22`; `L3` (default
  window log) on ~2 MiB text input.

Input generation (all deterministic, seeded splitmix64, seed `0x5EED`):

- **empty**: zero bytes.
- **text payload** (8192 B): repeating sentence with a monotonic counter.
- **single block** (100 KiB) and **multi-block** (300 KiB): 4 KiB seeded-PRNG
  block repeated, with a per-block counter in the last 4 bytes of each block.
- **large** (1 MiB): same repeated-block scheme as multi-block.

Files are self-contained frames (magic + payload); the compressed output
of ~1 MiB pseudo-random-counter data is far below 1 MiB.

## DUBT all-matches finder fixture (`btopt/`)

Per-position dump of the C reference `ZSTD_selectBtGetAllMatches` /
`ZSTD_btGetAllMatches_noDict_5` output for the W17 level-3 block
(`srcSize = 131072`, window_log=17, chain_log=15, hash_log=16,
search_log=2, min_match=5, strategy=btopt). Produced by an instrumented C
probe (`target/btopt-probe/`, not tracked; the C tree is copied into
`target/` and never modified in-place). Replay: a finder driven through the
same position order reproduces `nb`, each `match off=… len=…` and the
`nextToUpdate` value line-by-line.

Fixture format:

- Header lines (`#`-prefixed comments, then `block_bytes=`, `window_log=`,
  `chain_log=`, `hash_log=`, `search_log=`, `min_match=`, `strategy=`,
  `window_start_index=`).
- Per position block: `pos=`, `ll0=`, `rep=a,b,c`, `len=` (lengthToBeat),
  `limit=` (bytes remaining in block), `nb=`, `match off=… len=…` (`nb`
  times), `nextToUpdate_before=`, `nextToUpdate_after=` (data-relative).
- Expected RNG seed/block data is the shared `fill_deterministic` (splitmix64,
  seed `0x5EED`) pattern from `src/compress/parity_fixtures.rs`.

## 2 MiB text golden (`parity/text-l3-2mb.zst`)

Golden `.zst` produced by the C reference implementation (default window log,
`ZSTD_c_nbWorkers=0`, level 3) for a 2 MiB compressible-text input using the same
`text_data` recipe as `tests/bulk_roundtrip.rs` (repeating line `line {counter:06}:
the quick brown fox jumps over the lazy dog\n`, truncated to 2 MiB).

- Input: regenerated deterministically in the test (`text_data(2 MiB)`), not stored.
- Golden: `tests/data/parity/text-l3-2mb.zst` (27,955 bytes, sha256
  `2dee036e91ec6098b91b7eba96cf8265c71b058ff7f7f991a8b0f19e79b1f58d`).
- Test: `tests/golden_large_text.rs` (`golden_text_l3_2mb_byte_exact` and
  `golden_text_l3_2mb_roundtrips`). Both pass: byte-exact parity + roundtrip
  (L3 HUF-repeat fix, PR 3.4 P1.5a.4 / task 3.4.7.4.3); neither test is `#[ignore]`d.
- Regenerate: `./scripts/generate-goldens.sh` (rewrites all parity fixtures; deterministic).

## L2 final-rep bookkeeping fixture (`parity/text-l3-2mb.zst`)

Re-used by the L2 task (3.4.7.2): the 2 MiB compressible-text input at level 3
(DFast) exercises exactly the rep[2]/final-rep bookkeeping path — a multi-block
frame containing raw-fallback blocks whose matcher history must NOT leak into
the next block. The fixture is produced by the C reference implementation
(`./scripts/generate-goldens.sh`; see the 2 MiB text golden section above).

- Test: `tests/golden_l2_final_rep.rs` (`golden_l2_2mb_text_roundtrips_via_bulk`,
  `golden_l2_2mb_text_roundtrips_via_stream`,
  `golden_l2_2mb_text_upper_bound_decodes`).
- Roundtrip only, not byte-exact: rustdz does not byte-match the C-reference
  frame (known issue L3, out of scope for 3.4.7.2).
- Regenerate: `./scripts/generate-goldens.sh` (rewrites all parity fixtures; deterministic).

## Stream empty-buffer golden (`parity/empty-l3-w17.zst`)

Byte-exact golden for the stream empty-buffer fix (Phase 3.4 subtask 3.4 P2.5,
commit 18f6261): the C-reference empty frame (empty input, level 3, window log 17),
9 bytes, sha256 `6fb8543883dafcc2ed0934866b8b3f775231f5b0933add08bf502e9e84944cbd`.

- Test: `tests/golden_empty_stream.rs` (`golden_empty_stream_frame_byte_exact`,
  `golden_empty_stream_frame_decodes_via_stream`, `golden_empty_stream_frame_decodes_via_bulk`).
  The byte-exact test asserts byte-for-byte equality of the stream encoder's
  frame on an empty input (level 3, window_log 17) with this fixture, plus
  stream/bulk decoding to empty output.
- Regenerate: `./scripts/generate-goldens.sh` (rewrites all parity fixtures; deterministic).

## L1 saved-offset fallback fixture (`parity/multi-block-l3-w13.zst`)

Golden `.zst` produced by the C reference implementation
(`zstd-rs/zstd-safe/zstd-sys/zstd`, single-threaded, `ZSTD_c_nbWorkers=0`)
for a small-window multi-block input on which cross-block repcodes clamp
against the next block's maxRep — the L1 saved-offset fallback/rotation
path (task 3.4.7.1).

- Input: 300 KiB deterministic (`fill_deterministic`, block 4096, splitmix64 seed `0x5EED`), level 3, `window_log` 13.
- Frame: `tests/data/parity/multi-block-l3-w13.zst` (4860 bytes).
- Regenerate: `./scripts/generate-goldens.sh` (regenerates the W13 fixture by the same recipe).
  Deterministic: same C source + same compiler/flags => byte-identical frame.
- Test: `tests/golden_l1_saved_offset.rs` (roundtrip + upper-bound decode via public API) and `src/compress/parity_fixtures.rs` (`l1_saved_offset_fixture_byte_exact`, lib unit test: byte-exact re-encode).
- Note: the L1 scenario is latent — this fixture verifies no byte-exact regression, not a crash-free probe of the fallback path (that is covered by the unit tests).

## MT parity fixtures (`mt/`)

Golden `.zst` frames produced by the C reference implementation
(`zstd-rs/zstd-safe/zstd-sys/zstd`, built with `-DZSTD_MULTITHREAD`,
single worker `ZSTD_c_nbWorkers=1` — byte-exact against nbWorkers=4),
used by byte-exact multi-frame MT parity tests (Phase 6.8). Generation
is deterministic: same C source + same compiler/flags => byte-identical frames.

Requirements: git, gcc, python3. `zstd-rs/` is gitignored (not tracked);
the script copies it into `target/ref-build-mt/` (also gitignored).

Reproduce / regenerate:

```sh
./scripts/generate-mt.sh
```

The script copies the C source into `target/ref-build-mt/`, amalgamates
`zstd-in.c` via `build/single_file_libs/combine.py`, compiles a generator
with `gcc -O2 -DZSTD_MULTITHREAD -pthread`, verifies that
`ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, nb_workers)` does not return
an error (aborts loudly if ZSTDMT is not compiled in), and writes frames
into `tests/data/mt/`.

Matrix (per docs/6.8.1-generate-mt-fixtures.md):

- `mt-empty-l3-w17-t1.zst` — empty input, level=3, windowLog=17, nbWorkers=1
- `mt-small-l3-w17-t1.zst` — 100 KiB (< 1 jobSize), level=3, windowLog=17, nbWorkers=1
- `mt-single-job-l3-w17-t1.zst` — 512 KiB (1 jobSize at W17), level=3, windowLog=17, nbWorkers=1
- `mt-multi-job-l3-w17-t1.zst` — 1.5 MiB, level=3, windowLog=17 (3 jobSize by 512 KiB), nbWorkers=1
- `mt-text-l3-2mb-t1.zst` — 2 MiB (fill_text2), level=3, default windowLog, nbWorkers=1
- `mt-multi-job-l1-w17-t1.zst` — 1.5 MiB, level=1, windowLog=17, nbWorkers=1
- `mt-multi-job-l19-w17-t1.zst` — 1.5 MiB, level=19, windowLog=17, nbWorkers=1

Input generation (all deterministic, seeded splitmix64, seed `0x5EED`):

- **empty**: zero bytes.
- **text payload** (2 MiB): `fill_text2` — repeating line
  `line {counter:06}: the quick brown fox jumps over the lazy dog\n`, truncated.
- **deterministic** (100 KiB / 512 KiB / 1.5 MiB): 4 KiB seeded-PRNG block
  repeated, with a per-block counter in the last 4 bytes of each block.

Byte-exactness check: the script also generates `mt-multi-job-l3-w17` with
nbWorkers=4 into `target/mt-t4/` and `cmp -s`-compares it against the
nbWorkers=1 fixture; a mismatch aborts the script.

Files are self-contained frames (magic + payload); every fixture is < 1 MB
(all are far below, since pseudo-random-counter data compresses well).

## Byte-exact row fixtures (`row/`)

Golden `.zst` frames produced by the C reference implementation, targeting the
row-based matchfinder path (window log 17, level 3, explicit strategies).
Used by `tests/golden_row_fixtures.rs`. Generation is deterministic:
same C source + same compiler/flags => byte-identical frames.

Requirements: git, gcc, python3.

Reproduce / regenerate (row fixtures only, parity fixtures untouched):

```sh
tests/data/scripts/generate-goldens.sh
```

(Pass an explicit parity outdir as the first positional arg to also
regenerate the committed parity fixtures — do not do this casually; the
committed parity fixtures are not byte-identical under the current script.)

Matrix: `row-greedy-w17.zst`, `row-lazy-w17.zst`, `row-lazy2-w17.zst` —
window log 17, level 3, strategies Greedy/Lazy/Lazy2 (C `ZSTD_greedy/lazy/lazy2`,
values 3/4/5). Input is the multi-block deterministic 300 KiB payload
(75 blocks of 4096 B, splitmix64 seed `0x5EED` fresh per fixture, matching
the in-test regeneration in `tests/golden_row_fixtures.rs`).

Status: byte-exact green — `row_fixtures_byte_exact` verifies rustdz
frames byte-identical to these fixtures (Greedy/Lazy/Lazy2, W17, L3, multi-block).
Do not regenerate these fixtures from rustdz output to force green tests.

Split-path fixture: `split-btopt-w17.zst` — window log 17, level 3,
strategy BtOpt (C `ZSTD_btopt`, value 7), input is the text2 payload
(2 MiB, `fill_text2`, matching the in-test regeneration in
`tests/golden_split_fixtures.rs`). BtOpt + W17 enables the splitter, and
the input produces enough sequences to split (verified by
`split_path_triggers_on_btopt_w17_deterministic_input`).
Status: byte-exact green — `split_fixture_byte_exact` verifies rustdz
frames byte-identical to this fixture.

## 11.3.6c golden audit fixtures (`audit/`)

Golden `.zst` frames produced by the C reference implementation
(`zstd-rs/zstd-safe/zstd-sys/zstd`, single-threaded), used by
`tests/golden_11_3_6c.rs` for the 11.3 byte-exact audit.
Generation is deterministic: same C source + same compiler/flags
=> byte-identical frames.

Reproduce:

```sh
./scripts/generate-11.3.6c.sh
```

Matrix: `lazy-skipping-{lazy,lazy2}-w17.zst` (crafted 4000-byte
lazy-skipping input, L3/W17); `split-rle-w13.zst` (8192 repeat +
1000 `A`, second block RLE) and `split-raw-w13.zst` (8192 repeat +
1000 incompressible, second block raw); `double-fast-{rle,raw}-w10.zst`
(1024-byte blocks, marginal middle block); `superblock-target1024-w17.zst`
(100000 deterministic bytes, `TargetCBlockSize=1024`);
`dict-ldm-btopt-w27.zst` (4096-byte dict, 300 KiB deterministic input,
L17/BtOpt/W27, LDM forced — round-trip only: rustdz does not
byte-match the C golden there, see `docs/11.3-strategies-split.md`
11.3.6c / 11.3.7).

## 13.1.2 superblock `write_entropy` edge fixture (`audit/`)

`superblock-write-entropy-seqhead4-l3.zst` (16 bytes of `b'A'`, L3,
`TargetCBlockSize=1024`): single sequence, Basic LL/OF/ML tables,
3-byte bitstream, so `op - seqHead == 4` at the guard boundary.
Used by `tests/golden_13_1_2.rs`. Reproduce:

```sh
./scripts/generate-13-1.2.sh
```

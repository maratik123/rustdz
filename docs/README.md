# rustdz — docs index

- `plan.md` — goals, structure, status.
- `conventions.md` — lints, product-code rules, verification.
- `6-async-parallel.md` — Phase 6: Cargo features, Sans-I/O + cancellation, BlockExecutor, ring buffer, async обёртки. Подпункты: `6.1-cargo-features.md`, `6.2-sans-io-cancellation.md`, `6.3-block-executor.md`, `6.3.1-rayon-executor.md`, `6.4-job-slot-ring-buffer.md`, `6.5-async-wrappers.md`, `6.6-sync-parallel-wrappers.md`, `6.7-verification.md`, `6.8-mt-parity.md` (+ `6.8.1`–`6.8.5`, 6.8.3 разделён на `6.8.3a`/`6.8.3b.1`/`6.8.3b.2a`/`6.8.3b.2b`/`6.8.3b.2c`/`6.8.3b.2d`).
- `roadmap.md` — phased plan (Phase 1–7).
- `7-tests-and-dod.md` — Phase 7: tests and DoD (inventory 7.1.1/7.1.2, datagen 7.2, ports 7.3–7.6, final audit 7.7).
- `8-refactoring.md` — Phase 8: refactoring and cleanup (8.1 local code refactoring incl. correctness fixes; 8.2 large-file split; 8.3 zero-allocation/workspace architecture; 8.N reserved for later refactoring/optimizations).
- `10-split-path-parity.md` — Phase 10: split-path residual gaps (cross-block row state, partition dRep, entropy confirm on split path); done — real splitBlock golden fixture + unit tests done (see `docs/10-split-path-parity.md`:3).
- `9-parity.md` — Phase 9: parameter parity and residual gaps (9.1 parameter parity — 9.1.1 NotYetImplemented, 9.1.2 bounds audit, 9.1.3 CParams wire, 9.1.4 NbWorkers removal, 9.1.5 LDM wire, 9.1.6 MT-параметры, 9.1.7 golden verify; 9.2 row-scaffold persistence — 9.2.1 impl, 9.2.2 golden check; 9.3 divergences + stale scaffold comments — 9.3.1).
- `8.4-cpu-hotpath-optimization.md` — Phase 8.4: CPU hot-path optimization (histogram unification, huffman decoding, match finders, entropy coding; 8.4.1–8.4.5).
- `8.5-const-generic-slices.md` — Phase 8.5: const-generic slice-методы (`as_chunks`, `as_rchunks`, `first_chunk`, `last_chunk`).
- `8.6-algorithmic-hotpath-optimization.md` — Phase 8.6: algorithmic hot-path optimization (huffman decode 4X2, double_fast hot paths, overlap-copy; 8.6.1–8.6.5).
- `8.3-zero-allocation.md` — Phase 8.3: zero-allocation / workspace architecture (8.3.1 workspace frames, 8.3.2 stack optimizations < 16 KiB, 8.3.3 EntropyScratch/SequenceScratch, 8.3.4 MatchFinderScratch/BlockScratch, 8.3.5 decompress on DecompressWorkspace, 8.3.6 MT pooling, 8.3.7 streaming/async_io 16 KiB futures, 8.3.8 public zero-allocation API + Criterion benchmarks).
- `8.2-split-large-files.md` — Phase 8.2: split the largest .rs files (tests extraction + logical submodule split).
- `rfc-amendments.md` — divergences from RFC 8878 (C implementation wins).
- `11-code-review.md` — Code-review findings (перепроверка субагентами, HEAD `50caf1f`): подтверждённые баги, неоднозначные/условные, опровергнутые ложные срабатывания, convention-only; статус: open.
- `12-refactoring-review.md` — Refactoring-review findings (субагенты по целям: расщепление, макросы, дублирование, структура модулей, dead code, `#[expect]`/`#[allow]`, идиоматичность, bound-check): статус: open.
- `13-gaps-closure-plan.md` — План закрытия оставшихся gaps (partition RLE, MT LIFO, `<= JOBSIZE_MIN`, convention-only, неоднозначные, A1–A8): статус: done (Пункт 0 и Этапы 0–7 done; batch 11.3 remains open — partition RLE short-run price argument, MT LIFO `nbWorkers > 1`, DoD upstream ported-or-N-A).
- `14-remaining-gaps-plan.md` — План оставшихся gaps: price-теорема Partition RLE + API-expansion upstream (incremental decompression → dictionary set → stable buffers → FSE writer/SeqStore → decodecorpus finalize → MT job abandon); статус: A.1–A.3 done (proof NOT obtained; batch 11.3 NOT closed); B.1.1–B.6.2 done INTERNAL ONLY (no public API anywhere). Deferred/open: public bufferless API (B.1.3), public `compressStream2` / `getParameter` / `estimate*` / `sizeof_*`, public `SeqStore` / `blockSplitter`, byte-parity finalize + `genRandomDict`, streaming-MT abandon + public cancel, bulk dict-entropy path, MT job `maxBlockSize` wiring. Plan / §B NOT closed for public parts. Deferred, не блокеры: `highbit32`, MT LIFO `nbWorkers > 1`, playTests multi-GB / `--memory=` / `--auto-threads`.
- `15-crate-split-plan.md` — Разделение на crate (Option B: core self-sufficient, thin compat/c-compat, CLI on core). Подпункты: `15.1-workspace-scaffolding.md`, `15.2-core-visibility.md`, `15.3-zstd-rs-compat.md`, `15.4-c-compat.md`, `15.5-cli.md`, `15.6-final-audit.md`; статус: done (Option B: core self-sufficient, thin compat/c-compat, CLI on core).
- `16-deferred-closure-plan.md` — Закрытие deferred решений владельца 2026-12-29 (bulk dict-entropy, MT `maxBlockSize`, CLI `--memory`/`--auto-threads`, bufferless re-export, `SeqStore` dst-capacity, `genRandomDict` byte-parity, streaming-MT + cancel, public `compressStream2`/`getParameter`/`estimate*`/`sizeof_*`, generator one-shot run). Подпункты: `16.6-genrandomdict.md`, `16.7-streaming-mt.md`; статус: done (16.1–16.9 done; C1–C4 closed by owner decision).

## Status

- Phase 1 (Foundation): done.
- Phase 2 (Decompression): done.
- Phase 3 (Compression): done.
- Phase 4 (Dictionary API): done.
- Public API notes (see `plan.md`): `decompress`/`format` are adopted public
  modules; `compress_bound` and `compression_level_range()` are implemented
  (Phase 3); RFC 9659's 8 MB HTTP window cap is NOT enforced by rustdz —
  enforcement is the responsibility of consumers of the library (Phase 5, see 5.7).

- Phase 5 (Feature parity with zstd-rs): done — 5.4 parity audit, 5.5 `windowLog` override + w14/w17 golden tests, 5.6 LDM port, 5.7 RFC 9659 8 MB window cap (consumer responsibility). See `docs/5-parity.md`.
- Phase 6 (Async, concurrency and cancellation): done — 6.1–6.7 done; 6.8 ZSTDMT single-frame MT-пайплайн done: golden matrix green, multithread(n) routing, 6.8.1–6.8.8 (incl. 6.8.6 Этапы 0–6, 6.8.7, 6.8.8 MT+LDM column/row strategies) — см. `docs/6.8-mt-parity.md`.
- Phase 7 (Tests and DoD): done — all zstd-rs tests and all Zstandard tests pass in rustdz (see `docs/7-tests-and-dod.md` and `docs/roadmap.md`). Note: the full Miri verification was not run per owner decision; slow tests are marked `#[cfg_attr(miri, ignore = ...)]`.
- Phase 10 (Split path parity): done — cross-block state + partition dRep + entropy confirm fixed and green; real splitBlock golden fixture (`split-btopt-w17.zst`) + unit tests done, incl. last-partition trailing-literals fix (see `docs/10-split-path-parity.md`).
- Phase 9 (Parameter parity): done — 9.1 parameter parity, 9.2 row-scaffold persistence, 9.3 divergences + stale scaffold comments (см. `docs/9-parity.md`).
- Phase 8 (Refactoring): 8.1 done (local code refactoring, see `docs/8-refactoring.md`); 8.2 — large-file split done (see `docs/8.2-split-large-files.md`); 8.3 — zero-allocation/workspace architecture (see `docs/8.3-zero-allocation.md`) — done (8.3.1–8.3.8); 8.4 — CPU hot-path optimization (see `docs/8.4-cpu-hotpath-optimization.md`) — done; 8.5 — const-generic slice-методы (see `docs/8.5-const-generic-slices.md`) — done. Phase 8.6 (algorithmic hot-path optimization) — 8.6.1 done; 8.6.2 done (double_fast backward-extension + ip1_native hoist); 8.6.3 done; 8.6.5 done (interleaved 4-stream decode_stream_4 + `[DecodeEntry; 2048]` table, ~−33% на 524288/65536); 8.6.4 done (adjust_c_params аудит совпадает с C libzstd; 4 unit-теста L3/L9 × 64/512 KiB, без изменения вывода), см. `docs/8.6-algorithmic-hotpath-optimization.md`.

## Workflow

- Read this index before starting work and pick a subtask; do not touch other phases.
- After completing a subtask: mark its `[x]` checkbox in the parent doc and set `Статус: done` in the subtask doc.
- When a top-level task is created, add it to this index (e.g. 6.3); subtasks (e.g. 6.3.1) are not added.
- Do not check a parent task's checkbox until all its subtasks are done; mark the top-level task done here only when the whole task/phase is closed.

## References

- [rfc8878.txt](rfc8878.txt) — RFC 8878, "Zstandard Compression and the 'application/zstd' Media Type" (IETF, February 2021).
- [rfc9659.txt](rfc9659.txt) — RFC 9659, "Window Sizing for Zstandard Content Encoding" (IETF, September 2024). Updates RFC 8878: for the HTTP "zstd" content coding, decoders MUST support a Window_Size up to and including 8 MB and encoders MUST NOT generate frames requiring a larger window.

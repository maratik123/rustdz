# Roadmap: rustdz

Phased plan for the pure-Rust zstd implementation. See `docs/plan.md` for goals and structure, `docs/conventions.md` for rules.

Workflow: after completing a phase, mark its `[x]` checkbox here; mark a phase done in `docs/README.md` only when the whole phase is closed.

Approach: top-down — API first (Phase 1), then decompression, compression, dictionary; tests are ported per phase, not deferred to the end.

## Phase 1: Foundation

- [x] `format` — magic, frame header, content size, checksum. ([1.1-format.md](1.1-format.md))
- [x] `error` — error type (`thiserror` enum; `std::io::Error` at the zstd-rs compatibility boundary). ([1.2-error.md](1.2-error.md))
- [x] `lib` — public API scaffold (compress/decompress, Compressor/Decompressor, dict API). ([1.3-lib.md](1.3-lib.md))
- [x] At least one ported test per phase (format-level; empty-frame round-trip moved to Phase 3). ([1.4-tests.md](1.4-tests.md))

DoD: frame header parsing/serialization works; at least one ported test passes.

## Phase 2: Decompression

([Phase 2](2-decompression.md))

- [x] `decompress` — FSE/Huffman decoding, literals and repeat blocks. ([2.1-decompress.md](2.1-decompress.md))
- [x] Port tests for decompression (valid frames decode; round-trip with known vectors deferred to Phase 3). ([2.2-tests.md](2.2-tests.md))
- [x] Fix deficiencies before Phase 3 ([2.3-fixes.md](2.3-fixes.md))
- [x] Code-review fixes from Phase 2 review ([2.4-code-review-fixes.md](2.4-code-review-fixes.md))

DoD: valid frames decode; round-trip with known vectors.

## Phase 3: Compression

([Phase 3](3-compression.md))

- [x] `compress core` — hash tables, match finding, entropy coding (Huffman/FSE/tANS) ([3.1-compress-core.md](3.1-compress-core.md)) — done (3.1.1–3.1.10; 10/10 byte-exact via internal core `encode_frame`, 10/10 decompress against golden fixtures, 10/10 via public `bulk::compress` (incl. multi-block w14/w17 via windowLog override, see 5.5))
- [x] `compress bulk API` — `compress`, `Compressor`, `compress_bound`, `compression_level_range()`, `DEFAULT_COMPRESSION_LEVEL` ([3.2-compress-bulk.md](3.2-compress-bulk.md))
- [x] `compress stream write side` — `Encoder`/`AutoFinishEncoder`/`AutoFlushDecoder`, перенос stub из read side ([3.3-compress-stream.md](3.3-compress-stream.md))
- [x] Port tests for compression (compress → decompress round-trip; empty-frame round-trip) ([3.4-tests.md](3.4-tests.md)). Round-trip tests deferred from 2.2 (compression not yet implemented).

DoD: compress → decompress round-trip.

## Phase 4: Dictionary API

- [x] `dict` — dictionary compression/decompression ([4-dictionary.md](4-dictionary.md))
  - [x] 4.1 — dict implementation ([4.1-dict-api.md](4.1-dict-api.md))
  - [x] 4.2 — integration with compress/decompress ([4.2-dict-integration.md](4.2-dict-integration.md))
  - [x] 4.3 — tests ([4.3-tests.md](4.3-tests.md))

DoD: compress/decompress with dictionary.

## Phase 5: Feature parity с zstd-rs

- [x] Bulk/stream WriteBuf-реализация ([5.1-bulk-stream-writebuf.md](5.1-bulk-stream-writebuf.md))
- [x] `set_parameter` generic ([5.2](5.2-set-parameter.md))
- [x] dict-типы: `as_cdict`/`as_ddict`/`from_cdict` ([5.3](5.3-dict-types.md))
- [x] Полный parity-аудит public API ([5.4](5.4-parity-audit.md))
- [x] `windowLog` override в bulk ([5.5](5.5-windowlog-override.md))
- [x] LDM port ([5.6](5.6-ldm-port.md))
- [x] RFC 9659 8 MB window cap — consumer responsibility ([5.7](5.7-rfc9659-window-cap.md))

DoD: все заглушки 1.3 реализованы (или осознанно отложены); public API rustdz совпадает с zstd-rs.

## Phase 6: Async, concurrency and cancellation

([Phase 6](6-async-parallel.md))

- [x] 6.1 — Cargo features + checks.sh matrix ([6.1-cargo-features.md](6.1-cargo-features.md))
- [x] 6.2 — Sans-I/O + CancelFlag cancellation ([6.2-sans-io-cancellation.md](6.2-sans-io-cancellation.md))
- [x] 6.3 — BlockExecutor + SequentialExecutor ([6.3-block-executor.md](6.3-block-executor.md))
- [x] 6.3.1 — RayonExecutor ([6.3.1-rayon-executor.md](6.3.1-rayon-executor.md))
- [x] 6.4 — JobSlot ring buffer + Drop cancellation ([6.4-job-slot-ring-buffer.md](6.4-job-slot-ring-buffer.md))
- [x] 6.5 — Async обёртки (futures-io, AsyncEncoder/AsyncDecoder) ([6.5-async-wrappers.md](6.5-async-wrappers.md))
- [x] 6.6 — Sync обёртки поверх той же очереди ([6.6-sync-parallel-wrappers.md](6.6-sync-parallel-wrappers.md))
- [x] 6.7 — Verification: matrix, no blocking in poll_*, leak/Drop tests ([6.7-verification.md](6.7-verification.md))
- [x] 6.8 — ZSTDMT single-frame MT-пайплайн ([6.8-mt-parity.md](6.8-mt-parity.md)) ([6.8.1-generate-mt-fixtures.md](6.8.1-generate-mt-fixtures.md), [6.8.2-probe-mt-internals.md](6.8.2-probe-mt-internals.md), [6.8.3a-single-job-mt.md](6.8.3a-single-job-mt.md), [6.8.3b-chunk-loop.md](6.8.3b-chunk-loop.md), [6.8.3b.2a.1-fast-window-index.md](6.8.3b.2a.1-fast-window-index.md), [6.8.3b.2a.2-fast-repcode.md](6.8.3b.2a.2-fast-repcode.md), [6.8.3b.2a.3-fast-integration.md](6.8.3b.2a.3-fast-integration.md), [6.8.3b.2b-prefix-seeding-dfast.md](6.8.3b.2b-prefix-seeding-dfast.md), [6.8.3b.2c-prefix-seeding-btultra2.md](6.8.3b.2c-prefix-seeding-btultra2.md), [6.8.3b.2d-cleanup.md](6.8.3b.2d-cleanup.md), [6.8.4-multithread-routing.md](6.8.4-multithread-routing.md), [6.8.5-golden-tests.md](6.8.5-golden-tests.md))
  - [x] 6.8.1 — generate-mt.sh + фикстуры tests/data/mt/ ([6.8.1-generate-mt-fixtures.md](6.8.1-generate-mt-fixtures.md))
  - [x] 6.8.2 — fprintf-проба C-референса в target/mt-probe/ ([6.8.2-probe-mt-internals.md](6.8.2-probe-mt-internals.md))
  - [x] 6.8.3a — Single-job MT baseline ([6.8.3a-single-job-mt.md](6.8.3a-single-job-mt.md))
  - [x] 6.8.3b.1 — Chunk-loop restructure ([6.8.3b-chunk-loop.md](6.8.3b-chunk-loop.md))
  - [x] 6.8.3b.2a.1 — Fast matcher: absolute window indexing + prefix buffer ([6.8.3b.2a.1-fast-window-index.md](6.8.3b.2a.1-fast-window-index.md))
  - [x] 6.8.3b.2a.2 — Fast matcher: repcode invalidation + window limits ([6.8.3b.2a.2-fast-repcode.md](6.8.3b.2a.2-fast-repcode.md))
  - [x] 6.8.3b.2a.3 — Fast integration + regression check ([6.8.3b.2a.3-fast-integration.md](6.8.3b.2a.3-fast-integration.md))
  - [x] 6.8.3b.2b — Prefix seeding DFast matcher ([6.8.3b.2b-prefix-seeding-dfast.md](6.8.3b.2b-prefix-seeding-dfast.md))
  - [x] 6.8.3b.2c — Prefix seeding BtUltra2 matcher ([6.8.3b.2c-prefix-seeding-btultra2.md](6.8.3b.2c-prefix-seeding-btultra2.md))
  - [x] 6.8.3b.2d — Cleanup + full verification ([6.8.3b.2d-cleanup.md](6.8.3b.2d-cleanup.md))
  - [x] 6.8.4 — multithread(n) routing ([6.8.4-multithread-routing.md](6.8.4-multithread-routing.md))
  - [x] 6.8.5 — Golden tests + matrix ([6.8.5-golden-tests.md](6.8.5-golden-tests.md))

DoD: async/parallel фичи работают аддитивно; sync и async обёртки поверх
одного ядра; никаких блокирующих вызовов в poll_*.

## Phase 7: Tests and DoD

([7-tests-and-dod.md](7-tests-and-dod.md))

- [x] 7.1 — Инвентаризация и аудит тестов zstd-rs и upstream Zstandard ([7.1-inventory-and-audit.md](7.1-inventory-and-audit.md))
  - [x] 7.1.1 — аудит zstd-rs API + сверка с текущим tests/ ([7.1.1-inventory-zstd-rs-api.md](7.1.1-inventory-zstd-rs-api.md))
  - [x] 7.1.2 — аудит upstream C zstd/tests/ ([7.1.2-inventory-upstream-c.md](7.1.2-inventory-upstream-c.md))
- [x] 7.2 — Детерминированный генератор корпусов tests/common/datagen.rs ([7.2-deterministic-datagen.md](7.2-deterministic-datagen.md))
- [x] 7.3 — Портирование всех недостающих тестов zstd-rs API: bulk, stream, dict ([7.3-port-zstd-rs-suite.md](7.3-port-zstd-rs-suite.md))
- [x] 7.4 — Портирование сценариев upstream Zstandard: fuzzer.c, zstreamtest.c, playTests.sh ([7.4-port-upstream-zstd-suite.md](7.4-port-upstream-zstd-suite.md))
- [ ] 7.5 — Портирование негативных и adversarial тестов (decodecorpus, bit-flip, truncation, OOM-защита) ([7.5-corrupted-and-adversarial-inputs.md](7.5-corrupted-and-adversarial-inputs.md))
- [ ] 7.6 — Стресс-тесты конкурентности, async и Drop-отмены под нагрузкой ([7.6-async-parallel-stress.md](7.6-async-parallel-stress.md))
- [ ] 7.7 — Финальный DoD-аудит (cargo tree, rustdoc, miri, ./checks.sh) и закрытие проекта ([7.7-final-dod-and-release-readiness.md](7.7-final-dod-and-release-readiness.md))

DoD: all zstd-rs tests and all Zstandard tests pass in rustdz.

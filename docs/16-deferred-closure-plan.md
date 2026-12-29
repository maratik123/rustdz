# 16 — Deferred closure: owner decisions 2026-12-29

Status: done

Источник: `docs/14-remaining-gaps-plan.md` §«Решения владельца (2026-12-29)», после аудита `docs/15.6-final-audit.md` (HEAD `141f20c`). Этот план — только планирование; код не меняется. Реализация — последовательными субагентами, каждый коммитит свою работу; push — только по явному разрешению владельца.

## Принципы

- TDD: failing test / фикстура сначала, затем реализация; после каждой партии — `./checks.sh` (exit 0).
- Probe сначала: C-поведение проверяется в `zstd-rs/zstd-safe/zstd-sys/zstd/` до кода. При конфликте решения с evidence — STOP и отчёт, не выдумывать план/семантику.
- Faithful port rule (`AGENTS.md`): сохранять видимое поведение C (значения, решения, фреймы), не буквальный код. Pure Rust может убрать ветки, невозможные по типам.
- Доки обновляются в той же партии, что и код. `docs/14` §B остаётся INTERNAL ONLY до закрытия публичных частей; parent-чекбокс `docs/14` и этот план не закрываются до завершения всех этапов.
- Public API core = workspace-internal superset; `zstd-rs-compat` — curated drop-in subset; `c-compat` — C-API wrappers. `zstd-rs/` — read-only, gitignored; fixtures — только `tests/data/` (tracked).
- `unsafe` запрещён; в product code нет `unwrap`/`expect`/`panic!`/`assert!`/`debug_assert!` (кроме документированного panic-compat в `zstd-rs-compat`).

## Закрытия без кода (C1–C4)

Эти решения не требуют имплементации. **Закрыты решением владельца 2026-12-29** (записано при закрытии этапа 16 в 16.9; `docs/14` parent-чекбокс не проверяется — см. «Закрытие этапа 16» ниже).

- **C1. `highbit32`** — закрыт навсегда. 3 каста `highbit32(..) as u8` в `crates/core/src/compress/sequences/seq_store.rs` (`llcode`/`mlcode`/`ofcode`) — приемлемая дивергенция. Не переоткрывать.
- **C2. MT LIFO `nbWorkers > 1`** — принят навсегда. Race-dependent в C по определению; Rust — детерминированный job-index. Byte-exact гарантирован только при `nbWorkers = 1`. Документировано, код не меняется.
- **C3. playTests multi-GB** — N-A навсегда. `-g270000000` … `-g5000000000` (`playTests.sh:1945-1994`) не портируются и не запускаются; практический subset уже в `crates/zstd-rs-compat/tests/upstream_playtests.rs`.
- **C4. Partition RLE short-run proof** — закрыт как empirical-only. Batch 11.3 остаётся open; `< 150` — эмпирика bounded sweep (max 54, `docs/14` §A.3), proof не требуется для DoD. `docs/11.3-strategies-split.md` §11.3.8.6 уже исправлен: `<= 1`/`<= 2` ложны, `<= 5` опровергнута вообще, `< 150` не доказана. Код/тесты не добавляются.

C1–C4 закрыты только решением владельца (owner decision 2026-12-29): highbit32, MT LIFO, playTests multi-GB и Partition RLE empirical-only — без кода и без переоткрытия.

## Зависимости (общая картина)

```
16.1 bulk dict-entropy ──► 16.4 bufferless re-export (не блокер, но 16.4 тесты через dict)
16.2 MT maxBlockSize ───► 16.7 streaming-MT
16.3 CLI --memory/--auto-threads (независим; core API самодостаточен)
16.5 SeqStore dst-capacity ─► 16.8 public re-export (c-compat compress_sequences)
16.6 genRandomDict ─────► 16.8 (finalize/genRandomDict в compat)
16.7 streaming-MT + CancelFlag::reset ─► 16.8 (public cancel surface)
16.1..16.8 ─► 16.9 generator one-shot run (последний)
```

Порядок ниже — по зависимостям, не по размеру. Каждый этап: probe → failing test → реализация → `./checks.sh` → коммит.

---

## [x] 16.1 — Bulk dict-entropy seed

**Цель.** `decompress_frame_with_dict` (bulk path) должен сеять entropy из full-magic prepared dict, как `IncrementalDecoder::decode_frame_header`. Сейчас first-block rep/treeless frames через `Decoder`/`decompress` с prepared dict ломаются (B.2.2b gap, `docs/14` §B.2).

**Evidence (проверено).**
- `crates/core/src/decompress/frame/mod.rs:305` `decompress_frame_with_dict` — `last: None`, только `dict_prefix`, `decode_compressed_block` (line 264) без seed.
- `crates/core/src/decompress/frame/mod.rs:186` `decode_literals_into` — `LiteralBlockKind::Treeless` переиспользует `workspace.huf_weights`.
- `crates/core/src/decompress/incremental.rs:477` `decode_frame_header` — после header parse + ID check вызывает `build_dict_entropy` и пишет в `workspace.huf_weights`/`last_repeat`; raw/non-magic dicts — unseeded.
- `crates/core/src/dict/state.rs:222` `pub fn build_dict_entropy(table: &[u8]) -> Result<DictEntropy, Error>`; `DictState` (line 128): `Raw`/`Prepared`/`DecoderPrepared`; `dict_prefix` (line 311); `full_dict_bytes` helper в incremental.
- `crates/core/src/workspace.rs:192` `DecompressWorkspace { huf_weights, fse_normalized, literals_buf, sequences, scratch_u8, window }`.

**Probe перед кодом.** Точный `full_dict_bytes` predicate (full-magic + `content_offset() <= len`) и offset `bytes.get(8..)` в incremental; какие bulk callers передают `DictState` (`crates/core/src/bulk/decompressor.rs`, `crates/core/src/stream/write/decoder.rs` `DecoderPipeline` line 157); поведение при corrupt prepared-dict header в bulk (Incremental poisoned — bulk должен возвращать `InvalidDictionary`, не panic).

**Точные файлы/сигнатуры.**
- `crates/core/src/decompress/frame/mod.rs`: helper
  ```rust
  pub(crate) fn seed_dict_entropy(
      dict: Option<&DictState<'_>>,
      workspace: &mut DecompressWorkspace,
      last: &mut Option<RepeatTables>,
  ) -> Result<(), Error>
  ```
  Вызывается сразу после `parse_frame_start`/`check_window_log_max`/dict-ID check, до `walk_frame_body`; только full-magic prepared dicts, иначе no-op. Seed `workspace.huf_weights` и `*last` из `build_dict_entropy(rest)`.
- `crates/core/src/dict/state.rs`: только если predicate `full_dict_bytes` сейчас приватный — вынести `pub(crate) fn full_dict_bytes(dict: &DictState<'_>) -> Option<&[u8]>` и переиспользовать из incremental.
- Нет публичных изменений; нет новых модулей.

**TDD-тесты.** Дискриминирующие rep-фреймы из B.2.2b (`XAAAXAAAX`, first-block mode 3, treeless) через bulk `decompress`/`Decoder` с prepared dict; raw dict — `REP_START` сохраняется; second-block overwrite; corrupt header → `InvalidDictionary`.

**Acceptance.** Bulk и incremental дают одинаковый вывод на одних фреймах с prepared dict; existing goldens не меняются; `./checks.sh` exit 0.

**Зависимости.** Нет (фундамент для 16.4 dict-тестов, но 16.4 может идти параллельно по времени — субагенты строго последовательно).

---

## [x] 16.2 — MT job `maxBlockSize` + eager decoders enforce

**Цель.** `maxBlockSize` (C `ZSTD_c_maxBlockSize`, PR#3418) должен применяться в MT jobs как в serial path, а eager decoders — enforce, как `IncrementalDecoder`.

**Evidence (проверено).**
- Serial: `crates/core/src/compress/frame/settings.rs:469` `resolve_header_init` / `FrameSettings.block_size_max`; `crates/core/src/compress/frame/core.rs:555` `encode_job_blocks_into_out` хардкодит `block_size_max: DEFAULT_MAX_BLOCK_SIZE`.
- `crates/core/src/compress/mt/options.rs:100` `MTOptions` — поля без `max_block_size`; `mt_opts` (line 257), `mt_opts_from_encoder` (line 328), `compress_mt_single_job_with_workspace` (line 152) тоже хардкодят `DEFAULT_MAX_BLOCK_SIZE`.
- `JobBlocksInput` (`crates/core/src/compress/frame/core.rs` ~line 525) и `BuiltJobs`/`JobDispatch` (`crates/core/src/compress/mt/jobs.rs`, `dispatch.rs`) — поля `max_block_size` отсутствуют.
- Decoders: `IncrementalDecoder` enforce через `effective_block_cap`/`check_block_decoded`; `crates/core/src/bulk/decompressor.rs:21` `max_block_size: u32` stored, но `DecoderPipeline` (`crates/core/src/decompress/frame/mod.rs:417`) и `crates/core/src/stream/write/decoder.rs:26` его не применяют; async `DecoderState` — поля нет вовсе. Bounds: `1024..=131072` (`BLOCKSIZE_MAX_MIN`/`BLOCKSIZE_MAX`), `0` = default.

**Probe перед кодом.** C: `ZSTDMT_*` job dispatch — где `maxBlockSize` читается из `params` (`zstdmt_compress.c` `ZSTDMT_initCStream_internal`); serial `ZSTD_compressBegin` cap применение. Rust: все конструкторы `FrameSettings`/`JobBlocksInput` (grep `block_size_max` по `crates/core/src/`), чтобы не пропустить хардкод.

**Точные файлы/сигнатуры.**
- `crates/core/src/compress/mt/options.rs`: `MTOptions.max_block_size: Option<u32>` (или `u32`, 0 = default — выбрать по существующему `job_size: Option<usize>` pattern; зафиксировать в probe), `MTInputs.max_block_size`, проброс в `mt_opts`/`mt_opts_from_encoder`/`compress_mt_single_job_with_workspace`.
- `crates/core/src/compress/frame/core.rs`: `JobBlocksInput.max_block_size: u32` (resolved, не Option); `encode_job_blocks_into_out` — `block_size_max: input.max_block_size` вместо `DEFAULT_MAX_BLOCK_SIZE`.
- `crates/core/src/compress/mt/jobs.rs` / `dispatch.rs`: проброс поля через `BuiltJobs`/`JobDispatch` в `encode_job_blocks_into_out`.
- Eager decoders: `DecoderPipeline` (`decompress/frame/mod.rs:417`) + `bulk/decompressor.rs` + `stream/write/decoder.rs` — поле `max_block_size` и проверка decoded block size `> cap` → `Error::InvalidBlock` (как `IncrementalDecoder::check_block_decoded`); async `DecoderState` — то же поле, если async path декодирует блоки (probe: async_io декодер — отдельный файл, найти `DecoderState`).

**TDD-тесты.** MT golden с `maxBlockSize=4096` (уже есть для serial в B.3.3.2 — переиспользовать fixture); eager decoder отклоняет блок `> cap`, принимает `<= cap`; `maxBlockSize` 0 / 1023 / 131073 → bounds error (существующий `set_parameter` test расширить, если bounds уже покрыты).

**Acceptance.** MT output blocks `<= cap`; eager decoders enforce; serial goldens неизменны.

**Зависимости.** Нет; блокер для 16.7 (streaming-MT jobs должны нести cap).

---

## [x] 16.3 — CLI `--memory=` / `--auto-threads=physical|logical`

**Цель.** Реализовать в CLI (не core-only): `--memory` (byte window cap) и `--auto-threads=physical|logical` (только для `-T0`).

**Evidence (проверено).**
- CLI сейчас отклоняет: `crates/cli/tests/cli.rs:212` `unknown_and_deferred_flags_fail` включает `&["--memory=10"]`; `crates/cli/src/main.rs:37` `Options` — только `threads: Option<u32>`, нет memory/auto-threads.
- C `programs/zstdcli.c:1113-1115` `--memory`/`--memlimit` → `memLimit` (bytes); default `1 << g_defaultMaxWindowLog` (27) при `memLimit == 0` (line 1617); `--auto-threads` только задаёт `defaultLogicalCores` для `logical`, остальные значения игнорируются; `NBWORKERS_AUTOCPU` (0) resolution line 1368.
- C `programs/fileio.c:2738` decompress: `ZSTD_DCtx_setMaxWindowSize(ress.dctx, prefs->memLimit)`; bounds `1 << ZSTD_WINDOWLOG_ABSOLUTEMIN` (10) .. `1 << ZSTD_WINDOWLOG_MAX` (31, 64-bit) — `lib/decompress/zstd_decompress.c:1875` `ZSTD_DCtx_setMaxWindowSize` (stage `zdss_init` only, `parameter_outOfBound` вне bounds); compress: `memLimit` — только dict-size cap в patch-from mode / mmap threshold (fileio.c:1080, 1498, 2730), не window cap.
- Rust: `crates/core/src/stream/mod.rs:244` `WINDOWLOG_LIMIT_DEFAULT = 27`; `crates/core/src/decompress/frame/mod.rs:172` `check_window_log_max` — `header.window_size > (1 << log)`; `set_window_log_max` мапит `0 → 27`. `resolve_worker_count` (`compress/mt/options.rs:93`) — только `available_parallelism()` (logical).
- CLI `-T0` resolution: `bulk/compressor/config.rs:302` и `stream/write/encoder.rs:215` — `available_parallelism()`.

**Probe перед кодом (обязателен, без выдумывания).**
1. `ZSTD_DCtx_setMaxWindowSize` semantics: byte cap, не log — `header.window_size > maxWindowSize` (exact byte compare). Rust `check_window_log_max` — log-based. **Решение:** добавить byte-cap поле, а не ceil-log конвертацию (ceil-log принял бы фреймы с window до следующей степени двойки — divergence). Точный probe: где `window_size` сравнивается в C (`zdss_init` / `decodeFrameHeader`).
2. `UTIL_countCores` (`programs/util.c`): `sysconf(_SC_NPROCESSORS_ONLN)` затем `/proc/cpuinfo` `siblings`/`cpu cores` ratio для physical. Linux-only? Non-Linux fallback — probe.
3. CLI compress: `--memory` в C для compress — только patch-from dict cap / mmap; CLI rustdz patch-from не имеет — зафиксировать, что compress `--memory` в 16.3 = decompress byte-cap + (если patch-from появится — не в scope). Train `--memory` (`zstdcli.c:1507-1518` → `DiB_trainFromFiles` chunkSize) — probe, в scope только если CLI train принимает chunkSize.

**Точные файлы/сигнатуры.**
- Core: `crates/core/src/decompress/frame/mod.rs` `DecompressInput.max_window_size: Option<u64>` (bytes), `check_max_window_size(header, Option<u64>)` рядом с `check_window_log_max`; проброс в `IncrementalDecoder`/`BufferedDecompressor`/`DecoderPipeline` (одно поле, не дублировать log+byte). `set_window_log_max` остаётся log-API (compat), CLI использует byte API.
- Core: `crates/core/src/parallel/` (или `compress/mt/options.rs`) `pub(crate) fn physical_core_count() -> Option<NonZeroU32>` — Linux `/proc/cpuinfo` parse; fallback `available_parallelism()`. `WorkerCountMode::{Physical, Logical}` проброс в `bulk/compressor/config.rs` / `stream/write/encoder.rs` / `mt/options.rs` `resolve_worker_count(mode)`.
- CLI: `crates/cli/src/main.rs` `Options { memory: Option<u64>, auto_threads: AutoThreads }`, `enum AutoThreads { Physical, Logical }` (default Physical); `parse_args` — `--memory=#`, `--auto-threads=physical|logical` (неизвестное значение — как в C: игнорируется, не error — probe; если probe покажет error — следовать C). `run_compress`/`decompress_buffered` (line 750) — byte-cap в decompress; `-T0` + auto-threads → `WorkerCountMode`.

**TDD-тесты.** `--memory=10` (вне bounds `1<<10`) → fail; `--memory=1<<27` decompress roundtrip; frame с window `> cap` → `InvalidHeader`; `--auto-threads=logical -T0` roundtrip; `--auto-threads=physical -T0` roundtrip (physical count may equal logical on test host — assert только success + `> 0`, не exact count). Убрать `&["--memory=10"]` из `unknown_and_deferred_flags_fail` (теперь legit fail, но по bounds, не unknown).

**Acceptance.** CLI accepts both flags; decompress enforces byte cap exactly; `-T0` physical/logical resolve distinct paths.

**Зависимости.** Нет (core API самодостаточен).

---

## [x] 16.4 — B.1.3 bufferless re-export (без wrapper)

**Цель.** `zstd-rs-compat` re-export'ит `IncrementalDecoder`/`BufferedDecompressor` as-is; byte-by-byte — через `BufferedDecompressor`.

**Evidence (проверено).**
- `crates/core/src/decompress/incremental.rs:118` `pub struct IncrementalDecoder<'a, C: CancelCheck + Copy>` — методы `pub`: `begin` (205), `decompress_continue` (415), `next_src_size`, `reset*`, `set/get_d_parameter`.
- `crates/core/src/decompress/buffered.rs:32` `pub struct BufferedDecompressor<'a, C: CancelCheck + Copy>` — `new` (44), `feed` (168) → `BufferedFeed { consumed, produced, hint, frame_complete }`.
- `crates/zstd-rs-compat/src/lib.rs` — только `bulk`/`dict`/`format`/`parameters`/`stream`/`write_buf` + top-level; `decompress` не re-export'ится. `crates/core/src/decompress/mod.rs` — `pub mod buffered`, `pub mod incremental`.

**Точные файлы/сигнатуры.**
- `crates/zstd-rs-compat/src/lib.rs`: forwarding `pub mod decompress` (исправление после двух STOP: `pub use rustdz::decompress::{...}` не компилируется — типы лежат в подмодулях; `pub use rustdz::decompress::buffered;` даёт только `zstd::buffered`; `pub use rustdz::decompress;` протекает все подмодули). Только:
  ```rust
  pub mod decompress {
      pub use rustdz::decompress::buffered;
      pub use rustdz::decompress::incremental;
  }
  ```
  + doc-list `decompress` в `# Public modules`. Никакого wrapper-логики, никаких новых типов, никаких других подмодулей `decompress`.
- `crates/zstd-rs-compat/Cargo.toml`: без изменений (features `std` уже forwarded; `IncrementalDecoder`/`BufferedDecompressor` — std-only, feature-gate не нужен — probe: `decompress` mod не gated).

**TDD-тесты.** `crates/zstd-rs-compat/tests/bufferless.rs`: byte-by-byte через `BufferedDecompressor::feed` (1-byte feeds, hint semantics); exact-feed через `IncrementalDecoder` (partial header split, `next_src_size`); dict via `ref_dict`/`begin`; multi-frame. Тесты используют только `zstd::` (compat) импорты — доказательство drop-in.

**Acceptance.** `zstd::decompress::buffered::BufferedDecompressor` и `zstd::decompress::incremental::IncrementalDecoder` доступны; существующие core unit tests (19 + 13) не дублируются.

**Зависимости.** 16.1 желательно (dict-тесты через bulk не нужны — BufferedDecompressor уже seeds, но единый dict-поведение лучше после 16.1).

---

## [x] 16.5 — `SeqStore` / `blockSplitter`: dst-capacity API

**Probe (done, HEAD `d48fcd6`).** C order is header (`dstCapacity < 18`, `ZSTD_FRAMEHEADERSIZE_MAX`) → empty (`< 4` for `compressSequences`, `< 3` for `AndLiterals`) → block header `< 3` → entropy with `dstCapacity - 3` → raw/RLE → checksum `< 4`. All `dstSize_tooSmall` maps to the only Rust variant `Error::DestinationTooSmall`. `workSpace_tooSmall` (`litCapacity < litSize || litCapacity - litSize < 8`) has no Rust analogue: the `AndLiterals` signature has no `litCapacity` (the slice length is `litSize`), so that check is omitted, not remapped. Entropy too-small falls back to a raw block in `compressSequences` (`ZSTD_entropyCompressSeqStore_wExtLitBuffer`, when `blockSize <= dstCapacity`), but propagates in `AndLiterals`. Argument order is fixed as `dst, cap, seqs, src/literals, ...` (C `dst, dstCapacity, ...`). `encode_literals_body` is shared Vec-based; `entropy_compress_block` now takes `dst`/`pos`/`cap`, checks the generated body against `cap`, and copies into `dst` only on success. c-compat keeps its Vec shape, allocating `compress_bound(src.len())` / `compress_bound(decompressed_size)` and calling the dst API.

**Цель.** `compress_sequences`/`compress_sequences_and_literals` — dst-capacity API как C `ZSTD_compressSequences`: `dst, cap) -> Result<usize>` с `dstSize_tooSmall`.

**Evidence (проверено).**
- `crates/core/src/compress/sequences/external.rs:696` `compress_sequences(...) -> Result<Vec<u8>, Error>`; `entropy_compress_block` (line 644) строит unbounded `Vec`; `compress_sequences_and_literals` (line 850) — `usize::MAX` capacity (line 926).
- C `lib/compress/zstd_compress.c` `ZSTD_compressSequences`: frame header, empty `< 4`, block header `< 3`, entropy `dstCapacity - 3`, `noCompress`/`RLE`, checksum `< 4` → `dstSize_tooSmall`. `ZSTD_compressSequencesAndLiterals`: `nbSequences == 0` → `externalSequences_invalid`, empty `< 3`, `litCapacity < litSize || litCapacity - litSize < 8` → `workSpace_tooSmall`, `compressedSeqsSize > blockSizeMax` → 0 → `cannotProduce_uncompressedBlock`.
- Внутренние Vec-callers: только `crates/c-compat/src/lib.rs` wrappers + unit tests — product Vec-callers в core нет. `Error::DestinationTooSmall` — единственный dst-capacity variant.
- `encode_literals_body` capacity handling — probe: unbounded `Vec` внутри entropy path.

**Probe перед кодом.** C exact capacity checks по шагам (`ZSTD_compressSequences` в `zstd_compress.c`): порядок проверок (header → empty → block header → entropy → checksum), `dstSize_tooSmall` vs `workSpace_tooSmall` mapping на `Error` (Rust имеет только `DestinationTooSmall` — decision: один variant, message различает? probe `Error` variants).

**Точные файлы/сигнатуры.**
- `crates/core/src/compress/sequences/external.rs`:
  ```rust
  pub fn compress_sequences(dst: &mut [u8], cap: usize, seqs: &[ExternalSequence], src: &[u8], options: ExternalCompressParams) -> Result<usize, Error>
  pub fn compress_sequences_and_literals(dst: &mut [u8], cap: usize, seqs: &[ExternalSequence], literals: &[u8], decompressed_size: usize, options: ExternalCompressParams) -> Result<usize, Error>
  ```
  (порядок аргументов — зафиксировать по probe C: `dst, dstCapacity, src, srcSize, ...` — Rust idiomatic `dst` первым; записать в plan после probe, не менять mid-stage).
  `entropy_compress_block` — `cap: usize` вместо `usize::MAX`, пишет в `dst` slice, не `Vec`.
- `crates/c-compat/src/lib.rs` `compress_sequences` wrapper (line ~809) — переписать на dst-capacity (Vec-alloc + call с `cap = vec.len()`? Нет — allocate `compress_bound`-подобным cap, probe; или сохранить Vec-wrapper поверх dst API с `cap = usize::MAX` semantics — зафиксировать).
- `SeqStore` re-export в c-compat (line ~52) — as-is, shape не меняется; `blockSplitter` — public exposure только через dst-capacity `compress_sequences` (C `ZSTD_get1BlockSummary` уже internal).

**TDD-тесты.** cap 0/1/2/3/4 → `DestinationTooSmall`; cap = exact output size → Ok; cap = size-1 → error; AndLiterals `nbSequences == 0` → `InvalidArgument`; `compressedSeqsSize > blockSizeMax` → error; existing goldens (Vec-wrapper) неизменны.

**Acceptance.** Все capacity-проверки C воспроизведены; Vec-API удалён из core (если wrapper в c-compat — только там).

**Зависимости.** Нет; блокер для 16.8 (public re-export).

---

## [x] 16.6 — `genRandomDict` / finalize byte-parity

**Цель.** Dict-aware/level-aware stats (`ZDICT_countEStats`), параметр `compression_level`, порт `genRandomDict` fixture.

**Подробности:** `docs/16.6-genrandomdict.md`.

**Evidence (проверено).**
- `crates/core/src/dict/finalize.rs:32` `finalize_dictionary(content, samples, max_size, dict_id)` — нет `compression_level`; `TrainingStats::collect_samples` (`dict/stats.rs`, `TRAIN_WINDOW_LOG = 21`, `MinMatch4`, no dict-aware compression).
- C `lib/dictBuilder/zdict.c:570` `ZDICT_countEStats` — CDict `compressBegin_usingCDict` + `compressBlock` capped at `min(ZSTD_BLOCKSIZE_MAX, 1 << windowLog)`; `ZDICT_analyzeEntropy` (line 663) — `params = ZSTD_getParams(level, avgSampleSize, dictBufferSize)`, level 0 → default 3, `offcodeMax = highbit32(dictBufferSize + 128 KB)`, `bestRepOffset` вычислен, но не используется (hardcoded `repStartValue`).
- C `tests/decodecorpus.c:1293` `genRandomDict(dictID, seed, dictSize, fullDict)` — 4 samples sizes `1, 16, 256, 4096` literal values `1..4`; `headerSize = MAX(dictSize/4, 256)`; content = `dictSize - headerSize`; `RAND_buffer` LE32 chunks + byte tail; `zdictParams.dictID` + `notificationLevel = 1`, `compressionLevel = 0`.
- Rust `write_entropy_tables` уже mirrors structure; gap — только stats generation.

**Точные файлы/сигнатуры (кратко, детали в subtask).**
- `crates/core/src/dict/finalize.rs`: `finalize_dictionary(content, samples, max_size, dict_id, compression_level: i32)` — level 0 → 3 (C), bounds via `params_for_level_and_size` (`compress/params.rs:392`).
- `crates/core/src/dict/stats.rs`: новый dict-aware collector — probe `ZDICT_countEStats` exact loop (CDict per sample, block cap, `compressBegin_usingCDict`); не менять существующий `TrainingStats::collect_sample` (pinned train tests).
- `genRandomDict` — `crates/core/src/dict/` (или `crates/c-compat`) `pub fn gen_random_dict(dict_id: u32, seed: u32, dict_size: usize) -> Result<Vec<u8>, Error>` — exact `RAND`/`RAND_buffer` port (`decodecorpus.c:60-120`).

**TDD-тесты.** Golden byte-parity с C `ZDICT_finalizeDictionary` (probe: C-built fixture в `tests/data/` через generator script — не hand-written); `genRandomDict` fixture — deterministic bytes для фиксированных `dictID`/`seed`/`dictSize`; level 0/3/22 — `offcodeMax`/`windowLog` из `params`.

**Acceptance.** Byte-identical header bytes vs C для одних inputs; existing `train`/`assemble_dict` pinned tests неизменны.

**Зависимости.** Нет; блокер для 16.8.

---

## [x] 16.7 — Streaming-MT abandon + public cancel

**Цель.** Incremental MT state machine (`doneJobID`/`nextJobID`/`jobReady`, persistent ring, runtime serial LDM gate) + reusable `CancelFlag::reset()`.

**Подробности:** `docs/16.7-streaming-mt.md`.

**Evidence (проверено).**
- `crates/core/src/cancel.rs`: `CancelFlag(AtomicBool)` — только `cancel()`/`is_cancelled()`, нет `reset()`.
- `crates/core/src/compress/mt/dispatch.rs:118` `abandon_dispatched` — bulk/parallel only, `Idle -> Built -> Dispatching -> Abandoning -> Idle`; next call rebuilds `BuiltJobs`.
- C `lib/compress/zstdmt_compress.c`: `ZSTDMT_CCtx` fields `jobReady`, `doneJobID`, `nextJobID`, `frameEnded`, `allJobsCompleted` (line ~874); `ZSTDMT_waitForPendingJobs` (line ~1040), `ZSTDMT_releaseAllJobResources`, `ZSTDMT_initCStream_internal` (line 1262) — `waitForPendingJobs` before pool resize; `ZSTD_compressStream2` (`zstd_compress.c:6425`) — `nbWorkers > 0` → `ZSTDMT_initCStream_internal`.
- Serial LDM gate: `ZSTDMT_serialState_genSequences` (line 578), `nextJobID < jobID` loop, `ensureFinished` (line 633) — runtime gate, не bulk precompute.

**Точные файлы/сигнатуры (кратко, детали в subtask).**
- `crates/core/src/cancel.rs`: `pub fn reset(&self)` — `store(false, Ordering::Release)`; document: reusable-after-cancel, caller responsibility (not auto-reset on next call).
- `crates/core/src/compress/mt/`: новый `IncrementalMtCompressor` (или extension `IncrementalCompressor` с `nbWorkers > 0` path) — persistent ring (`parallel/queue.rs` `RingBuffer`), fields `doneJobID`, `nextJobID`, `jobReady`, `frameEnded`, `allJobsCompleted`; `abandon()` = `waitForPendingJobs` + `releaseAllJobResources` + state reset, next call re-inits.
- Serial LDM gate — runtime `serial` state per job, как C `SerialState`, не bulk `build_sequences` precompute.

**TDD-тесты.** Abandon mid-frame (job in progress) → next call succeeds, output discards unflushed; `CancelFlag::reset()` → flag reusable; ring-full vs cancelled distinction (existing `wait_free_slot_sync` conflation — probe fix); `nbWorkers = 1` byte-exact vs serial.

**Acceptance.** Streaming-MT abandon не теряет jobs/output; cancel reusable; bulk `abandon_dispatched` поведение сохранено.

**Зависимости.** 16.2 (MT `maxBlockSize` в jobs); `IncrementalCompressor` (B.3.3.2, done).

---

## [x] 16.8 — Public `compressStream2` / `getParameter` / `estimate*` / `sizeof_*` re-export

**Цель.** Drop-in parity с C API: re-export из `c-compat`/core в `zstd-rs-compat`.

**Evidence (проверено).**
- `crates/c-compat/src/lib.rs` уже имеет: `DCtx` (65), `CCtx<'a, C: CancelCheck + Clone>` (219), `DStream` (548), `compress_stream2` (367), `get_parameter` (411), `sizeof_cctx` (473), `sizeof_dctx` (213), `cstream_in/out_size` (483/489), `dstream_in/out_size` (688/694), `estimate_cctx_size` (735), `estimate_cstream_size` (748), `estimate_dctx_size` (761), `estimate_dstream_size` (767), `estimate_dstream_size_from_frame` (785), `compress_sequences` (Vec, line ~809).
- `crates/zstd-rs-compat/Cargo.toml` — зависит только от `rustdz` (path), не от `c-compat`; `crates/c-compat/Cargo.toml` — зависит только от `rustdz`. Re-export из `c-compat` требует добавить `zstd_c_compat` dep в `zstd-rs-compat` (probe: lib name `zstd_c_compat`, features — c-compat std-only).
- `CCtx` deviation: `CancelCheck + Clone` bound + `Box::leak` per lazy rebuild (line 325-347, documented in c-compat header lines 19-21). Re-export не меняет deviation — assessment обязателен: либо оставить как есть (documented), либо probe — можно ли `IncrementalCompressor` без leak через owned settings? (AGENTS: no compat shims; breaking change allowed.)

**Probe (done).** 1. C `ZSTD_compressionParameters` (`zstd.h:1453`) has no `maxBlockSize`; it lives in `ZSTD_CCtx_params` and `ZSTD_makeCCtxParamsFromCParams` resolves it to the default `BLOCKSIZE_MAX`, so `usingCParams` always uses `resolve_max_block_size(0)` — Rust's hardcode is faithful and no `CParams` field is added; `estimate_*` stays level-based, `usingCParams` is not exposed separately (documented in `crates/c-compat/src/lib.rs` header). 2. Owned-settings redesign is infeasible without `unsafe`: `IncrementalCompressor.settings: &'a FrameSettings<'a>` and `FrameSettings` itself borrows dictionary refs for `'a`, so storing an owned settings field and borrowing it into an inner stored in the same `CCtx` is a self-referential borrow. The documented `CancelCheck + Clone` + `Box::leak` deviation is kept, not hidden by the re-export. `c-compat` is std-only (no `[features]`, `rustdz` default `std`), so `zstd_c_compat = { package = "c-compat", path = "../c-compat" }` needs no feature forwarding; `Error`/`compress_bound` are re-exported from `rustdz` directly to avoid duplicate imports. `c-compat` re-exports `EndDirective` but not `IncrementalCompressor`, so the latter is re-exported directly from `rustdz::compress::incremental`.

**Точные файлы/сигнатуры.**
- `crates/zstd-rs-compat/Cargo.toml`: `zstd_c_compat = { path = "../c-compat" }` (если re-export из c-compat — preferred, т.к. `CCtx`/`DCtx`/`DStream` живут там).
- `crates/zstd-rs-compat/src/lib.rs`: `pub use zstd_c_compat::{CCtx, DCtx, DStream, EndDirective, IncrementalResult, ...}` — exact list зафиксировать по c-compat `pub` surface (grep `^pub`); `pub use rustdz::compress::incremental::{IncrementalCompressor, EndDirective}`? — только если c-compat не re-export'ит; probe.
- `crates/c-compat/src/lib.rs`: `estimate_*` — scope по probe #1; `compress_sequences` — на dst-capacity из 16.5.

**TDD-тесты.** `crates/zstd-rs-compat/tests/public_api.rs`: `zstd::CCtx`/`DCtx`/`DStream` roundtrip; `compress_stream2` byte-identical vs `IncrementalCompressor`; `get_parameter`/`estimate_*`/`sizeof_*` monotonic/positive (переиспользовать `crates/c-compat/tests/free_functions.rs` assertions через `zstd::` импорты).

**Acceptance.** Drop-in: `zstd::{CCtx, DCtx, DStream, compress_stream2, estimate_*, sizeof_*}` доступны; `CCtx` deviation documented (не скрыта re-export'ом).

**Зависимости.** 16.4, 16.5, 16.6, 16.7.

---

## [x] 16.9 — Generator scripts one-shot run + determinism/diff check

**Цель.** Разовый прогон всех 12 `tests/data/scripts/*.sh`, проверка детерминизма и diff fixtures; не в CI.

**Evidence (проверено).**
- 12 scripts: `generate.sh`, `generate-compressStream2.sh`, `generate-mt.sh`, `generate-goldens.sh`, `generate-ldm-fixtures.sh`, `generate-11.3.6c.sh`, `generate-13-1.2.sh`, `generate-13-2.2.sh`, `generate-13-4.4.sh`, `generate-13-6.2.sh`, `generate-13-6.3.sh`, `generate-13-6.4.sh`.
- `generate.sh` header: требует `git, zstd, python3, sha256sum`; pinned `COMMIT=be8a9c5a...`, `LEVEL=19`; deterministic splitmix64 seed `0x5EED`.
- `docs/15.6-final-audit.md` — generators not run (deferred).

**Точные шаги.**
1. Перед прогоном: `git status` clean (кроме uncommitted `docs/14` — не трогать), backup fixtures `cp -r tests/data target/gen-backup-<date>` (gitignored scratch).
2. Прогон каждого script последовательно (не parallel), `git diff --stat tests/data/` после каждого.
3. Determinism: run каждый script дважды, `sha256sum` fixtures identical.
4. Divergences: если diff — probe script vs fixture (pinned COMMIT/zstd version), fix script или fixture, не silently accept. Fix — отдельный коммит с объяснением.
5. Не добавлять в `checks.sh`/CI (требуют checkout `zstd-rs/`).

**Acceptance.** Все 12 scripts exit 0; fixtures deterministic; `git diff` explained (empty или fixed).

**Результат (2026-12-29, HEAD `d07679e` + два фикса ниже).** Backup `cp -r tests/data target/gen-backup-2026-12-29` (gitignored). Каждый из 12 scripts прогонялся последовательно дважды (`generate-goldens.sh` — с явными аргументами `tests/data/parity tests/data/row`, иначе parity не перегенерируется); после каждого — `git diff --stat tests/data/` и sha256-снапшот всех tracked fixtures. Все 12 exit 0, pass 1 == pass 2 по sha256 для всех, финальный `git diff tests/data/` пуст. Два divergence объяснены и исправлены отдельными коммитами: `generate.sh` — `zstd` без `--force` отказывался перезаписывать существующие `.zst` (после усечения `manifest.txt`) — `6fab002`; `generate-goldens.sh` — вставка `w13` в head сдвинула shared splitmix64 на один 4 KiB блок, изменив входы `w14/w17/w23/single/large` — reset `s_rng` перед `w13` и перед `w14` — `f6a2065` (probe: все 12 parity + 4 row byte-identical с текущим C 1.6.0). `./checks.sh` — exit 0. В `checks.sh`/CI scripts не добавлены (требуют checkout `zstd-rs/`).

**Зависимости.** Все 16.1–16.8 (fixtures могут измениться от реализации).

---

## Закрытие этапа 16

- Все `[ ]` → `[x]` только после `./checks.sh` exit 0 на каждой партии. **Сделано:** 16.1–16.9 все `[x]`, `Status: done`, `./checks.sh` exit 0 на каждой партии (финально — после 16.9).
- `docs/14-remaining-gaps-plan.md` §«Решения владельца» — implemented, **записано здесь, файл `docs/14` не тронут в 16.9**: публичные части §B реализованы через 16.4 (bufferless re-export), 16.5 (`SeqStore` dst-capacity), 16.6 (`genRandomDict`/finalize byte-parity), 16.7 (streaming-MT + cancel), 16.8 (public `compressStream2`/`getParameter`/`estimate*`/`sizeof_*` re-export). Parent-чекбокс `docs/14` **не** проверяется — он остаётся как был.
- `docs/README.md` — entry 16: статус `planned` → `done` при закрытии всего этапа. **Сделано.**
- Subtask docs `docs/16.6-genrandomdict.md`, `docs/16.7-streaming-mt.md` — `Status: done` (уже при своих этапах).
- C1–C4 — закрыты решением владельца (см. «Закрытия без кода» выше), без кода.

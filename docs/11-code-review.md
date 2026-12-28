# 11 — Code-review findings (перепроверка)

Статус: open (findings зафиксированы; исправления — отдельная работа)

## Цель

Зафиксировать все findings полного code-review проекта (области 1–7, HEAD `50caf1f`), перепроверенные
субагентами по отдельности: только чтение/провайды, без правок в продуктивном коде. Включать только
подтверждённые находки; опровергнутые и неоднозначные — с явным вердиктом, чтобы не чинить
несуществующие проблемы.

## Verification baseline (актуализация на HEAD `3b5758d`)

- `./coverage.sh` — exit 0 на HEAD `3b5758d`: 96.20% lines (21860, missed 831), 97.33% functions
  (1538, missed 41), 84.70% branches (3269, missed 500). Худшие файлы по lines:
  `stream/async_io/decoder.rs` 76.00%, `stream/write/wrappers.rs` 81.59%, `stream/write/parallel.rs` 84.27%
  (branches 59.38%), `compress/block/superblock/encode.rs` 85.33% (branches 60.53%),
  `stream/async_io/encoder.rs` 85.07%.
- `./checks.sh` — не запускался в этой docs-only актуализации (исключение AGENTS.md); exit 0 на HEAD
  `4457cc0` зафиксирован в `docs/13-gaps-closure-plan.md` §7 (Этап 7).
- Docs-only исправление panic-версий словарей — коммит `a1086fc` (12 docs-файлов, без `src/`/`tests/`).

## Подтверждённые реальные баги

### 11.1 — Compress core / params

- [x] **HIGH — `adjust_cparams`: двойной учёт `dict_size`.** `src/compress/params.rs:399-407, 450`:
  `r_size = src_size + dict_size` передаётся как `src_size` в `adjust_cparams`, который ещё раз добавляет
  `dict_size` (`t_size = src + 2*dict`, `params.rs:295-324`). C `ZSTD_getCParams_internal`
  (`zstd_compress.c:8322-8341`) использует `rSize` только для `tableID` и передаёт оригинальный `srcSizeHint`
  в `ZSTD_adjustCParams_internal`. Execution-проба: L3, src=1024, dict=16384 — window 16 вместо 15 (C),
  L22 — window 16/chain 17/hash 17 вместо 15/16/16.
- [x] **HIGH — unknown `src_size == 0` с `dict_size > 0` трактуется как известный.** `params.rs:399-407`:
  `dict_size + 500` вместо `ZSTD_CONTENTSIZE_UNKNOWN`; в C `ZSTD_getCParams` (`zstd_compress.c:8350`)
  конвертирует `0` в `UNKNOWN` до `adjust`, который тогда пропускает `dictAndWindowLog`/window-resize.
  Проба: L3, src=0, dict=16384 — window 16 вместо 17 (C). `frame.rs:474-484` re-adjust — только shrink-only
  и только при strategy override; не компенсирует unknown/empty случай.

### 11.2 — Стратегии и split-path

- [x] **HIGH — `lazy_row`: `lazy_skipping` теряется в depth-поиске.** `src/compress/strategy/lazy_row.rs:58,91`:
  `find_best_match(ip, ctx.iend, false)` вместо значения из первого поиска (`:142`); `RowLazyCtx` (`:27-32`)
  поля `lazy_skipping` нет. В `greedy_row.rs:271-277` `false` читает `cached_hash(curr)` — после lazy-скипа
  (`step > 8`, `ip - anchor >= 2048`) кэш stale: depth-поиск получает hash чужой позиции и вставляет
  неверный tag. C `zstd_lazy.c:1249-1258` ветвится на `ms->lazySkipping` для каждого поиска; depth-поиски
  (1700, 1736) идут через `ZSTD_searchMax`/`ZSTD_RowFindBestMatch` с `lazySkipping` до конца цикла.
- [x] **MEDIUM — split-path: minGain/RLE promotion и raw fallback отсутствуют.**
  `src/compress/split.rs:487-510, 523-567, 677-704`: `section.size == 0/1` — фактически мёртвые ветки
  (`encode_compressed_body` возвращает `>= 1`); `encode_single_block` всегда `carry_forward_fse`, нет
  `!first_block && size < 25 && all_identical` RLE promotion и `section.size >= data.len() - min_gain`
  / `body.len() >= data.len()` raw fallback; `encode_partition` — только RLE. C
  `zstd_compress.c:2990-3002, 4102-4133` (`entropyCompress` возвращает `0` при `cSize >= blockSize - minGain`,
  `compressSeqStore_singleBlock`: `0→raw`, `1→RLE`, иначе compressed). Plain path `block/mod.rs:1440-1484`
  `finish_compressed` делает это корректно. Проба: все `'A'` (`first_block=false`) — Rust compressed (kind 2,
  len 10), C — RLE (kind 1, len 4); incompressible 1000 байт — Rust compressed (kind 2, len 1006),
  C — raw (kind 0, len 1003).
- [x] **MEDIUM — `double_fast` probe по `is_ok()`.** `src/compress/strategy/double_fast.rs:421-475`:
  `prev_huf: None`, `prev_fse: default`, `encode_compressed_body(...).is_ok()` без `first_block` — при `Ok`
  история продвигается к `d_rep`. C `zstd_compress.c:4119-4133` на raw/RLE сбрасывает `*dRep` к `dRepOriginal`,
  история только на compressed. `encode_compressed_body` возвращает `Ok` и для `raw_fallback_section`;
  `finish_compressed` (`block/mod.rs:1440-1459`) превращает marginal случаи в raw — probe может
  классифицировать raw/RLE как compressed.
- [x] **MEDIUM — row `hashSalt`/`hashSaltEntropy` отсутствует.** `src/compress/strategy/greedy_row.rs:186,203,222`:
  `hash_ptr_salted(..., 0u64)` везде; `RowCtx` (`:170-182`) salt-полей нет. C `zstd_compress.c:2029-2031`
  продвигает `hashSalt` через `ZSTD_bitmix`, `2087-2094` — на CCtx-reset (не 0, только CDict); первый salt
  `0x835892b4bb2cae74`. Salt влияет на bucketing/кандидаты и `nbAttempts` — последовательности могут отличаться
  от C (вывод декодируется).
- [x] **LOW — superblock off-by-one.** `src/compress/block/superblock.rs:547`: `dst.len() - (seq_head_pos + 1) < 4`
  (= `fse_tables + bitstream`), C `zstd_compress_superblock.c:255`: `op - seqHead < 4` (= `1 + fse_tables + bitstream`).
  Rust отклоняет `fse + bitstream == 3`, C принимает. Проба: `write_entropy=false`, `ll=0, off=1, ml=4` —
  `dst=[1,252,4,14,8]`, `op-seqHead==4`: Rust `(0,false)`, C — accept.

### 11.3 — LDM

- [x] **HIGH — `LdmParams::apply_overrides` ≠ `ZSTD_ldm_adjustParameters`.**
  `src/compress/ldm/hash.rs:389-402`: overrides применяются независимо поверх strategy-derived значений,
  без перевывода и без clamp. C `zstd_ldm.c:131-167` последовательно: `hashRateLog` из `windowLog - hashLog`,
  `hashLog` из `hashRateLog`, `bucketSizeLog` из strategy, затем безусловно `bucketSizeLog = MIN(bucketSizeLog, hashLog)`.
  Проба (BtOpt/w27, `new()`: hash_log=22, rate=5, bucket=7): `LdmHashLog=10` → Rust rate 5, C — 17;
  `LdmHashRateLog=17` → Rust hash_log 22, C — 10; `hash_log=6, bucket=8` → Rust bucket 8, C — 6.
  `LdState::new` (`hash.rs:426`) и `generate.rs:547` делают `1 << (hash_log - bucket_size_log)`:
  debug — паника (subtract overflow), release — wrap → SIGABRT.
- [x] **HIGH — dict+LDM `extDict` не реализован.** `src/compress/ldm/generate.rs:537-623` (noDict только),
  `src/compress/ldm/search.rs:40-49` (нет dict-ветки); нет `count_2segments`/`countBackwardsMatch_2segments`.
  C `zstd_ldm.c:347-453`: `extDict = lowLimit < dictLimit`, `lowestIndex = lowLimit`, 2-segment counting.
  Single-thread BtOpt `btopt_sequences/mod.rs:367-390` `ldm_store_for` зовёт `generate_sequences` без
  `window_update`/`fill_dict_hash_table`; MT `build_serial_ldm_state` (`mt.rs:557-585`) поднимает `dict_limit`
  до `dict_len + 2`, `generate_sequences_internal` использует `lowest_index = dict_limit` — все dict-записи
  пропускаются. Byte-exact vs C нет; round-trip валиден (нет golden-теста dict+LDM).

### 11.4 — Parallel / MT / async

- [x] **HIGH — MT floor ≤512 KiB теряет параметры.** `src/compress/mt.rs:185-246`:
  `strategy: None`, `target_cblock_size: None`, `content_size: Some(chunk.len())` вместо multi-job пути
  (`build_mt_jobs` `pledged_src_size.unwrap_or(total)`, `opts.strategy`/`target_cblock_size` через `run_mt_jobs`).
  C при `nbWorkers = 0` (pledged `<= ZSTDMT_JOBSIZE_MIN`) всё равно зовёт `ZSTD_compressBegin_internal`
  с полными params. Проба: floor-вывод инвариантен к `Strategy::BtUltra2`, `target_cblock_size=1024`,
  `pledged_src_size=999999`; `encode_frame_with_settings` с теми же params отличается.
- [x] **HIGH — async `drain_pending` дублирует байты.** `src/stream/async_io/mod.rs:333-388`:
  `poll_write_slice` накапливает `off` из `Ok(n)`, затем возвращает `Pending { written: off }`;
  `drain_pending` отбрасывает значение, следующий poll переписывает префикс с 0. Комментарий `:365-367`
  ложно утверждает, что `Pending` ⇒ 0 записанных байтов. Проба: writer `Ok(1)` → `Pending` — `[1,1]` при
  `output_pending=[1,2,3]` (оба режима `async` и `async parallel`). `drain_ready_slots` (`:432-433`) делает это
  правильно (`bytes[off..]`).
- [x] **MEDIUM — `drain_ready_slots` error не освобождает слот.** `src/stream/async_io/mod.rs:417-419`: `Err` из
  `queue.poll_ready` возвращает без `release_slot`, unlike write-error ветки (`:447-454`); слот остаётся `Ready`
  (инвариант `queue.rs:287-288` нарушен).
- [x] **MEDIUM — `poll_close` ставит `finished` до inner close.** `src/stream/async_io/mod.rs:744-745`:
  при `inner.poll_close` → `Pending` следующий `poll_close` вернёт `Ready(Ok(()))` без повтора; `Err` маскируется.
- [x] **MEDIUM — `with_writer` finish/flush без инициализации.** `src/stream/write/mod.rs:190, 675-678, 809-812`:
  `parallel: None`; `Write::write` инициализирует лениво (`:1065-1072`), но `do_finish_parallel`/`flush_parallel`
  возвращают `Ok` без кадра. Проба: `Encoder::with_writer(Vec::new()).finish()` — пустой буфер.
- [x] **LOW — `mt.rs:132` единственный product `.unwrap()`** (константа `SUB_CHUNK_SIZE`, `4 * 131_072` ≠ 0 по построению) — зафиксирован, не баг.

### 11.5 — Format / параметры / API

- [x] **HIGH — window-log >31 принимается в `parse`/`write`.** `src/format/header/parse.rs:34-40`:
  `window_log = 10 + (wl >> 3)` (10..41), нет guard; `src/format/header/write.rs:31-40` допускает до
  `(1<<41) + 7*(1<<38)`. C `zstd_decompress.c:529-534`: `windowLog > ZSTD_WINDOWLOG_MAX` (31 на 64-bit,
  30 на 32-bit) → `frameParameter_windowTooLarge`; encoder `ZSTD_writeFrameHeader` (`:4674-4676`)
  эмитирует только `2^windowLog ≤ 2^31`. Тест `write_rejects_oversized_window` отклоняет только
  `(1<<41) + 8*(1<<38)` — дизайн вокруг representability, не `WINDOWLOG_MAX`. Downstream
  `decompress/frame/mod.rs:193-203` `check_window_log_max` — только при `Some` (default `None` везде),
  поэтому crafted windowLog 32–41 кадр декодируется.
- [x] **MEDIUM — `Compressor::set_parameter(WindowLog(0))` отклоняется в bulk.**
  `src/bulk/compressor.rs:446-450`: `!(WINDOWLOG_MIN..=WINDOWLOG_MAX).contains(&log)`.
  `src/stream/mod.rs:70-78` `apply_cparam`: `0 → None`; C `zstd_compress.c:812-815`:
  `if (value != 0) BOUNDCHECK` — `0` = default.
- [x] **MEDIUM — `WindowLogMax(0)`/default unbounded.** `src/bulk/decompressor.rs:229-243`, `src/stream/mod.rs:178-192`:
  `0 → None`, default `None`. C `zstd_decompress.c:1985-1987`: `0 → ZSTD_WINDOWLOG_LIMIT_DEFAULT (27)`,
  `maxWindowSize = 1 << value`; default `(1<<27)+1` (`:40, 236-240`). Bulk-default — faithful
  (`ZSTD_decompressDCtx` не проверяет `maxWindowSize`, `zstd.h:1387-1391`); stream-default — баг
  (`ZSTD_decompressStream` проверяет `windowSize > maxWindowSize`, `:2331`).
- [x] **MEDIUM — 64-bit bounds hard-coded на i686.** `src/parameters.rs:91-99`, `src/compress/params.rs:228-235`:
  `WINDOWLOG_MAX=31`, `CHAINLOG_MAX=30`, `SEARCHLOG_MAX=30`, `LdmHashRateLog 0..=25`;
  C на 32-bit (`zstd.h:1363-1373,1402`): `WINDOWLOG_MAX=30`, `CHAINLOG_MAX=29`, `SEARCHLOG_MAX=29`,
  `LdmHashRateLog max=24`. `checks.sh` гоняет `i686-unknown-linux-gnu`; `cfg!(target_pointer_width)` нет
  (в отличие от `lib.rs:102-105`/`mt.rs:59-70`). `HASHLOG_MAX=30` совпадает на обеих платформах.
- [x] **LOW — `Decompressor::new()` отсутствует.** `src/bulk/decompressor.rs:15-22`: только `#[derive(Default)]`;
  zstd-rs `new() -> io::Result<Self>` делегирует `with_dictionary(&[])`. `Default()` — функциональный workaround,
  но именованный API и docs (`5.4.1:51`, `7.1.1:138`) ошибочно утверждают паритет.

## Неоднозначные / условные

- [x] **LDM `base == -2` — реальный, но латентный.** `src/compress/ldm/generate.rs:501`, `search.rs:43`:
  `offset = split - (entry.offset - WINDOW_START_INDEX)` предполагает `raw = offset - 2`; `new_entry`
  корректно использует `base` после `window_correct_overflow` (`generate.rs:332`), `find_best`/`process_candidate`
  — нет. Только при `chunk_end_raw > 3500 MiB` (`ZSTD_CURRENT_MAX`).
- [x] **LDM chunk capacity guard — неоднозначно.** `generate.rs:197-244` нет `seq.len() < capacity` в цикле чанков
  (C `zstd_ldm.c:548` есть); mid-chunk поведение одинаковое (`DestinationTooSmall`). В production оба вызова
  `capacity = size/min_match` и каждая sequence ≥ `min_match` на дизъюнктных байтах — заполнение capacity
  означает, что чанк покрыт; граница недостижима в production.
- [x] **Non-superblock `last_count_size` guard — неоднозначно.** `src/compress/sequences/mod.rs:906-908`:
  `last_count_size + bitstream_size < 4` → нет decline в `Ok`; C `zstd_compress.c:2960-2965` возвращает `0`.
  Триггер не найден (224 вариантов 1–2-sequence uniform sets); C сам называет это «exceedingly rare».
- [ ] **DoD upstream — реальный разрыв документации/покрытия.** `tests/upstream_fuzzer.rs` 10 + `tests/upstream_zstream.rs` 9
  vs инвентарь `docs/7.1.2` ~40+13 fuzzer, ~70 zstream, ~60 playTests, ~25 decodecorpus. `docs/7.4` говорит
  «Статус: done» при «ported in spirit»; точная полнота не доказана. `mixed_data ≥ 512 KiB` заменён на `noise_data`
  из-за `InvalidHuffmanTable` бага.
- [x] **MT fixtures не воспроизводимы.** `tests/data/scripts/generate-mt.sh` — только 7 plain `gen_one`;
  `tests/data/mt/` — 24 `.zst` (dict, LDM, strategy, magicless, checksum) без коммитного генератора.
  Закрыто в `d91d273`: генератор покрывает все 24 `.zst` + `.dict` (dict/LDM/strategy/magicless/checksum/targetcblock),
  перегенерация byte-identical по sha256, декодирование всех 24 — `all_mt_fixtures_decode`.

## Опровергнутые (не чинить)

- **SPLIT_LEVELS** — см. выше: корректная 0-based проекция C; `split_plan.rs:174-195`, `strategy/mod.rs:18-43`.
- **Huffman-tree паника** — см. выше: `fse_decode.rs:52-61`, execution-проба.
- **LDM `next_to_update` не продвигается** — Fast/DFast так же в C; избыточное заполнение.
- **RayonExecutor блокирующий / `with_rayon` без `custom_executor`** — корректность ок; только chunking/perf.

## Convention-only

- [x] `pub mod compressor`/`decompressor` в `src/bulk/mod.rs:3-4` — zstd-rs приватные (`bulk/mod.rs:7-8`); тесты используют путь `rustdz::bulk::decompressor::Decompressor`. Исправлено в 11.6.1 (`docs/11.6-convention.md`): модули приватные, re-export `rustdz::bulk::{Compressor, Decompressor}` сохранён, 2 теста переведены на re-export.
- [x] `debug_assert!` в продуктивном коде — единственный экземпляр `src/compress/strategy/btopt_price.rs:322`
  (`debug_assert!(match_length >= MINMATCH)`); `docs/conventions.md:22` запрещает. Исправлено в 11.6.1: `saturating_sub` вместо guard.
- [x] Stale комментарии: `greedy.rs:5-11,612`, `lazy.rs:323-326`, `lazy2.rs:454-457` утверждают, что row-модуль
  не портирован / `INTENTIONALLY fails to compile` — `greedy_row.rs`/`lazy_row.rs` существуют и используются.
  `btopt_price.rs:18-21` — частично: `ZSTD_newRep`/`_shortestPath` теперь в `btopt_sequences/{opt,emit}.rs`. Исправлено в 11.6.1.
- [x] Тест-конвенции: `is_empty`/`is_err` вместо `assert_eq!(x, [])`/`assert_matches!` (50 мест в `tests/`, напр.
  `tests/empty_frame_roundtrip.rs`, `tests/async_parallel_stress.rs`); `assert_matches!` без `e.to_string() == ...`. Частично исправлено в 11.6.1 (representative set: 5 `is_empty`, 9 `is_err`, 16 `assert_matches!` + 8 новых); осталось в `tests/`: 30 `is_err()`, 10 `is_empty()` (7 negated, 2 `bulk_parity` диагностических — `assert_eq!(failures, [])` даёт E0282/E0283, 1 control-flow), 19 `assert_matches!` без message-guard — см. Gaps в `docs/11.6-convention.md`. Закрыто Этапом 5 (`docs/13-gaps-closure-plan.md` §5.1–5.4): residual ноль, кроме 13 задокументированных `leave`-сайтов (`tests/` 7, `src/compress/` 4, `src/decompress/` 0, `src/stream/write/` 2).

## Приоритет исправления

1. `params.rs` dict_size/unknown (11.1) → LDM `apply_overrides` + dict+LDM extDict (11.3) → `lazy_row` (11.2).
2. Split minGain/RLE, `double_fast` probe, `hashSalt`, superblock (11.2).
3. MT floor, async `drain_pending`/`drain_ready_slots`/`poll_close`/`with_writer` (11.4).
4. Window-log >31, `WindowLog(0)`/`WindowLogMax(0)`, 32-bit bounds, `Decompressor::new` (11.5).
5. Неоднозначные/условные — только после подтверждения триггера.
6. Convention-only + DoD/fixtures/docs — по отдельному плану.

## DoD

- [ ] Все findings зафиксированы с вердиктами после перепроверки; исправления — не в этом документе.
- [ ] `./checks.sh` и `./coverage.sh` — exit 0 на HEAD `3b5758d`: `./coverage.sh` — exit 0
  (96.20% lines, 97.33% functions, 84.70% branches — см. Verification baseline); `./checks.sh` —
  не запускался в docs-only актуализации.
- [ ] `docs/README.md` — индекс обновлён.

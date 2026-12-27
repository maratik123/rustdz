# 12 — Refactoring review findings (перепроверка)

Статус: open (findings зафиксированы; рефакторинги — отдельная работа)

## Цель

Зафиксировать все findings refactoring-review проекта (HEAD `bfade86`), выполненного субагентами
последовательно по целям: расщепление модулей/функций/структур, макросы, дублирование, структура
модулей, дополнительные цели, dead code, `#[expect]`/`#[allow]`, идиоматичность/экосистема, bound-check.
Review — read-only; исправления не применялись. Включать только находки с вердиктами; горячие пути
(matchfinders, FSE/Huffman) — только при доказанной эквивалентности.

## Verification baseline

- `cargo check` (default, `--all-features`, `--tests`, `--benches`, `--no-default-features`) — clean
  (субагент dead code). `cargo test`/`./checks.sh` в остальных субагентах не запускался — выводы
  read-only / grep-based.
- `./checks.sh` и `./coverage.sh` — см. `docs/11-code-review.md` (exit 0 на `50caf1f`).

## 12.1 — Крупные модули / функции / структуры

Функций >150 строк **нет** (макс. 117 — `compress_sub_block_literal`). Проблема — логическое расщепление модулей.

### HIGH

- [x] `src/compress/block/superblock.rs` (1820) → `superblock/{mod, estimate, encode, target_cblock, entropy, tests}.rs`.
- [x] `src/compress/mt.rs` (1722) → `mt/{mod, options, jobs, ldm, dispatch, encode, tests}.rs`.
- [x] `src/compress/block/mod.rs` (1488) → `block/{header, dispatch, literals, encode}.rs`.
- [x] `src/stream/write/mod.rs` (1245) → `write/{wrappers, encoder, decoder, parallel}.rs` (высокий риск публичного API; `cfg(feature = "parallel")` ветвления сохранить).
- [x] `src/dict/mod.rs` (1012) → `dict/{prepared, training, stats, entropy}.rs` (высокий риск публичного API).
- [x] `src/compress/frame.rs` (1359) → `frame/{settings, block_loop, core, tests}.rs`.

### MEDIUM

- [x] `src/compress/strategy/double_fast.rs` (1141) → `double_fast/{hash, match_search, run, tests}.rs`.
- [x] `src/compress/sequences/mod.rs` (977) → `sequences/{seq_store, entropy, encode}.rs`.
- [x] `src/compress/split.rs` (1447) → `split/{estimate, encode, tests}.rs` (сначала тесты).
- [x] `src/bulk/compressor.rs` (1417) → `compressor/{config, compress, tests}.rs` (сначала тесты).
- [x] `src/stream/async_io/mod.rs` (939) → `async_io/{encoder, dispatch, decoder}.rs`.
- [x] `src/decompress/huffman.rs` (954) → `huffman/{decoder, bit_reader, stream, tests}.rs`.
- [x] `src/compress/strategy/btopt_sequences/mod.rs` (976) → `btopt_sequences/{entry, opt, emit}.rs`.
- [x] `src/compress/fse.rs` (851) → `fse/{table, encode, tests}.rs`.

### LOW

- [x] `src/decompress/fse.rs` (883) → `fse/{decoder, ncount, tests}.rs`.
- [x] `src/compress/strategy/btopt_finder.rs` (892) — только тесты; логическое расщепление рискованно (shared `BtOptFinder`/`MatchSearchCtx`).
- [x] `src/compress/ldm/block.rs` (870) → `block/{mod, fill, dispatch, tests}.rs`.
- [x] `src/compress/strategy/btopt_price.rs` (845), `src/compress/strategy/btlazy2.rs` (817) — опционально.

### Проверено — не расщеплять

`params.rs`, `stream/mod.rs`, `decompress/sequences.rs`, `strategy/{greedy, greedy_row, lazy2, fast, lazy}.rs`,
`decompress/compressed/mod.rs` (только тесты), `bulk/decompressor.rs` (только тесты), `parallel/queue.rs`,
`compress/{ldm/{generate, hash}, huffman/{tree, encode}}`, `stream/read/mod.rs`, `stream/sync_parallel.rs`,
`workspace.rs`, `error.rs`, `lib.rs`, `parameters.rs`, `write_buf.rs`, `common.rs`, `cancel.rs`, `frame_toggles.rs`,
`format/*`.

## 12.2 — Макросы → трейты / функции / лямбды

13 сайтов, 7 макросов:

- [ ] `encoder_set_parameter_method!` (`src/stream/mod.rs:502`) — **KEEP** (trait не убирает 18 полей borrow).
- [x] `encoder_toggle_methods!` (`src/stream/mod.rs:549`) — **REPLACE**: plain duplication 7 one-liners.
- [x] `encoder_window_log_max_method!` (`src/stream/mod.rs:598`) — **REPLACE**: 3 строки на вызов.
- [x] `do_finish!` (`src/stream/write/mod.rs:53`) — **REPLACE**: дублирование 5 строк.
- [x] `drain_pending_or_return!` (`src/stream/async_io/mod.rs:392`) — **REPLACE**: дублирование 3-line match.
- [ ] `pin_project!` (внешний) — **KEEP** (безопасная pin-проекция без `unsafe`).
- [ ] `cfg_select!` — `common.rs`, `btopt_finder.rs`, `double_fast.rs`: **KEEP ×3** (hot-path, compile-time); `async_io/mod.rs:346`: **REPLACE** `#[cfg]`-дублированием.

## 12.3 — Дублирование кода / типов / констант

### P1

- [x] `set_parameter` в `bulk/compressor.rs:440-541` и `bulk/decompressor.rs:224-262` дублирует `apply_cparam`/`apply_dparam` (`stream/mod.rs:61-148, 153-199`). Caveat: bulk `WindowLog` отклоняет 1..=9, stream — нет (решение о семантике — до унификации).
- [x] `dict_prefix` в `compress/frame.rs:145` и `decompress/frame/mod.rs:173` — один `dict_prefix(&DictState)` в `dict/mod.rs`.
- [x] `cycle_log` дублируется в `compress/params.rs:258` и `compress/mt.rs:73` — один `pub(crate) fn` в `params.rs`.
- [x] `lazy2_prepare` (`strategy/lazy2.rs:51-107`) дублирует `init_segment` (`strategy/greedy.rs:142-208`) — использовать `init_segment`.
- [x] Dispatch `row_dispatch`/`run_column_segment` (`block/mod.rs:454-557`) и `ldm/block.rs:455-527` — общие `dispatch_row_segment`/`dispatch_column_segment`.
- [x] Константы: `BLOCKSIZE_MAX=131072` (9+ сайтов), `WINDOWLOG_MIN/MAX`, `HASH_READ_SIZE=8`, `K_SEARCH_STRENGTH`, `ZSTD_OPT_NUM`, `WINDOW_START_INDEX`, `FSE_*_TABLELOG` — в `src/consts.rs` / `strategy/common.rs`.

### P2

- [x] `hash_ptr`/`hash_long`/`hash_small` (`hash_table.rs:6-79`) — единый `hash_value_from_le`; `ne32/ne64` → `common::read_*`.
- [x] `confirm_entropy_state` для plain/split/superblock (только `prev_huf`/`fse` + demotion; решения — отдельно).
- [x] `CDict`/`DDict` конструкторы (`dict/mod.rs:160-320`) → `make_dict_inner`.
- [x] Колонки `greedy`/`lazy`/`lazy2` — единый `column_lazy_sequences(depth)` (C `ZSTD_compressBlock_lazy_generic(depth)`).

### Не сливать

Row vs column, fast vs dfast, encode/decode, `btlazy2` vs `lazy2` — разные алгоритмы/таблицы.

## 12.4 — Структура модулей (размещение компонентов)

### HIGH

- [x] `Strategy` (`compress/strategy/mod.rs:24`) → **вверх** в `src/parameters.rs`.
- [x] `compress/match_common.rs` → **вниз** в `compress/strategy/common.rs`.
- [x] Shared helpers из `strategy/greedy.rs` (`K_*`, `gain`, `lazy_repcode_at`, `backtrack_offset_match`, `ColumnState`, `write_back`) → `strategy/common.rs`.

### MEDIUM

- [x] `dict_prefix` + `DictState`/`validate` → новый `src/dict/state.rs`; `from_*`/`train_from_iter` → `src/dict/train.rs` (косметика).
- [x] Row-core (`RowCtx`, `init_row_segment`, `hash_ptr_salted`, `ROW_*`) → новый `src/compress/strategy/row.rs`.

### LOW

- [x] `src/consts.rs` → `src/compress/consts.rs`; `match_finding.rs` → `block/match_finding.rs`; `sequences/entropy.rs`; `LdmOverrides` → `ldm/mod.rs`.

### Проверено — размещение естественное

`lib.rs`, `error.rs`, `cancel.rs`, `write_buf.rs`, `common.rs`, `frame_toggles.rs`, `parameters.rs`,
`bulk/*`, `compress/{frame, fse, hash_table, histogram, huffman/*, ldm/*, params, split*}`,
`decompress/*`, `format/*`, `parallel/*`, `stream/*`, `dict/` (кроме `DictState`/`validate`),
`test_util.rs`, `compress/parity_fixtures.rs`. `workspace.rs` — не расщеплять (shared zero-allocation architecture).

## 12.5 — Дополнительные цели

- [x] **Feature-gated дублирование:** конструкторы `stream/write` — 4 пары `cfg` (только `Ok(...)` vs нет); `async_io` `build`/`dispatch_full_chunk`; `mt_encode` — две сигнатуры. Унификация конструкторов — low risk; полная унификация `Encoder` state — invasive (`enum Mode`). — done / KEEP (12.5.3 audit): macros removed in 11.4.6 (`9306716`), `write` split in 11.4.9a (`2dbe078`), `Mode` enum + single `new_state` in 11.4.9b (`722c138`); async `dispatch_full_chunk` is one definition with cfg branches inside and `build` shares `assemble()` (11.4.8, `ee3b289`); `mt_encode` / async `build` cfg variants KEEP (different cancel/executor/`QueueType` types per build, preserved in 11.4.7 `b476657`).
- [x] **Dispatch стратегии:** `row_input`/`column_input` helpers для `block/mod.rs` и `ldm/block.rs` — medium; trait-dispatch — low. — done in 12.1.6 (`1559e84`): shared `dispatch_row_segment`/`dispatch_column_segment` in `block/dispatch.rs`, used by both `block` and `ldm/block/dispatch.rs`; `row_input`/`column_input` names not introduced (superseded).
- [x] **Workspace:** `ensure_table_size` (9 сайтов), `clear_slot_buffers` (`queue.rs` — 2 сайта); `FrameShared` в `CompressWorkspace` — **не делать** (per-frame state). — done / KEEP (12.5.1, `86ecd69`): `ensure_table_size` (16 sites) and `clear_slot_buffers` (2 sites) unified; `FrameShared` → `CompressWorkspace` KEEP (per-frame state).
- [x] **Hot-path allocations:** `decompress/frame/mod.rs:364-365` `window.to_vec()` — добавить `window: Vec<u8>` в `DecompressWorkspace` (high); `mt.rs:722-727` `Arc<[u8]>` — intentional, не трогать. — done / KEEP: `window.to_vec()` removed in 11.5.5b (`c43619f`) via `DecompressWorkspace.window`; `Arc<[u8]>` in `mt/dispatch.rs` KEEP (one per frame, custom executors only).
- [x] **Parse/write симметрия:** `header/{parse,write}.rs` — общие `decode/encode_window_descriptor`, `dict_id_code`/`write_dict_id`/`parse_dict_id`; `content_size` — `fcs_kind_for`. — done in 11.5.5a (`f337fbb`): shared `format/header/common.rs` and single `fcs_kind_for`.
- [x] **Public surface:** утечек нет (широкая `decompress/*` — intentional parity); только `pub(crate)` на полях `workspace.rs`/`frame.rs`. — done in 12.5.2 (`2d4c468`): 88 field demotions to `pub(crate)`; no reachable leaks found.
- [ ] **Error:** `error.rs` централизован; `map_err` идиоматичен, не трогать. — KEEP verdict (12.5.3 audit): centralized, `map_err` idiomatic; checkbox left open as a KEEP verdict, not an open gap.

## 12.6 — Dead code

- [x] **HIGH:** `compress/split.rs:496-502` — `section.size == 0`/`== 1` мёртвые ветки (`EncodedLiteralSection.size` всегда ≥2; `data[0]` при size==1 был бы unsafe). — fixed in 11.3.2 (`ce8430a`), re-verified in 12.6.
- [x] **MEDIUM:** `Error::NotYetImplemented` (`error.rs:55`) — никогда не конструируется в продуктивном коде; решение — API (сохранить как intentional parity или удалить + правки docs). — KEEP by owner decision (verdict, not removal; verified never constructed in product code in 12.6).
- [x] **LOW:** dead locals (`block/mod.rs:691-692`, `superblock.rs:878`), пустой `if` (`superblock.rs:868`), `Decompressor::with_owned_dictionary` без call site и теста, `release_slot` stub в `not(parallel)`. — dead locals and empty `if` removed in 12.6; `with_owned_dictionary` already tested in 11.5.4; `release_slot` stub kept (load-bearing for the shared call site, documented in 12.6).
- [x] `unreachable!` — все 17 сайтов guarded у вызывающих (проверено). — re-verified in 12.6: 16 sites, all with reason strings.

## 12.7 — `#[expect]` / `#[allow]`

Всего 97 атрибутов (91 `#[expect]` в `src/`, 4 `#![allow]` в `tests/`), ~89 — `cast_possible_truncation`, все с reason.

- [x] **Убрать без риска (12 тест-only):** `ldm/tests.rs`, `btopt_sequences/tests.rs`, `decompress/literals.rs`, `stream/write/tests.rs`, `port_zstd_rs_stream.rs` (`try_from().unwrap()` в тестах). — done in 12.7 (`docs/12.7-expect-allow.md`); all 12 replaced, `% 256` where the original `as` truncated modulo 256.
- [x] **Тривиально (2):** `btopt_price.rs:252` (`53`), `btopt_sequences/mod.rs:837` (`4095`). — done in 12.7: literals `53` / `4095` in `btopt_price/mod.rs` / `btopt_sequences/opt.rs`.
- [x] **Условно:** `sequences/mod.rs` `highbit32_u8` (проверка `const TryFrom` на rust 1.100); `fse.rs` `min_table_log`/`optimal_table_log` → `u32` (частичный выигрыш). — decided in 12.7: FSE inputs `usize` → `u32` done (3 `#[expect]` removed, internal callers only); `highbit32` KEEP — `const TryFrom` is unstable on rustc 1.100.1 (verified `E0658`), `seq_store.rs` casts stay.
- [ ] **KEEP — всё остальное:** bounded `u32`-цепочки в hot-path, `FrameToggles` bools, `inline_modules` в parity-fixtures, `dead_code`/`similar_names` в тестах. — verdict documented in `docs/12.7-expect-allow.md` (kept, not removed; checkbox left open as a KEEP verdict).

## 12.8 — Идиоматичность / экосистема

Hot-path manual loops (matchfinders, FSE/Huffman, `count_match`, `histogram`) — осознанно оставить. XXH, endian helpers, `tinyvec`, `rayon`/`atomic-waker`, `HashMap` — уже идиоматично / алгоритм требует ручных таблиц.

Cold-path (medium-low):

- [x] Push-loops → `collect()` (`superblock.rs:913`, `split.rs:298`). — done in 12.8.1 (`docs/12.8-idiomatic.md`): `superblock/encode.rs` `codes_from_seqs`, `split/estimate.rs` `estimate_sequences`.
- [x] Range-check `x < min || x > max` → `!(min..=max).contains(&x)` (`parameters.rs:106`). — done in 12.8.1: `parameters.rs` `validate_cparam_bounds` (dropped `const` — `contains` not const-stable on rustc 1.100.1).
- [x] `literal_offsets` → `scan` (`split.rs:364`). — done in 12.8.1: `split/estimate.rs` `literal_offsets`.
- [x] `dict/mod.rs:32-38` — `first_chunk` вместо ручного `[dict[0..3]]`. — already done before 12.8.1 (verified in 12.8.1): `dict/state.rs` `validate` uses `split_first_chunk` + `as_chunks`.
- [x] `is_rle` → `.all()` (`superblock.rs:948-958`); `mt.rs:459-465` job loop → `step_by`. — done in 12.8.1: `superblock/encode.rs` `is_rle`, `mt/jobs.rs` `build_mt_jobs`.

## 12.9 — Bound-check: явные, implicit, slice+index, ctx, циклы

### High — убрать проверку

- [x] `dict/mod.rs:32-39` `validate`: `split_first_chunk::<8>()` вместо `len >= 4` + `dict[0..3]`.
- [x] `decompress/compressed/mod.rs:26-61` `parse_sequences_header`: pattern-match `&[b0]`, `&[b0, b1, modes, ..]` вместо 4 проверок.
- [x] `dict/mod.rs:92-105` `validate_full_header`: `split_first_chunk::<12>()` + `as_chunks::<4>()`.
- [x] `decompress/frame/mod.rs:43-53, 100-111, 173-179`: `first_chunk`/`split_at_checked` вместо `len()` + `bytes[0..3]`.
- [x] `decompress/huffman.rs:154-160` `StreamBitReader::new`: `last_chunk::<8>()`.
- [x] `double_fast.rs:217-224` `extend_backward`: `d >= 8` ⇒ прямые `&data[ip_e-8..ip_e]` (implicit check исчезает).
- [x] Циклы: `dict/mod.rs:96, 497, 535` — `split_first_chunk`/`windows()`; `split_plan.rs:69` — `windows().step_by()`; `fse_decode.rs:42`, `huffman/encode.rs:123` — `as_chunks::<2>()`.

### Medium

- [x] `fse_decode.rs:30-56`: `split_at_checked` (проверка переносится, не исчезает; `ncount_consumed <= i_size` — unverified).
- [x] `frame/mod.rs:532-594` `total_decompressed_size`/`upper_bound`: invariant `len <= rest.len()` — unverified.
- [x] `huffman.rs:326-357` `decode_stream_4`: drop только `len() < 10` (не `checked_add` без доказательства).

### Slice+index / ctx

- [x] `hash_ptr` — exemplar (caller режет `&data[pos..]`); `fast.rs:18-20` `hash_at` — удалить wrapper.
- [x] `BlockWork` (`frame.rs:215`): drop `data`, использовать `window[prefix_len+sub_start..]`.
- [x] `SplitBlockInput` (`split.rs:478`): `data: &frame[block_start..block_end]`, drop `block_start/end`.
- [ ] Hot-path ctx (`FastSegmentInput`, `RowCtx`, `NCountState`, `StreamBitReader` и др.) — **keep index** (абсолютная позиция нужна для hash-таблиц).

### Keep (hot)

Matchfinders, `count_match`, `read_ne32`, `longest_match`, FSE/Huffman decode (`NCountState.ip/iend`, `decode_stream_4 checked_add`), `literals.rs copy_match`, `superblock MultiState`, `params.rs` clamping.

## DoD

- [ ] Все findings зафиксированы с вердиктами; рефакторинги — не в этом документе.
- [ ] `docs/README.md` — индекс обновлён.

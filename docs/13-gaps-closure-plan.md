# 13 — План закрытия gaps

Status: done (Этап 7 — финальный аудит завершён на HEAD `4457cc0`; batch 11.3 НЕ закрыт — см. §7: residual gaps остаются)

Scope: все gaps, оставшиеся после закрытия §11.1–§11.6 и §12.1–§12.9 (HEAD `02d192a`): пять пунктов финального отчёта оркестрации + пункты A1–A8, не вошедшие в отчёт, + актуализация доки. Не входит: KEEP-вердикты §12.2/§12.5/§12.6/§12.9, experimental gating и panic-версии dict-конструкторов (deliberate divergences).

## Принципы

- Субагенты **строго последовательно**, никогда параллельно; каждый коммитит свою работу; push — только по явному разрешению владельца.
- TDD: тест/фикстура сначала, затем реализация. После каждой партии — `./checks.sh` (exit 0).
- Доки обновляются в той же партии, что и код; §11.2 отмечается только в финальном аудите.
- Gated-пункты: probe сначала, код — только при подтверждённой дивергенции.

## Классификация

| Категория | Пункты |
|---|---|
| Закрываем кодом/доказательством | double_fast probe (proof), superblock `write_entropy`, DFast attachDict goldens, `dispatch_full_chunk`, `<= JOBSIZE_MIN` + stream MT, convention-only, ambiguous (unit-симуляция), MT-генератор, DoD upstream, `last_count_size` guard (§4.3: триггер найден, фикс `565f663`) |
| Закрываем как «доказано недостижимо / дивергенция» | Partition RLE, MT LIFO |
| Gated: probe → код только при дивергенции | CDict `hashSalt = 0` (row), `seed_prefix` LDM fill |
| Не закрываем (deferred / KEEP) | `highbit32` (const `TryFrom` нестабилен), §12.2/§12.5/§12.6/§12.9 KEEP, experimental gating, panic-версии dict |

Решения владельца (зафиксированы до плана): bugs перед refactoring; partition RLE — sweep → формальный аргумент; MT LIFO — принять детерминистическую job-index модель как документированную дивергенцию (golden только `nbWorkers=1`); `<= JOBSIZE_MIN` + stream `Encoder` MT — оба; convention-only остаток — все, с верификацией; неоднозначные — unit-симуляция + аудит.

## Пункт 0 — `rust-version` 1.100 → 1.101 (первый, до всего остального)

Статус: done

`Cargo.toml` поднят до `1.101` (коммит `1cf7f31`, без проверок по решению владельца). Перед любыми другими этапами:

1. Запустить `./checks.sh` на HEAD `1cf7f31` и зафиксировать все падения.
2. Поправить все проблемы, вызванные bump'ом (новые clippy/линт-поведения, изменения семантики/стабильности, `const TryFrom` — пере-проверить `highbit32` в `src/compress/sequences/seq_store.rs`: если на 1.101 стал стабилен, deferred-пункт §12.7 закрывается кодом).
3. Каждая правка — отдельный коммит после `./checks.sh` exit 0. Этап считается закрытым только при зелёном `./checks.sh` на новом toolchain.

Закрытие: исправления clippy 1.101 — `b5d5ea7`, `7c01963`; правило о фикстурах только в `tests/data/` — `dbb1931`; коммит фикстур `probe_repeat_pattern` (`probe2-dfast-w17-{8192,16384,32768}-noldm.zst` в `tests/data/audit/`, генератор — `tests/data/scripts/generate-11.3.6c.sh`) — `b6ff5bc`. `./checks.sh` на дереве коммита `b6ff5bc` — exit 0 (включая `cargo test --test probe_11_3_8_4`).

## Этап 0 — актуализация доки (docs-only, до кода)

Статус: done (актуализация на базе HEAD `19d6f95`; fixing-коммиты — в `docs/11.3-strategies-split.md`).

Цель: убрать «призраки», чтобы субагенты не гоняли за stale-утверждениями.

- `docs/README.md:9` — Phase 10: убрать «2 open items», статус уже `done` в `:34` (`docs/10-split-path-parity.md:3`).
- `docs/11.3-strategies-split.md` — пометить `superseded/fixed` с коммитами: 11.3.1 (lazy_row golden 11.3.6c), 11.3.2 (split golden 11.3.6c), 11.3.3 (probe уже получает реальные `prev_huf`/`prev_fse` — `src/compress/block/dispatch.rs:226-227`, `src/compress/ldm/block/dispatch.rs:78`), 11.3.4 (hashSalt within job), 11.3.5 (superblock unit), 11.3.7.2 (plain-path bypass `dict_window_sequences` удалён в 11.3.8.2), 11.3.7.4 case 2 (fixed в 11.3.8.1).
- `docs/11-code-review.md` DoD — HEAD `50caf1f` устарел: актуализировать на текущий HEAD.

## Этап 1 — дешёвые доказательства (без/мало кода)

### 1.1 `double_fast` probe — frame-level proof

Статус: done

Аудит сначала: все `DoubleFastSegmentInput` (`src/compress/block/dispatch.rs:212`, `src/compress/ldm/block/dispatch.rs:78`) обязаны передавать `shared.prev_huf` / `&shared.fse`; если где-то `None`/`default` — TDD-фикс. Затем golden: первый блок строит Huffman `Check`, второй — marginal (500 байт + repeat match), третий блок делает историю наблюдаемой. Тест `double_fast_carried_entropy_history_byte_exact` в `tests/golden_11_3_6c.rs`, генератор — `tests/data/scripts/generate-11.3.6c.sh`.

Закрытие: аудит — оба production-сайта передают реальные `shared.prev_huf` / `&shared.fse` (`src/compress/block/dispatch.rs:226-227`, `src/compress/ldm/block/dispatch.rs:92-93`); `None`/`default` только в unit-хелперах first-block/single-block (`src/compress/strategy/double_fast/tests.rs`), фикс не потребовался. Golden: три блока по 1024 байта (W10, L3, DFast) — блок 1 (все 256 значений + 1/5 'A') строит Huffman `Check`, блок 2 (1/9 'A', один plain match offset 400) marginal: probe section 994 (compressed, с carried) vs 1021 (raw, `None`/`default`), блок 3 — repcode на offset 400. Фикстура `tests/data/audit/double-fast-carried-history-w10.zst` (sha256 `6247a75e4f8fadc332858e90935be5bb0016fc8e0ec8b4aa580c208747d52dd4`). Чувствительность проверена временно (не закоммичено): замена обоих dispatch-сайтов на `None`/`FseEntropy::default()` даёт 3033 байта вместо golden 3009 — тест падает. Коммит `7cd2270`; `./checks.sh` — exit 0.

### 1.2 `superblock write_entropy=true` — bounded search → unit-proof

Статус: done

Unit-тест уже есть (`src/compress/block/superblock/tests.rs:404`). Ограниченный поиск frame-level edge `op - seqHead == 4` (target_cblock_size × уровни 1/3/9 × малые inputs). Если найден — golden. Если нет — закрытие структурным аргументом: guard — единственный `dst.len() - seq_head_pos < 4` после записи tables+bitstream (`src/compress/block/superblock/encode.rs:203-229`); `write_entropy` меняет только префикс. Фиксируем как unit-proven + граница поиска.

Закрытие: edge найден на frame-level — golden, без изменения продукта. Поиск: instrumented C (`target/probe-13-1.2/`, `SBSEQ` print в `ZSTD_compressSubBlock_sequences`, только `writeEntropy=1`), 1800 frames: 10 семейств inputs (repeat, run `'A'`, `AB`, `ABCD`, det-64/256, text, rng, half-repeat+half-`'A'`, prefix16+`pqrs`) × размеры 16/32/64/128/256/512/1024/2048/4096/8192 × уровни 1/3/9 × `targetCBlockSize` 1024/1340/2048/4096/8192/16384. 1362 вызова `write_entropy=true`, 246 с `op - seqHead == 4` (все: `nbSeq=1`, `fseTablesSize=0`, `bitstream=3`, `lastCount=0`; 41 distinct family/size/level, `op < 4` — 0). Выбран простейший: 16×`'A'`, L3, target 1024. Фикстура `tests/data/audit/superblock-write-entropy-seqhead4-l3.zst` (sha256 `85c65d06ca67bcd472437c1daf5868b5dc00e3437c5d075f64705c80ac599b93`, 17 байт: literals `AA`, `nbSeq=1`, `seqHead=0x00` Basic/Basic/Basic, bitstream 3 байта); генератор — `tests/data/scripts/generate-13-1.2.sh`; тест `superblock_write_entropy_seqhead_plus_4_byte_exact` в `tests/golden_13_1_2.rs`. Чувствительность проверена временно (не закоммичено): `dst.len() - seq_head_pos < 4` → `<= 4` даёт raw-блок 25 байт вместо golden 17 — тест падает. Коммит `4d68a75`; `./checks.sh` — exit 0.

### 1.3 DFast `attachDict` — committed goldens

Статус: done

Расширить `tests/data/scripts/generate-11.3.6c.sh`: dict 4096, input 6144 (< DFast cutoff 16 KiB → attach), LDM on/off, W17. Тест `dict_dfast_6144_byte_exact` (зеркало `dict_opt_6144_noldm_byte_exact` в `tests/golden_11_3_6c.rs:751`). Scratch-goldens из `tests/probe_11_3_8_4.rs` перевести в committed fixtures.

Закрытие: фикстуры `tests/data/audit/dict-dfast-w17-6144-noldm.zst` и `tests/data/audit/dict-dfast-w17-6144-ldm.zst` (оба 2069 байт, sha256 `e6282ba07f4f908c5bf8345aad8f050686f27358719858c816eaa9808d5a6743` — LDM on/off дают одинаковые C-байты на этом входе; Rust byte-exact для обоих). Вход зеркалит `dict_opt_6144`: dict 4096 deterministic (seed 0x5EED), input = `fill_rng` seed 1 (1024) + dict + `fill_rng` seed 2 (1024) = 6144, L3/W17, DFast. Генератор — `tests/data/scripts/generate-11.3.6c.sh` (перегенерация остальных фикстур не изменила их байты); тест `dict_dfast_6144_byte_exact` в `tests/golden_11_3_6c.rs` (TDD: сначала падал на отсутствующих фикстурах). Остатков scratch-goldens в `tests/probe_11_3_8_4.rs` нет: в файле только `probe_repeat_pattern`, его 3 фикстуры уже committed (`b6ff5bc`); остальные probe были target-only и в файле не сохранились. Коммит `41aead9`; `./checks.sh` — exit 0.

### 1.4 `dispatch_full_chunk` suppression

Статус: done

Вынести `not(parallel)` в отдельный `dispatch_full_chunk_sync(inner, cancel, state, room, buf)` (без `queue`/`cx`); parallel-версия сохраняет `queue.poll_free_slot`. Проверка feature matrix (`--features async`, `parallel`, `async+parallel`, no-default).

Закрытие: `dispatch_full_chunk` теперь только `#[cfg(feature = "parallel")]` (тело без изменений: `queue.poll_free_slot` → `drain_ready_slots` → `dispatch_chunk`); `not(parallel)` вынесен в `dispatch_full_chunk_sync(_inner, cancel, state, room, buf)` (`src/stream/async_io/dispatch.rs:232-245`) — `let _ = (&inner, &queue, &cx)` удалён, `inner` помечен `_inner` (кодирование пишет в `state.output_pending`, не в inner writer). `accumulate_chunk` вызывает обе версии через cfg-ветвление в `dispatch_result` (строки 278-282); тела обеих веток перенесены дословно, поведение не изменилось. Feature matrix: `cargo check --all-targets` для `async`, `parallel`, `async+parallel`, no-default и all-features — все OK; targeted `cargo test --features async --lib async_io` (16 passed) и `--features "async parallel"` (31 passed). Коммит `0307aa0`; `./checks.sh` — exit 0.

## Этап 2 — MT persistence (решения владельца: оба)

### 2.1 Bulk `<= JOBSIZE_MIN`

Статус: done

`src/compress/mt/options.rs` `compress_mt_single_job` — persistent single-thread workspace `Compressor` (`row_hash_salt`/`row_hash_salt_entropy`), не fresh. TDD: второй `compress()` маленького input (<512 KiB) через MT — salt продвигается.

Закрытие: `compress_mt_single_job_with_workspace` переиспользует `Compressor.workspace` в `<= JOBSIZE_MIN` делегировании (C: `nbWorkers` обнуляется, plain path на основном `CCtx` — `zstd_compress.c:6422-6452`); `Compressor::mt_compress` теперь `&mut self` и пробрасывает `&mut self.workspace` через `mt_encode_with_pool` (обе cfg-версии); `encode_frame_with_settings_with_workspace` вынесен из `encode_frame_with_settings` (`clear()` сохраняет соль). Большие inputs по-прежнему идут через multi-job `salt_pool`. Тест `second_mt_compress_small_on_same_compressor_advances_workspace_row_hash_salt` (`src/bulk/compressor/tests.rs`): TDD — падал на `workspace.row_hash_salt == 0`; после фикса первый кадр `FIRST_HASH_SALT`, второй — `advance_hash_salt(FIRST_HASH_SALT, entropy_after_first)`, первый кадр byte-identical fresh-`Compressor` (байтового различия на этом входе нет — матчи не экспонируют соль, как и в single-thread тесте). Коммит `6864ce5`; `cargo test --lib mt` (34 passed), `--features parallel mt` (35), `--features "parallel rayon" second_mt_compress` (3); `./checks.sh` — exit 0.

### 2.2 Stream `Encoder` MT reuse

Статус: done

Persist `MtSaltPool` в `Mode::Parallel` state (`src/stream/write/parallel.rs`), `mt_encode` — через pool, как bulk. TDD: два `finish()` на одном `Encoder`, golden second frame `nbWorkers=1`.

Закрытие: `Mode::Parallel` теперь владеет `mt_salt_pool: Arc<MtSaltPool>` и `mt_workspace: CompressWorkspace` (инициализируются в `encoder_base`, `build_parallel`, `new_state`); `emit_final_frame` вызывает `mt_encode_with_pool` с persistent pool/workspace вместо fresh `mt_encode` (parallel-вариант `mt_encode` удалён, non-`parallel` `Mode::Single` — вне scope 2.2, по-прежнему fresh). TDD: сначала тест падал на отсутствии поля `mt_salt_pool`; после фикса `encoder_multithread_second_frame_advances_mt_salt_pool` (`src/stream/write/tests.rs`) — `flush()` + `do_finish()` на одном `Encoder` (600000 байт, L5/W17/Greedy, `nbWorkers=1`, один job): pool entry `FIRST_HASH_SALT` → `advance_hash_salt(FIRST_HASH_SALT, entropy_after_first)`, первый кадр byte-identical fresh-`Encoder`; `encoder_multithread_second_small_frame_advances_mt_workspace_row_hash_salt` — `<= JOBSIZE_MIN` через persistent `mt_workspace`. Golden second frame `nbWorkers=1`: фикстура `tests/data/audit/stream-mt-second-l5-w17-greedy-t1.zst` (4562 байта, sha256 `7a340859df740af57e2be84c7f3b49122888d6041a5bf61a27ef290dc19b1b4a`) из двух `ZSTD_e_end` на одном `CCtx` (первый — repeating text, второй — deterministic fill seed 0x5EED), генератор — `tests/data/scripts/generate-13-2.2.sh`; тест `stream_mt_second_frame_nb_workers_1_byte_exact` в `tests/golden_13_2_2.rs` — byte-exact. Чувствительность: байты этого входа не экспонируют соль (fresh-`Encoder` даёт те же байты второго кадра, проверено на repeating/deterministic/word входах), поэтому продвижение соли pinned именно state-ассершнами выше, как в 2.1. Коммит `e31af4b`; targeted `cargo test --features parallel --lib encoder_multithread` (6), `--features "async parallel"` (6), `--features "parallel rayon" encoder_multithread_second` (2), golden в `parallel`/`async+parallel`; `./checks.sh` — exit 0.

### 2.3 MT LIFO — документация дивергенции

Статус: done

`docs/rfc-amendments.md` + `docs/11.3-strategies-split.md` §11.3.8.5: первый кадр детерминирован; второй — race-dependent в C (`ZSTDMT_getCCtx` LIFO), Rust — детерминированный job-index. Golden только `nbWorkers=1`.

Закрытие: факты проверены в C-референсе (`zstdmt_compress.c:380-402` пул capped `totalCCtx=nbWorkers`, `:435-447` `getCCtx` поп `cctxs[avail--]` — LIFO, `:450-464` `releaseCCtx` append `cctxs[avail++]` с cap; `zstd_compress.c:2082, 2029-2031` advance только для row greedy/lazy/lazy2, `zstd_lazy.c:1259` `hashSaltEntropy` только накапливается, нигде не обнуляется; свежий `CCtx` zeroed (`:111`) → каждый первый job `FIRST_HASH_SALT` независимо от назначения). Rust: `MtSaltPool` (`src/compress/mt/encode.rs`) — job-index entries `(0,0)` для unseen. Golden `nbWorkers=1` уже существовал из 2.2 (`tests/data/audit/stream-mt-second-l5-w17-greedy-t1.zst`, sha256 `7a340859df740af57e2be84c7f3b49122888d6041a5bf61a27ef290dc19b1b4a`, тест `stream_mt_second_frame_nb_workers_1_byte_exact` в `tests/golden_13_2_2.rs` — проходит); дублирование не добавлено. Byte-exact при `nbWorkers>1` зафиксирован как недостижимый по определению в C (race LIFO), не баг Rust. Коммит `60502b2`; `./checks.sh` — docs-only, проверка diff.

## Этап 3 — Partition RLE (решения: sweep → формальный аргумент)

1. Расширенный sweep (debug-C, `target/probe-11.3.8.6/`): dict raw/prepared, LDM on/off, run 8…131072, уровни 1/3/5/9/19/22, W17/19/27, `a` у начала/середины/конца. Если `isPartition=1 && isRLE=1` — golden + тест.
   - **3.1 — sweep done, 0 found (evidence, not a proof).** Инструментация: копия `zstd-rs/zstd-safe/zstd-sys/zstd` в `target/probe-11.3.8.6/` (исходник не тронут), amalgamation через `build/single_file_libs/combine.py`, патч `zstd.c`: `PROBE_SINGLEBLOCK` после `ZSTD_entropyCompressSeqStore` (`isRLE = !isFirstBlock && cSeqsSize_pre < 25 && ZSTD_isRLE(src, srcSize)`) + `PROBE_SPLITS`/`PROBE_SPLITBLOCK`; сборка `gcc -O2`. Вход: первый блок `fill_text` seed 1 (131072), второй блок `fill_text` seed 2 (`a`) + `'A'`×`n` + `fill_text` seed 3 (`b = 131072 - n - a`); `a` = начало (0) / середина (`(131072-n)/2`) / конец (`131072-n`). Stratified grid (не полная декартовая): A — явные стратегии 7/8/9, без dict, `n` ∈ {8, 24, 100, 512, 4096, 16384, 65536, 131072} — 2376 cases; B — dict raw (`loadDictionary_advanced`, `rawContent`) / prepared (`createCDict_advanced` + `refCDict`), dict 4096 `fill_deterministic` seed `0x5EED`, явные стратегии 7/8/9, `n` ∈ {8, 512, 16384, 131072} — 2160 cases (1080 на режим); C — стратегия из уровня (без явной установки), без dict, `n` ∈ {8, 512, 16384} — 324 cases. Все: уровни 1/3/5/9/19/22 × W17/19/27 × LDM on/off. Итог: 4860 cases, 19410 `PROBE_SINGLEBLOCK`, 11828 partition (11256 first-block, 572 non-first), **`isPartition=1 && isRLE=1` — 0**, RLE-only (`isPartition=0`) — 1212 (все `nbSeq=1`, `cSeqsSize_pre=9`). Ближайшие partition: `nbSeq` ≥ 195, `cSeqsSize_pre` ≥ 404; non-first — `nbSeq` ≥ 202, `cSeqsSize_pre` ≥ 431. Ошибок компрессии / `setErr` — 0. Это только эмпирическая недостижимость в этой сетке, не доказательство.
2. Если 0 — формальный аргумент: pure run в opt-стратегиях коллапсирует в ≤1–2 sequence (`handle_large_match`/`max_ml > sufficient_len` — точное доказательство для длинных run; price-аргумент для коротких, с отделением доказательства от эмпирики); партиция ≥150 seqs (`MIN_SEQUENCES_BLOCK_SPLITTING=300`, dyadic midpoint) не может быть all-identical. Фиксировать в §11.3.8.6 + существующие unit-тесты как pinning.

**Закрытие (Этап 3 done):** 3.2 — коммит `1e89c53` (§11.3.8.6 переписан как формальный аргумент с цитатами C/Rust по строкам; pinning-тест `encode_partition_many_identical_sequences_stay_compressed_not_rle` — fabricated store с 150 sequences не берёт RLE). `./checks.sh` — exit 0 на `1e89c53`. Этап 3 закрыт; §11.2 не отмечен.

## Этап 4 — «Неоднозначные» (решения: unit-симуляция + аудит)

### 4.1 LDM `base == -2`

Статус: done

`base == -2` — только начальное значение `LdState::new(-2, …)` (`src/compress/ldm/hash.rs:430-435`): `frame_start (0) - ZSTD_WINDOW_START_INDEX (2)`, окно-относительный offset = `raw - base` = `raw + 2`. В поисковом пути `-2` не захардкожен: `generate_sequences` (`src/compress/ldm/generate.rs:206-227`) при `chunk_end_raw - base > ZSTD_CURRENT_MAX` (3500 MiB) вызывает `window_correct_overflow` + `ldm_reduce_table`, затем `window_enforce_max_dist`; `generate_sequences_internal` (`:622`) захватывает уже сдвинутый `state.base` и пробрасывает его в `process_candidate` (`new_entry` `:517`, `split_offset` `:565`) и `find_best` (`src/compress/ldm/search.rs:118-120,146` — `offset_to_raw(base, …)`). Это зеркало C (`zstd_ldm.c:354,413,446,472` — `split - base` после `ZSTD_window_correctOverflow`, `zstd_compress_internal.h:1188`).

Триггер **достижим в production**, а не недостижим: все production-вызовы — на абсолютном `block_end`/`job end` (`src/compress/ldm/block/mod.rs:144-160`, `src/compress/strategy/btopt_sequences/emit.rs:51-58`, `src/compress/mt/ldm.rs:56,78-86`), размер кадра не ограничен; `window_enforce_max_dist` двигает только `low_limit`/`dict_limit`, не `base`, а `window_log ≤ 31` (2 GiB) < `ZSTD_CURRENT_MAX`. При входе > ~3.5 GiB коррекция срабатывает неоднократно. Поэтому «`chunk_end_raw ≤ window`» — ложно; закрытие — симуляция, а не доказательство недостижимости.

Симуляция без 3.5 GiB — тест `generate_sequences_overflow_correction_uses_reduced_base_for_cross_chunk_match` (`src/compress/ldm/tests.rs`): фаза 1 заполняет таблицу при `base == -2` (chunk 4096, `0..=255` cycle); затем `base` и каждый entry offset сдвигаются на `4_000_000_000` (offset остаётся `raw - base`), `low_limit`/`dict_limit` ставятся в `correction + 2`; фаза 2 (`chunk 4096..8192`) вызывает коррекцию и должна дать ровно одну sequence `offset == 4096, lit_length == 0, match_length == 4096` (первый split чанка 2 — entry чанка 1 после `reduce_table`), `base == chunk_start - (max_dist + 2)`, limits `== chunk + 2`. Чувствительность проверена временно (не закоммичено): `split_offset` с `-2` вместо `base` даёт `offset == 0` — тест падает. Rust совпадает с C на симулированном триггере; product-фикс не потребовался.

**Закрытие:** коммит `2091215` (pinning-тест + §4.1 анализ; триггер достижим в production, недостижимость не утверждается). `./checks.sh` — exit 0 на `2091215`. §11.2 не отмечен.

### 4.2 Chunk capacity guard

Статус: done

Production-инвариант доказан в коде: capacity везде `size / min_match` — `src/compress/ldm/block/mod.rs:142` (`(src_size / min_match).max(1)`), `src/compress/strategy/btopt_sequences/emit.rs:48` (`src_size / min_match`; при `src_size < min_match` `generate_sequences_internal` (`src/compress/ldm/generate.rs:642-644`) возвращает early, push не происходит), `src/compress/mt/ldm.rs:72,85` (`job_size / min_match`, а `job_len = job_size.min(total - offset) <= job_size` — `src/compress/mt/jobs.rs:105-108`). Это зеркало C `ZSTD_ldm_getMaxNbSeq` (`zstd_ldm.c:179-182`: `maxChunkSize / minMatchLength`). Каждая sequence занимает ≥ `min_match` disjoint байт: `find_best` (`src/compress/ldm/search.rs:152-154`) требует `forward_match_length >= min_match_length`, а `process_candidate` (`src/compress/ldm/generate.rs:565,577,590`) даёт `lit_length + match_length = (split - backward - anchor_old) + (forward + backward) = new_anchor - anchor_old`, где `new_anchor = split + forward` и `split >= anchor` (`:527`). Интервалы последовательных sequences — disjoint и покрывают префикс чанка; чанки — disjoint диапазоны одного вызова `generate_sequences` (store свежий / очищенный). Следовательно, число sequences ≤ `size / min_match` (целочисленное деление) ≤ capacity: в production capacity никогда не исчерпывается, а на границе чанка исчерпание возможно только при остатке < `min_match`, где следующий чанк не порождает sequence. Внутренняя защита уже есть и совпадает с C: `process_candidate` (`src/compress/ldm/generate.rs:574-576`) — `store.seq.len() >= store.capacity` → `Err(Error::DestinationTooSmall)` до push; C `zstd_ldm.c:478-479` (`size == capacity` → `ERROR(dstSize_tooSmall)`).

Дивергенция найдена на искусственной capacity (TDD, тесты падали до фикса): условие цикла чанков C (`zstd_ldm.c:548`: `chunk < nbChunks && sequences->size < sequences->capacity`) отсутствовало в Rust, поэтому при capacity 0 и при capacity, равной числу sequences первого чанка на двух чанках, Rust давал `Err(DestinationTooSmall)`, а C — stop цикла и успех. Фикс: `break` в начале цикла `generate_sequences` при `store.seq.len() >= store.capacity` (`src/compress/ldm/generate.rs:201-203`); mid-chunk overflow по-прежнему error'ится внутренней защитой. Pinning-тесты (`src/compress/ldm/tests.rs`): `generate_sequences_overflow_errors_when_store_too_small` (capacity 1, `det_data` — 256 sequences на 64 KiB → `Err`, `len == 1`), `generate_sequences_capacity_zero_returns_ok_without_sequences` (capacity 0 → `Ok`, `len == 0`), `generate_sequences_stops_at_chunk_boundary_when_capacity_full` (capacity = число sequences первого чанка, второй чанк с большой capacity даёт больше → capped вызов `Ok`, `len` равен первому числу).

**Закрытие:** коммит `5d8c4e2` (chunk-loop guard + pinning-тесты + §4.2 анализ; production-инвариант доказан, дивергенция на искусственной capacity исправлена). `./checks.sh` — exit 0 на `5d8c4e2`. §11.2 не отмечен.

### 4.3 `last_count_size` guard (non-superblock)

Статус: done

Триггер **найден** (не `unproven`): guard достижим на уровне sequences-encoding. C `ZSTD_entropyCompressSeqStore_internal` (`zstd_compress.c:2960-2965`): `lastCountSize && lastCountSize + bitstreamSize < 4` → `return 0` (caller — raw/RLE блок, entropy tables не подтверждаются). `lastCountSize` — размер NCount-заголовка **последнего** `Compressed` таблицы в порядке LL → OF → ML (`src/compress/sequences/entropy.rs:429-431`, C `zstd_compress.c:2780,2812,2842`); superblock уже имел guard (`src/compress/block/superblock/encode.rs:224`), non-superblock (`src/compress/sequences/encode.rs:194`) его отбрасывал (`_bitstream_size`, `last_count_size` в caller не использовались).

Поиск (скрипт `target/probe-13-4.3/enumerate.py`, не коммитится): символический перебор по кодам (bitstream — функция только кодов: `LL_BITS`/`ML_BITS`/`of_bits` + FSE `encode_symbol` бит-числа), `prev = FseEntropy::default()`, преобраз — наименьший raw для кода. Семейства: A — `nb_seq` 1..16, одна не-uniform размерность (коды 0..2), остальные uniform 0, minority count 1..`nb-1` на first/last/middle; B — `nb_seq` 3..8, две размерности с одним minority (1/2, first/last), третья uniform 0; C — `nb_seq` 3..4, все размерности binary 0/1, все `2^(3·nb_seq)` назначений. Все 9 стратегий. Итог: **102384** проб, **1422** триггеров, 0 ошибок, `min(last + bitstream) = 3`; все триггеры — `last_count_size == 2` и `bitstream_size == 1` (A: 1350, C: 72, B: 0). Простейший: `nb_seq = 4`, LL/ML uniform 0, OF codes `0,0,0,1` (seqs `(0,1,3)×3, (0,2,3)`), `Lazy`+ — LL/ML RLE, OF Compressed (NCount 2), bitstream 1. Семейство D (prev `Valid` + RLE-таблицы) опущено как недостижимое: `RepeatMode::Valid` сохраняется только из dict-загруженной реальной таблицы, не из RLE (`zstd_compress_sequences.c:188,208,234`).

Дивергенция (TDD, тест падал до фикса: `written == 7`, ожидалось 0): `encode_sequences_section` возвращал `Ok((out.len(), last))` вместо `0`. Фикс: guard в `src/compress/sequences/encode.rs` (`last_count_size > 0 && last_count_size + bitstream_size < 4` → `Ok((0, last_count_size))`); `encode_sequences_tail` пробрасывает decline (`written == 0 && last_count_size > 0`) в новое поле `EncodedLiteralSection.declined`; decision-сайты — `finish_compressed` (`src/compress/block/encode.rs`), `encode_single_block`/`encode_partition` (`src/compress/split/encode.rs`), probe `finish_block` (`src/compress/strategy/double_fast/run.rs`) — эмитируют raw (RLE-проверка сохраняется перед decline, как в C). Pinning-тесты: `encode_sequences_section_last_count_guard_returns_zero` (`src/compress/sequences/tests.rs`) и `encode_compressed_body_last_count_guard_declines` (`src/compress/block/tests.rs`). Frame-level golden не добавлялся: триггер pinned на sequences-уровне (как unit-симуляция 4.1/4.2), production-достижимость matchfinder'ом отдельно не доказывалась.

**Закрытие:** коммит `565f663` (guard + plumbing + pinning-тесты). `./checks.sh` — exit 0 на `565f663`. §11.2 не отмечен.

### 4.4-note — BtLazy2 multi-block rep persistence (bug, не закрыт как этап)

Статус: bug fixed (коммит `71c5dde`); 4.4 закрыт как ported-or-N-A (см. verdict ниже), §11.2 не отмечен.

Воспроизведение (детерминированно): `datagen::mixed_data(0.5, len)` (`_p_seed` игнорируется, SplitMix64 seed `0x5EED`), `Compressor::new(level)` + явная стратегия `BtLazy2`, без dict. Порог: `len <= 655383` — OK, `len >= 655384` — corruption на уровнях 1 и 3 (уровень 5 на тех же длинах — OK); первое расхождение всегда на offset `655363` (шестой блок `655360..655384`, 24 байта после пяти полных блоков 128 KiB).

Корень: plain-путь (`plain_arm` в `src/compress/block/dispatch.rs`) на каждый блок сбрасывал `rep` в `[1, 4, 8]`, `next_to_update` в `0` и очищал hash/chain таблицы, тогда как C `matchState` персистит их между блоками. Первый sequence шестого блока — repcode, разрешаемый по истории предыдущего блока, а rustdz использовал reset-историю, поэтому декодирование давало 5 неверных байт. Split-путь не задействован (`splitter_enabled` только для `BtOpt+` при `window_log >= 17`).

Фикс (`71c5dde`): persistent `column_rep` / `column_next_to_update` в `FrameShared` (`src/compress/block/mod.rs`), инициализация как `row_rep`/`ldm_rep` из `REP_START`/`prefix_len` (`src/compress/frame/block_loop.rs`); в `plain_arm` — clamp `next_to_update` (window low limit + `+384`/`192`, как для row, вынесен в `clamp_next_to_update`), таблицы больше не очищаются (`ensure_table_size` уже персистит их); raw/RLE/declined fallback восстанавливает и column-состояние (`src/compress/block/encode.rs`, `restore_state`).

TDD: golden-тесты `btlazy2_mixed_655384_l1_byte_exact` / `btlazy2_mixed_655384_l3_byte_exact` (`tests/golden_13_4_4.rs`) с фикстурами `tests/data/audit/btlazy2-mixed-655384-{l1,l3}.zst` (генератор — `tests/data/scripts/generate-13-4.4.sh`) падали до фикса (`227389` vs `227376` на L3; L1 — аналогично) и проходят после. `./checks.sh` — exit 0.

- **Group 1 — fuzzer main-loop NEGATIVE tests: done (коммит `f5f419b`)**. Портированы в `tests/upstream_fuzzer.rs` (bulk API, зеркало `ZSTD_compressCCtx`/`ZSTD_decompress`): `compress_too_small_dest_buffer_errors_and_preserves_sentinel` (missing 1 / cSize/2 / cSize-2, `DestinationTooSmall` + end-mark `0x4DC2B1A9` за границей), `truncated_src_decompression_errors` (missing 1 / 2 / cSize/2 / cSize-2 — любая ошибка), `decompress_too_small_dst_errors_and_preserves_token` (missing 1 / len/2 / len-2, `DestinationTooSmall` + token `0xA9` + capacity-вариант `decompress`), `noisy_src_decompression_never_overflows_dst` (вставка шума с сохранением magic, уровни 1/3/5 — успех только `<= sampleSize`, end-mark `0xA9B1C3D6` сохраняется). Продукт-фикс не потребовался: bulk slice/buffer API уже возвращают `DestinationTooSmall` и не пишут за границу. `./checks.sh` — exit 0 на `f5f419b`.
  - **Bufferless streaming decompression — N-A**: сценарий `ZSTD_nextSrcSizeToDecompress`/`ZSTD_decompressContinue` (точная подача src по запросу декодера в инкрементный dst) требует публичного next-src-size/continue API, которого в rustdz нет (проверено по `src/`: нет `nextSrcSize`/`decompressContinue`/`decompressBegin`; `stream::Decoder` — eager read-all, `stream/write/decoder.rs` буферизует весь вход до `flush`). Подделка через eager `Decoder` не портируется; 4.4 overall — см. verdict ниже (done, ported-or-N-A), §11.2 не отмечен. Группы 2–4 (named unit, zstream inline, decodecorpus) не затронуты.
- **Group 2a — fuzzer named unit tests about bounds/params: done (коммит `4b9ce5f`)**. Портированы в `tests/upstream_fuzzer_bounds.rs` (публичный API, TDD — overflow-тесты падали до фикса): `compress_bound_powers_of_two_match_c_macro` (2^0..2^29 против C-макро + реальная граница), `compress_bound_at_and_above_max_input_size_errors` (`ZSTD_MAX_INPUT_SIZE` / +1), `decompress_bound_with_recorded_content_size` ("abcd" → 4), `decompress_bound_without_content_size_uses_regenerated_sizes` (пустой фрейм без FCS: rustdz 0 regenerated, не C worst-case `BLOCKSIZE_MAX`), `decompress_bound_many_flushed_frames_no_overflow` (256 flushed `a` → 256, не `nbBlocks * BLOCKSIZE_MAX`), `decompress_bound_overflow_sentinel_and_sum_cap` + `decompressed_size_sentinel_fcs_is_none` (`FUZ_writeContentSizeFrame`: sentinels/sum-cap → `None`, skippable/zero/trailing; unknown-size — rustdz regenerated 0, не C 1024 — зафиксированная дивергенция), `set_cparams_spirit_valid_then_window_log_99_rejected` (уровень 1 валиден, `WindowLog(99)` → `InvalidArgument`), `target_cblock_size_dst_capacity_never_writes_past_capacity` (level 1, target 1340, все capacity 0..=bound: sentinel `0xA5` сохраняется, `DestinationTooSmall` при `capacity < bound`, round-trip при успехе). Продукт-фикс: `upper_bound`/`total_decompressed_size`/`decompressed_size` отклоняют recorded size / total `>= ZSTD_CONTENTSIZE_ERROR` (`u64::MAX - 1`) — раньше `upper_bound` возвращал `Some(u64::MAX - 1)`/`Some(u64::MAX)` и fallback regenerated маскировал переполнение; `upper_bound` теперь идёт по фреймам (recorded size или regenerated estimate), без глобального fallback. `./checks.sh` — exit 0 на `4b9ce5f`.
  - **N-A (нет публичного API, проверено по `src/`)**: `test_blockSplitter_longLengthBoundaries` — нет `ZSTD_deriveSeqStoreChunk` / публичного `SeqStore_t` (только `pub(crate)` `SeqStore`/`seq_to_codes`); `test_blockSplitter_incompressibleExpansionProtection` — нет `CParameter::BlockSplitterLevel` (pre-splitter только `pub(crate)` `optimal_block_size` по стратегии); `test_blockSplitLimit` — нет sequence producer (`registerSequenceProducer`), `splitAfterSequences`/`validateSequences` и публичного `blockSplitCtx.partitions`; `test_get1BlockSummary` и `test_convertSequences_noRepcodes` — internal-only, публичного API нет. 4.4 overall — см. verdict ниже (done, ported-or-N-A), §11.2 не отмечен; группы 2b–4 не затронуты.
- **Group 2b — fuzzer named decompress/dict unit tests: done (коммит `11df24e`)**. Портированы в `tests/upstream_fuzzer_decompress.rs` (13) и `tests/upstream_fuzzer_dict.rs` (12) + internal `gear_reset_matches_feed_for_all_lengths` (`src/compress/ldm/tests.rs`): frame-level `test_decompressHuffmanTable` (malformed tables cLiteralSize 1/16, single+two-block), `test_decompressSplitLitBuffer` (frame form, windowLog 17 → rejection past blockSizeMax), `test_decompressZeroByteHistory` (single-frame: empty raw/RLE/compressed block + match block → `cdef` с dict, ошибка без history; decoded-prefix `wxyz`), `test_decompressStreamSplitHeader` (все split points через stream `Decoder`: embeddedFrame/embeddedLegacy → error, valid frame → source), `test_decompressDDictHeader` (prepared offsets 16 OK / 17,44 → error; raw offsets все OK), zero-capacity empty frame; single-dict эквиваленты mdict: OneShot (per-frame prepared/raw, magicless, skip+concatenated same dict, failed header), ExplicitDictionary (ID mismatch `InvalidHeader`), PrefixCompatibility (positive), ZeroID, DictionaryReplacement/Clear/DisableSet (через `set_*_dictionary`), Streaming (chunks 1/whole, knownSize/checksum, flush reuse), StrictMatching (prepared только свой ID), EmptyDDict (plain/empty/TEST frame), NoDictionary (plain с/без dict, concatenated A+plain), dict load errors (truncated 8-byte full header → `InvalidDictionary` везде), `test_optimalParserDictEntropy` (spirit: trained dict, BtOpt/BtUltra/BtUltra2), `test_largeDictionaryRepcodes` (20 MiB, rep=content−16: prepared levels 4/5 + raw level 1). Продукт-фикс (TDD): prepared full dicts now expose only content — `validate_full_header` returns `content_offset`, `dict_prefix` slices at it instead of byte 8 (header tables were match history; offset 17 decoded). `./checks.sh` — exit 0 на `11df24e`.
  - **N-A (нет публичного API, проверено по `src/`)**: `test_decompressContinueWithoutBegin` (нет `nextSrcSize`/`decompressContinue`/`decompressBegin`/`stage_wrong`); valid-table/decompressBlock части Huffman/SplitLit/ZeroByteHistory (`decompressBlock`/`insertBlock`, внутренние `DCtx` pointers); `test_histCountWksp`/`test_histCountOverflow` (`HIST_count_wksp` — только `pub(crate)` `histogram`, count semantics уже pinned internal tests); internal часть `test_decoderPointerBoundaries` (`BIT_reloadDStream`, `HUF_readDTable*`, pointer invariants); все multi-DDict сценарии (`refDDict`/`refMultipleDDicts`/`refPrefix`/`reset`/`decompressBegin_usingDDict` — нет в `src/`): `FUZ_pfx_*`, `FUZ_reset_testDirtyStream`/`test_sessionReset`, `test_multipleDDicts` set semantics, `FUZ_mdict_testGrowth` (custom allocator); `test_dictionaryRepcodesAfterOverflow` (gated `ZSTD_WINDOW_OVERFLOW_CORRECT_FREQUENTLY`, internal window fields); fast/dfast CDict repcode rejection в `test_largeDictionaryRepcodes` (нет short-cache check в `try_copy`); hand-built sparse tables в `test_optimalParserDictEntropy` (нет публичного Huffman/FSE writer). 4.4 overall — см. verdict ниже (done, ported-or-N-A), §11.2 не отмечен; группы 3–4 не затронуты.
- **Group 3 — zstream inline: partial (коммит `18982bd`)**. Портированы в `tests/upstream_zstream_inline.rs` (32 теста, spirit-эквиваленты через bulk/stream API): `SEQ_roundTrip`/`SEQ_generateRoundTrip` (детерминированный `SeqGen` по ml/ll/of + empty frame + prepared-dict FSE-коды), bad params (`MinMatch(2)`), decompress-again, early error, frame-window/`compress_bound`/`decompressed_size`/`upper_bound` + `WindowLogMax`, byte-by-byte / truncated / too-small, NULL input/output, pledged `srcSize` exact/too-large/too-small + `!contentSizeFlag`, context reuse L19, single-pass empty, `compress_to_buffer` reuse + persistent params, `maxWindowSize`, dict source sizes/levels + dictID + masked dictID, decompress with dict/ddict/prefix + clearing, requested params persist, `hashLog=29` + `searchLog=4`, hand-built wildcopy + small sequences frames, raw block streamed, dict + uncompressible/small blocks, legacy header rejection, magicless single-shot, MT pledged/flush/dict. Продукт-фиксы (TDD): `decompress_frame_with_dict` включал output предыдущих фреймов в reference window следующего фрейма (multi-frame + dict декодировался неверно); временный `RingBuffer` в MT dispatch при `Drop` отменял long-lived cancel flag stream `Encoder` (flush→finish давал `Cancelled`). `./checks.sh` — exit 0 на `18982bd`.
  - **N-A (нет публичного API, проверено по `src/`)**: stable buffers (`stableInBuffer`/`stableOutBuffer`, `_c_stableInBuffer` compat), `sizeof_*`/`estimate*` context sizes, `getParameter`, sequence producers / `compressSequences` / validation / length overflow / large offset / `offset == windowSize`, `maxBlockSize` PR#3418, `srcSizeHint`, trace hooks, `refPrefix`/`reset` set semantics после rejected header, abandon MT frame с job in progress, инкрементные `compressStream2`/`decompressStream` буферы (rustdz — eager bulk/stream). 4.4 overall — см. verdict ниже (done, ported-or-N-A), §11.2 не отмечен; группа 4 (decodecorpus) не затронута.
- **Group 4 — decodecorpus: partial (коммит `6ac703e`)**. Портированы в `tests/upstream_decodecorpus.rs` (19 тестов, spirit через публичный bulk/stream API, hand-built frames): `writeFrameHeader` (все FCS codes, single-segment, window exp/mantissa, dict ID, checksum flag), raw/RLE literals всех size formats, direct-mode Huffman (1/4-stream, implied last weight 2) + treeless reuse, RLE/Basic/Repeat sequences (nbSeq 1/2/3-byte), raw/RLE/compressed/empty/multi-block frames, checksum correct/wrong/truncated, bulk + streaming + dict (raw/prepared) decode, deterministic corpus round-trip. Продукт-фиксов не потребовалось. `./checks.sh` — exit 0 на `6ac703e`. 4.4 overall — см. verdict ниже (done, ported-or-N-A), §11.2 не отмечен.
  - **N-A (нет публичного API, проверено по `src/`)**: `writeSequences` Compressed (NCount) tables — нужен FSE writer (`FSE_buildCTable`/`ZSTD_storeSeq`/`ZSTD_seqToCodes`); `runBlockTest`/`testDecodeRawBlock`/`gt_block` — нет `decompressBlock_deprecated`/`decompressBegin_usingDict`; `genRandomDict`/`generateCorpusWithDict` — нет `ZDICT_finalizeDictionary`; file-output corpus generation — только детерминированный round-trip spirit. N-A части покрыты rejection-тестами (truncated Compressed table, bare block без header, treeless без history, repeat без history).
- **DoD upstream — аудит выполнен (стоп — HEAD `47f13d9`); закрытие групп 1–5 — см. verdict ниже**: инвентарь `docs/7.1.2` — 102 сценариев; ported только `tests/upstream_fuzzer.rs` (10) + `tests/upstream_zstream.rs` (9) — 19 из 102; остаток большой (см. `docs/7.4-port-upstream-zstd-suite.md` «Аудит остатка» — статус 7.4 исправлен на `open / partial`). BtLazy2 bug fixed в `71c5dde` (multi-block `rep`/`next_to_update` persistence, выше). `InvalidHuffmanTable` root-cause **NOT reproduced on HEAD**: probe `mixed_data` 512 KiB–4 MiB, все уровни/стратегии/window/dict — все round-trip; `noise_data` workaround — stale. Портирование остатка — granular groups (порядок):
  1. **fuzzer negatives** — fuzzer main-loop negatives: truncated / too-small dst / noisy src, dest buffer too small, continue-without-begin, dict load errors, bound overflow, bad init params.
  2. **fuzzer named portable** — именованные portable unit-тесты fuzzer.c (`basicUnitTests`/`longUnitTests`), валидные, не N-A.
  3. **zstream inline** — inline-сценарии zstreamtest.c (`basicUnitTests`/`fuzzerTests`/`fuzzerTests_newAPI`), валидные.
  4. **decodecorpus** — decodecorpus.c adversarial frame-generation/decode scenarios.
  - **playTests multi-GB groups — N-A in CI** (multi-GB round-trip / MT battery — исключение, не porting); практичные playTests — в группе 2/3 по семантике.
  - Full list — в аудите §4.4-note / `docs/7.4` «Аудит остатка» (cite); counts — из `docs/7.1.2` §4 (fuzzer ~40 named + ~13 loop; zstream ~70 + newAPI; playTests ~60; decodecorpus ~25).
- **Group 5 — playTests practical subset: done (коммит `58ab315`)**. Портированы в `tests/upstream_playtests.rs` (8 тест-функций, 35 сценариев, bulk/stream/MT): playTests.sh:964-970 — `g512K` default + `mml=3,tlen=48,strat=6` + `strat=6,wlog=23,clog=23,hlog=22,slog=6` + long-named эквивалент + `--long` с `ldmHashLog=20,ldmMinMatch=64,ldmBucketSizeLog=1,ldmHashRateLog=7` (long и short имена) + `g64K` level 19 `strat=9` (BtUltra2); 1632-1641 — default (64 KiB+1) + `g15K/g127K/g255K/g522K` + `g519K` level 6, `g517K` level 16, `g516K` level 19 + `file g500K` (stream); 1644-1653 — `--long` single-thread: `g0` levels 2/3, `g1000K` L1, `g517K` L6, `g516K` L16, `g518K` L19, `g2M` L22, `g9M` L2, `file g5M` L3 (stream), `g96K` L5 без `--long`; 1657-1665 — MT: `g4M` L1 `-T0`, `g8M` L3 `-T2`, `g8000K` L2 `--threads=2`, `g8M` L3 `--long=24 -T2`, `file g4M` L19 `-T2 --split=1M` (`JobSize(1 MiB)`); 1794-1802 — `g1M -P50` L1 `--long=29` / `--long=29 --zstd=wlog=28` / `--long=30` / `--long=30 --zstd=wlog=29`. Продукт-фикс не потребовался: все round-trip прошли (TDD — тесты написаны до фикса, падений не было). `./checks.sh` — exit 0 на `58ab315`.
  - **N-A / excluded**: multi-GB группы playTests.sh:1945-1994 (`-g270000000` … `-g5000000000`, включая `g4193M`/`g4103M`/`g400000000`) — N-A in CI по определению, не портированы и не запускались; `--memory=` (decompression-сторона `roundTripTest $4`) и `--auto-threads=physical`/`logical` — нет публичного API, не влияют на round-trip. Остальные разделы playTests.sh (train/bench/trace/asyncio/rsyncable/patch/adapt) — вне определения групп 1–5, не заявляются.
- **MT fixtures — done (коммит `d91d273`)**: `tests/data/scripts/generate-mt.sh` расширен до всех 24 `.zst` (+ `.dict`): dict (seed `0xDECA`: dict — первый fill 65536, input — следующий fill 1536 KiB, raw `loadDictionary`), LDM (каждый — fresh fill, L3/W17, `enableLongDistanceMatching`; column — `useRowMatchFinder=disable`, row — `enable`), strategy (BtUltra2, fresh fill), magicless/checksum (input — третий fill после small+single), targetcblock (MT 65536 — второй fill после strategy; single-thread t0 65536 — fresh fill). Перегенерация — все 24 `.zst` + `.dict` byte-identical по sha256 (коммиченных байтов не изменилось). Декодирование всех 24 — тест `all_mt_fixtures_decode` в `tests/golden_mt.rs` (dict — с `.dict`). `./checks.sh` — exit 0 на `d91d273`. §11.2 MT-fixtures отмечен `[x]` (см. Этап 7 ниже).
- **Verdict — 4.4 done (ported-or-N-A)**: группы 1, 2a, 2b — done; группы 3 (zstream inline) и 4 (decodecorpus) — все portable сценарии портированы, остаток — только N-A без публичного API; группа 5 — практичный subset портирован, multi-GB — excluded. Консолидированный N-A-лист — в bullet'ах групп 1–5 выше (bufferless streaming, blockSplitter/SeqStore, multi-DDict, stable buffers/sequence producers, FSE writer/decompressBlock, multi-GB playTests). §11.2 **не** отмечен (финальный аудит — Этап 7).

## Этап 5 — Convention-only (решения: все, с верификацией)

### 5.0 — Аудит-таблица (audit only)

Статус: done

Аудит выполнен на HEAD `f86b624` в `docs/11.6-convention-residual.md` (таблицы A — 198 сайтов `is_err`/`is_ok`/`is_empty`, B — 149 сайтов `assert_matches!` без `to_string()`; классификация io/err/corrupt/ok/empty/negated/leave и pinned/pinned-multi/generic/io-kind; 246 сайтов требуют верификации по прогону, 47 — по компиляции). Числа в пунктах 2–5 ниже — измерение §11.6.1.4 (`tests/` only); на HEAD они superseded таблицей аудита. Код тестов в 5.0 не менялся; конверсия — пункты 2–6.

1. Аудит-таблица: `grep` по `tests/` и `src/**/tests.rs` — site → тип результата → замена.
2. io-граница `is_err` (30) → `assert_matches!` с `kind()` + message из фактического прогона.
3. Corrupt-input — вариант только по фактическому прогону, не угадывание.
4. `is_empty` (10) → `assert_eq!(v, [])`; при `E0282/E0283` — `Vec::<T>::new()`; negated — `assert_ne!(v, Vec::<T>::new())` (проверка компиляцией против `vec![]`).
5. `assert_matches!` без guard (19) — message по варианту; multi-variant — guard на каждый.
6. По файлам партиями, каждая — `./checks.sh`. Bullet закрывается только при нуле остатков (кроме задокументированных исключений, напр. control-flow guard в `tests/common/datagen.rs`).

### 5.1 — Конверсия `tests/` по таблицам A+B (`docs/11.6-convention-residual.md`)

Статус: done

Конверсия `tests/` только (не `src/**/tests.rs`) завершена тремя коммитами (`340e42c`, `ae1ce4c`, `1eff6fa`); каждый — `./checks.sh` exit 0. Все варианты и сообщения получены по фактическому прогону (probe), включая disjunctive OR-guard для feature-дивергентных pledged-size ошибок. Остатки — только задокументированные `leave`-сайты (7 в `tests/`):

- `tests/common/datagen.rs:76` — control-flow guard `is_empty()`
- `tests/corrupted_inputs.rs:138`, `tests/corrupted_inputs.rs:183` — control-flow branches `is_ok()`
- `tests/upstream_fuzzer_decompress.rs:267`, `tests/upstream_fuzzer_decompress.rs:280` — value-use `is_ok()`
- `tests/upstream_zstream_inline.rs:141`, `tests/upstream_zstream_inline.rs:1062` — control-flow guard / disjunctive `is_err() || sink != produced`

### 5.2 — Конверсия `src/compress/**/tests.rs` по таблицам A+B (`docs/11.6-convention-residual.md`)

Статус: done

Конверсия `src/compress/**/tests.rs` только (не другие модули `src/**/tests.rs`) завершена тремя коммитами (`7880bfc`, `55a833b`, `86bc1fc`); каждый — `./checks.sh` exit 0. Конвертировано 31 сайт: Table A — 25 (`negated`/`ok`/`empty`, включая conjunctive `split/tests.rs:280` с сохранением len-проверки; `Ok(())` для unit-возврата `verify_checksum`, `Ok(_)` для `Result<usize>`), Table B — 6 `pinned` (`frame`/`huffman`: variant + `to_string() ==` из фактического прогона тестов). Остатки — только задокументированные `leave`-сайты (4 в `src/compress/`):

- `src/compress/block/superblock/tests.rs:325` — disjunctive `size > 0 || out.is_empty()`
- `src/compress/block/tests.rs:352` — disjunctive negated `!literals_buf.is_empty() || !seqs.is_empty()`
- `src/compress/strategy/btopt_finder/tests.rs:33` — control-flow guard `line.is_empty() || line.starts_with('#')`
- `src/compress/strategy/double_fast/tests.rs:681` — value-use `.is_ok()` (bool assigned to `compressed`)

### 5.3 — Конверсия `src/decompress/**/tests.rs` по таблицам A+B (`docs/11.6-convention-residual.md`)

Статус: done

Конверсия `src/decompress/**/tests.rs` только (не другие модули `src/**/tests.rs`) завершена тремя коммитами (`74e219e`, `0105be7`, `d323379`); каждый — `./checks.sh` exit 0. Конвертировано 57 сайтов: Table A — 4 (`corrupt` `frame/tests.rs:27` — оба входа probe'ом подтверждены как `InvalidHeader` / `"invalid frame header"`, `ok` — `frame/tests.rs:318`, `fse/tests.rs:213`, `huffman/tests.rs:307`), Table B — 53 `pinned` (`frame`/`fse`/`huffman`: unit-варианты `InvalidBlock`/`InvalidHeader`/`InvalidHuffmanTable`/`InvalidHuffmanCode`/`UnexpectedEof`/`Cancelled` + `to_string() ==` из фактического прогона тестов). `src/decompress/frame/tests.rs:405` (`assert_matches!(skip_skippable(&[1, 2]), Ok(None))`) сохранён как `ok` — без guard'а по ошибке. Остатков — нет: `leave`-сайтов в `src/decompress/` нет (0).

### 5.4 — Конверсия остальных `src/**/tests.rs` по таблицам A+B (`docs/11.6-convention-residual.md`)

Статус: done

Конверсия всех остальных `src/**/tests.rs` (не `src/compress/` и не `src/decompress/`) завершена тремя коммитами (`60b6ae2`, `ff6ee75`, `583a6fb`); каждый — `./checks.sh` exit 0, а также feature matrix для `stream` (`async`, `parallel`, `async+parallel`, `parallel rayon`, no-default). Конвертировано 97 сайтов: batch 1 — 39 (`src/bulk/compressor/tests.rs`: 28 `err`/`ok`, включая `InvalidLevel(23)` / `InvalidDictionary` / `InvalidArgument` — window log, pledged size, param bounds; `src/dict/tests.rs`: 6 `err` — `InvalidHuffmanTable` / `InvalidDictionary`; `src/stream/async_io/tests.rs`: 5 `empty` — `VecDeque::<usize>::new()`), batch 2 — 17 (`src/stream/read/tests.rs`: `io` — `InvalidData` + message из фактического прогона, `err` — `InvalidState` / `InvalidDictionary` / `InvalidLevel(99)` / pledged `InvalidArgument`, `ok` — `Ok(())`), batch 3 — 41 (`src/stream/write/tests.rs`: 39 `is_*` + 2 Table B `io-kind` — `dec.flush()` / `dec.finish()` `InvalidData` / `I/O error: invalid frame header`, pledged `InvalidInput`, `write_all`/`write` `Other` / `InvalidInput`, `Error::Io` `WouldBlock` с inner message `error during write, generated by partial-io`, `set_parameter` bounds `InvalidArgument` / `param out of bounds`, `negated` — `assert_ne!` с `Vec::<u8>::new()` / `*get_ref()`). Все варианты и сообщения получены probe'ами фактическим прогоном тестов (временные probe-тесты не закоммичены); для `Result` с non-`Debug` Ok-типом (`DictInfo`, `stream::read::Encoder`) использованы `let Err(err) = ... else { panic!(...) }` + `assert_matches!` на значении ошибки (прецедент 5.1). Остатки — только задокументированные `leave`-сайты (2 в `src/stream/write/tests.rs`):

- `src/stream/write/tests.rs:367` — value-use `*called2.lock().unwrap() = Some(result.is_ok());` (bool хранится в callback `on_finish`)
- `src/stream/write/tests.rs:490` — value-use `*called2.lock().unwrap() = Some(result.is_ok());` (bool хранится в callback `on_finish`)

Остальных unresolved-сайтов в scope 5.4 нет. **Этап 5 residual теперь ноль, кроме задокументированных `leave` exceptions** (всего 13 по 5.1–5.4: 7 в `tests/`, 4 в `src/compress/`, 0 в `src/decompress/`, 2 в `src/stream/write/`). §11.2 не отмечен.

## Этап 6 — Gated dict (probe → код только при дивергенции)

### 6.1 Probe

Статус: probe done — **дивергенция подтверждена, STOP** (продукт не менялся). Фикстуры не коммичены: goldens и probe-тесты только в `target/probe-13-6.1/` (gitignored), временные probe-тесты удалены.

Prepared (`EncoderDictionary`) + row-стратегии (Greedy/Lazy/Lazy2) byte-exact vs C, attach vs copy cutoffs. Аудит: различие Prepared/Raw доступно в `resolve_header` (`src/compress/frame/settings.rs:214-256` — attach/copy сейчас только для `Raw`), но `FrameShared` несёт только `dict_prefix` bool.

**Метод.** C: копия `zstd-rs/zstd-safe/zstd-sys/zstd` в `target/probe-13-6.1/build/`, amalgamation `combine.py`, `gcc -O2` (`gen.c`/`gen2.c`). Три C-режима на одну и ту же входную пару: **A** — `ZSTD_createCDict(dict, 4096, level)` + `refCDict`, параметры CCtx (level/W17/strategy/LDM) после; **B** — param-matched `ZSTD_createCDict_advanced` (`ZSTD_getCParams(level, UNKNOWN, 4096)` + override strategy/W17) + `refCDict`; **Raw** — `ZSTD_CCtx_loadDictionary` + параметры. Rust: `EncoderDictionary::try_copy(dict, level)` + `Compressor::with_prepared_dictionary`, W17, strategy, LDM; Raw-sanity — `Compressor::with_dictionary`. Вход: dict 4096; семейства: **D** — deterministic input (первые 4096 = dict, seed `0x5EED`); **E** — `fill_rng` seed 1 + dict в конце; **T** — text dict seed `0x5EED`, text input seed 1 (words alpha…kappa). Сетка: уровни 1/3/5 × Greedy/Lazy/Lazy2 × размеры 6144, 32768, 32769, 131072, 307200 × LDM on/off — 90 кейсов на семейство, 270 C-goldens. Проверка входа: Python-репликация C `fill_text` совпадает с Rust побайтно (dict/input первые 32 байта).

**C-only валидация.** B == Raw по sha256 во всех 270 кейсах (B — корректный golden для гейтинга). A == B: D 52/90, E 90/90, T 6/90 (только L5/Lazy, 6144/32768/32769). Дивергенции A — артефакт level-lock: CDict создан только по уровню, override стратегии игнорируется в attach/copy; Rust честно применяет override (как Raw deferral). A не используется для гейтинга.

**Rust Prepared vs C (byte-exact / дивергенция):**

| Семейство | vs A | vs B | vs Raw | Raw-sanity (Rust Raw vs C Raw) |
|---|---|---|---|---|
| D (deterministic) | 52/90 exact | **90/90 exact** | **90/90 exact** | 90/90 exact |
| E (dict в конце) | 90/90 exact | **90/90 exact** | **90/90 exact** | 90/90 exact |
| T (text) | 38/90 exact | **12/90 exact** | **12/90 exact** | 12/90 exact |

T vs B: дивергентов 78 — по уровням 26/26/26, по стратегиям Greedy 30, Lazy 24, Lazy2 24; по размерам 6144 — 6, остальные — 18 каждый; по LDM — 39/39 (дивергенция есть и при LDM off). B-exact только Lazy/Lazy2 при 6144 (12 кейсов). Rust Prepared == Rust Raw побайтно во всех 270 кейсах, а C B == C Raw — значит дивергенция **не Prepared-specific**: row attach/copy отсутствует и для Raw (`resolve_dict_params` не покрывает Greedy/Lazy/Lazy2). D/E нечувствительны (матчи идут по позициям входа, а не по dict-таблицам).

**Первый доказанный кейс (evidence).** `T-L1-S3-N6144-LDM0` (Greedy, L1, 6144, LDM off): Rust len 1145, sha256 `f19d397b1a22cecc26a36c6932fbd12a5a12bddee8fe87f3dbf45c787fa3fcae`; C B/Raw len 1145, sha256 `def4f71c405a1b83421425a54e52fb0e7a1c6db87a8072db77e10b8f816f7b6f`; первое расхождение — байт 10 (заголовок блока). Первая A-дивергенция D: `L1-S3-N131072-LDM1` — Rust 183 байта vs C 201, first_diff 9 (level-lock, не гейтинг).

**Гейтинг.** 6.3 — **gated on divergence** (подтверждено, не done, не no-path): требуется row attach/copy + `hashSalt = 0` dict tables для **обеих** dict-kind (Prepared и Raw), не только Prepared. 6.2 — **не гейтируется этим probe**: `seed_prefix` — только BtOpt (`src/compress/block/dispatch.rs:97`), row-LDM `ldm_store_for_block` явно не загружает dict; LDM on/off дивергируют одинаково, fill не изолирован. 6.2 остаётся открытым — нужен отдельный BtOpt Prepared-probe; не закрывать как no-path.

### 6.2 `seed_prefix` LDM fill

Статус: done. Probe подтвердил дивергенцию, фикс закоммичен в `24f9c6d` (TDD: golden падал до фикса — `L3-N8192-LDM1` 1202 vs 1200, first diff byte 7). `./checks.sh` — exit 0.

**Probe.** C-goldens в `target/probe-13-6.2/` (amalgamation, param-matched `createCDict_advanced` для Prepared, `loadDictionary` для Raw). Простые семейства (deterministic/text/dict-repeat, dict 4096, W17, уровни 3/5/9, BtOpt/BtUltra/BtUltra2, размеры 6144–262144): BtOpt Prepared byte-exact во всех 126 кейсах, дивергенции BtUltra/BtUltra2 — не LDM-специфичны (есть и при LDM off). Изолирующая decoy-семья (dict = 64-byte pattern × 64; вход: decoys с первыми 4 байтами pattern и разными 64-byte окнами, затем 20 pattern repeats + SplitMix64 filler): C `LDM0 == LDM1` для BtOpt на 6144/262144, но Rust (fill) расходится на 8192/32768/131072 — все уровни 3/5/9, LDM1 только (LDM0 — control exact). Gate только `fill_dict_hash_table` (сохранение `window_update`/`loaded_dict_end`) исправляет все BtOpt decoy-кейсы.

**Фикс.** `fill_ldm_dict: bool` через `ResolvedFrame` (`matches!(DictState::Raw(_))`) → `FrameShared` → `BtOptShared::seed_prefix(..., fill_ldm_dict)`: Prepared → `false`, Raw → `true`. Golden: `tests/golden_13_6_2.rs` — 18 кейсов (BtOpt, уровни 3/5/9, размеры 8192/32768/131072, LDM on/off, W17, Prepared, decompress с dict), фикстуры `tests/data/audit/btopt-decoy-prep-*.zst`, генератор `tests/data/scripts/generate-13-6.2.sh`. `btopt_ldm_store_uses_dictionary_entries` (Raw, `fill_ldm_dict = true`) остаётся зелёным. BtUltra/BtUltra2 text-дивергенции при LDM off — вне scope 6.2 (params/CDict attach, не LDM fill), не закрыты.

### 6.3 CDict `hashSalt = 0` (row)

Статус: done. Фикс закоммичен в `76c1b2a` (TDD-батч `273a609`: failing goldens до фикса). Golden-тесты `tests/golden_13_6_3.rs`: 72 кейса (dict 4096, text family, уровни 1/3/5, Greedy/Lazy/Lazy2, размеры 6144 и 131072, LDM on/off, W17; Prepared — param-matched `createCDict_advanced`, Raw — `loadDictionary`) — byte-exact против C, decompress с dict. `./checks.sh` — exit 0.

Фактический путь в C для dict 4096: `N6144` — attach (`dictMatchState`, chain, CDict-derived windowLog 13); `N131072` — copy (`extDict`, main params, windowLog 17). Реализованы оба: chain `dictMatchState` (отдельные dict hash/chain tables, `nb_attempts` остаток, repcode guard `repIndex + 4 > prefix_len`), `extDict` generic (свои repcode/catch-up/drain и шаг `step + 1`), row `dictMatchState` (отдельные dict hash/tag tables, `hashSalt = 0`), `resolve_dict_params` attach/copy для Greedy/Lazy/Lazy2 (Prepared и Raw; MT overlap-prefix с `dict_size = 0` исключён). `ZSTD_ps_*`: `auto=0`, `enable=1`, `disable=2` — CDict gate проходит для level 0 CDicts, copy unconditional для dict 4096.

§6.2 закрыт (см. выше); §11.2 не отмечен.

### 6.4 BtUltra/BtUltra2 dict (follow-up к §6.2)

Статус: done. Фикс закоммичен в `2b2524b` (probe 168/168 byte-exact; golden-тест падал до генерации фикстур). `./checks.sh` — exit 0.

**Probe.** C-goldens (amalgamation, param-matched `createCDict_advanced` для Prepared, `loadDictionary` для Raw): dict 4096 (text, seed 0x5EED), input text seed 1, уровни 3/5/9 × BtUltra/BtUltra2 × размеры 6144..262144 × LDM on/off × Prepared/Raw = 168 кейсов, W17. Исходно 124 дивергенции из 168.

**Фикс.** (1) Copy-ветка BtUltra/BtUltra2 выше attach-cutoff 8 KiB (`resolve_dict_params`, только реальные dict — `dict_size > 0`, MT overlap-prefix `dict_size = 0` сохраняет main params). (2) Raw CDict: двухстадийный adjust `createCDict_advanced2` (base strategy → overrides → adjust), Prepared — single adjust; Prep chainLog=14 (L5), Raw chainLog=13. (3) `fill_ldm_dict` только для MT overlap-prefix (`dict_size == 0`); реальные dict (Raw/Prepared) через CDict attach/copy не заполняют LDM state. (4) Split-оценка (`derive_block_splits`) теперь использует FSE-таблицы/repeat-mode предыдущего блока (C `prevEntropy`), а не default — это исправляет расщепление второго блока при N=262144 (7 оставшихся кейсов).

Golden: `tests/golden_13_6_4.rs` — 168 кейсов (все уровни/стратегии/размеры/LDM, Prepared и Raw, decompress с dict), фикстуры `tests/data/audit/ultra-dict-*.zst`, генератор `tests/data/scripts/generate-13-6.4.sh`. Все кейсы byte-exact; открытых кейсов нет. §11.2 не отмечен.

## Этап 7 — Финальный аудит

Статус: done (аудит на HEAD `4457cc0`; `./checks.sh` — exit 0 перед коммитом аудита; коммит аудита — docs-only, его hash не заносится в этот файл).

### `highbit32` — deferred, пере-проверен на rustc 1.101

Остаётся deferred: cast-фикс НЕ предпринимался. Пере-проверка на `rustc 1.101.0` (probe `target/probe-highbit32-1.101/probe.rs`, gitignored, не коммитится): кандидат `const fn` с `u32::try_from(...).unwrap_or(...)` даёт `E0658` — `TryFrom` не стабилен как const trait и `Result::unwrap_or` не стабилен как const fn (issue #143874). Casts в `src/compress/sequences/seq_store.rs:67,82,97` (`llcode`/`mlcode`/`ofcode`) остаются. Существующая запись точна: `docs/12.7-expect-allow.md:143-145` («stay until const `TryFrom` is stable») и `docs/12-refactoring-review.md:140` (E0658 на 1.100.1). Закрытие — только при следующем bump `rust-version`, если const `TryFrom` станет стабильным.

### Аудит §11.2 (и неоднозначных пунктов) — только доказанные отмечены

Отмечены `[x]` в `docs/11-code-review.md` (10 пунктов; первые 9 — проверено на HEAD `4457cc0`, MT fixtures — на HEAD `d91d273`):

| Пункт | Доказательство |
|---|---|
| §11.2 `lazy_row` `lazy_skipping` | `a85c3ae`; depth-поиски используют `ctx.lazy_skipping` (`src/compress/strategy/lazy_row.rs:58,91`), pinning-тест `depth_search_after_lazy_skipping_uses_lazy_skipping`. |
| §11.2 split minGain/RLE | `ce8430a`; `encode_single_block`/`encode_partition` (`src/compress/split/encode.rs`) — RLE promotion, `declined`/minGain/raw fallback, entropy confirm только на compressed. |
| §11.2 `double_fast` probe | `dd6c15b` + `6e83c9e` (реальные entropy-таблицы, per-block `first_block`); Этап 1.1 golden `7cd2270` с проверенной чувствительностью (замена dispatch на `None`/`default` — тест падает). |
| §11.2 row `hashSalt` | `43afb5a` + `3e8bb0b` (перенос по блокам), `5f9fb2e`/`38e55e4` (persist по кадрам/пул), Этапы 2.1–2.2 (`6864ce5`, `e31af4b`), Этап 6.3 dict `hashSalt = 0` (`76c1b2a`). |
| §11.2 superblock off-by-one | `1c0242a`; guard `dst.len() - seq_head_pos < 4` (`src/compress/block/superblock/encode.rs`); Этап 1.2 golden `4d68a75` (`seqHead + 4`). |
| Неоднозначный LDM `base == -2` | Этап 4.1 (`2091215`): код пробрасывает сдвинутый `state.base`, не захардкоженный `-2`; pinning-симуляция с искусственным сдвигом `4_000_000_000` — Rust совпадает с C на триггере. Caveat: production-прогон > ~3.5 GiB не выполнялся — доказана логика пути + симуляция, не полный frame-level прогон. |
| Неоднозначный LDM chunk capacity guard | Этап 4.2 (`5d8c4e2`): production-инвариант `capacity = size / min_match` доказан в коде; дивергенция на искусственной capacity исправлена (`break` при `seq.len() >= capacity`), pinning-тесты. |
| Неоднозначный non-superblock `last_count_size` | Этап 4.3 (`565f663`): триггер найден перебором (102384 проб, 1422 триггеров), guard добавлен, pinning-тесты. Caveat: frame-level golden не добавлен — pinned на sequences-уровне, production-достижимость matchfinder'ом отдельно не доказывалась. |
| Convention-only тест-конвенции | Этап 5 (§5.1–5.4, `dc17011` → `583a6fb`): residual ноль, кроме 13 задокументированных `leave`-сайтов — пере-проверено grep'ом на HEAD `4457cc0`: ровно 13 `is_*`-сайтов в `tests/` + `src/**/tests.rs` (7+4+0+2). |
| MT fixtures воспроизводимость | `d91d273`: `generate-mt.sh` покрывает все 24 `.zst` + `.dict`; перегенерация byte-identical по sha256 для всех 25 файлов; декодирование всех 24 — `all_mt_fixtures_decode`; `./checks.sh` exit 0. |

Оставлены `[ ]` (не отмечены — claim не доказан полностью):

| Пункт | Почему не отмечен |
|---|---|
| DoD upstream | Этап 4.4 — вердикт **ported-or-N-A**, не полный порт: группы 1, 2a, 2b done (`f5f419b`, `4b9ce5f`, `11df24e`), группы 3–4 portable портированы (`18982bd`, `6ac703e`), группа 5 — практичный subset (`58ab315`); остаток — только N-A без публичного API (bufferless streaming, blockSplitter/SeqStore, multi-DDict, stable buffers/sequence producers, FSE writer/`decompressBlock`, multi-GB playTests). BtLazy2 bug fixed (`71c5dde`). Полный инвентарь 102 сценариев не портирован. |
| DoD внизу `docs/11-code-review.md` (3 пункта) | На HEAD аудита (`4457cc0`) HEAD в DoD (`19d6f95`) устарел, `./coverage.sh` на финальном HEAD не запускался в Этапе 7, `docs/README.md` описывал `13` как `planned`. Superseded финальной docs-актуализацией после Этапа 7: HEAD обновлён на `3b5758d`, `./coverage.sh` — exit 0 (96.20% lines, 97.33% functions, 84.70% branches), `13` в README — `done`; `11` остаётся `open` (batch 11.3 / DoD upstream). |

### Этапы 0–6 — сверка коммитов

- Пункт 0: `1cf7f31` (bump), `b5d5ea7`, `7c01963`, `dbb1931`, `b6ff5bc`; `./checks.sh` exit 0 на `b6ff5bc`.
- Этап 0: `fffacee` (docs-only актуализация).
- Этап 1: `7cd2270`, `4d68a75`, `41aead9`, `0307aa0`.
- Этап 2: `6864ce5`, `e31af4b`, `60502b2` (2.3 — документация дивергенции).
- Этап 3: `cd8eab6` (sweep), `1e89c53` (формальный аргумент). **Не полный proof:** long-run — точное доказательство; short-run — price-аргумент + pinning, не пере-доказанная price-теорема; sweep (4860 cases, 0 partition+RLE) — эмпирика. `docs/11.3-strategies-split.md` §11.3.8.6 это прямо фиксирует.
- Этап 4: `2091215`, `5d8c4e2`, `565f663`, `71c5dde` (BtLazy2), группы upstream `f5f419b`, `4b9ce5f`, `11df24e`, `18982bd`, `6ac703e`, `58ab315`, MT fixtures `d91d273` (генератор всех 24, sha256 byte-identical).
- Этап 5: `dc17011`, `340e42c`/`ae1ce4c`/`1eff6fa`, `7880bfc`/`55a833b`/`86bc1fc`, `74e219e`/`0105be7`/`d323379`, `60b6ae2`/`ff6ee75`/`583a6fb`.
- Этап 6: `cc8cfaf` (6.1 probe), `24f9c6d` (6.2), `76c1b2a` (6.3), `2b2524b` (6.4).

### Вердикт по batch 11.3

**Batch 11.3 НЕ закрыт.** Аудит Этапа 7 завершён, но остаются: (1) partition RLE — short-run price-аргумент не является полным доказательством; (2) MT LIFO — byte-exact при `nbWorkers > 1` недостижим по определению в C (race, LIFO по порядку завершения jobs), golden только `nbWorkers=1` — документированная дивергенция; (3) DoD upstream — ported-or-N-A с остатком N-A. MT fixtures закрыты (`d91d273` — генератор всех 24, byte-identical). `highbit32` — deferred (E0658 на 1.101). Эти пункты не закрываются этим аудитом и не должны читаться как «доказано».

## Не входит в план как код

MT LIFO byte-exact при `nbWorkers > 1` (race-dependent в C по определению), KEEP-вердикты §12, experimental gating, panic-версии dict.

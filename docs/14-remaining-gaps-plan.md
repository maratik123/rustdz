# 14 — План оставшихся gaps (price-теорема + API-expansion)

Status: A.1–A.3 done (см. §A ниже — proof не получен; batch 11.3 не закрыт); B.1.1–B.1.2 done (probe/design + internal incremental core); B.2.1–B.2.2b done (internal dictionary-set state + full-dict entropy seeding for `IncrementalDecoder` only); B.3.1–B.3.2a done (C probe + internal buffered decompressor); B.1.3 (public bufferless API / byte-by-byte) deferred to B.3 buffering; buffered compressor, parameters and public API deferred (см. §B.3 ниже)

Scope: два направления, подтверждённые владельцем после финального аудита Этапа 7 (HEAD `ab15b05`): (1) price-теорема Partition RLE, (2) API-expansion upstream. Приняты как deferred/дивергенция и не являются блокерами: `highbit32` (deferred до стабильного `const TryFrom`, `E0658` на rustc 1.101), MT LIFO при `nbWorkers > 1` (race-dependent в C по определению, Rust — детерминированный job-index), playTests multi-GB (`-g270000000` … `-g5000000000`), `--memory=`, `--auto-threads=physical/logical`.

## Принципы

- Субагенты **строго последовательно**, никогда параллельно; каждый коммитит свою работу; push — только по явному разрешению владельца.
- TDD: тест/фикстура сначала, затем реализация. После каждой партии — `./checks.sh` (exit 0).
- Доки обновляются в той же партии, что и код.
- Probe сначала: C-поведение проверяется до кода; при конфликте с Sans-I/O / минимальностью публичного API — стоп с отчётом, без подделки.

## A. Price-теорема Partition RLE

Статус: **A.1–A.3 done, proof не получен.** Batch 11.3 **не закрыт**.

Цель: превратить short-run «price-аргумент» из `docs/11.3-strategies-split.md` §11.3.8.6 в доказательство или найти контрпример.

### Результат A.1–A.3 (честный verdict)

- **A.1:** 198,332 parser cases, max `run_seqs = 1` (uniform histories).
- **A.2:** price lemma «`<= 1` / second match never cheaper» **disproved** (price-level write below initial; parser split into 2).
- **A.2b:** ~89,527 cases, max genuine 2 (literal-overlap apparent 3 was boundary artifact).
- **A.2c:** `next_to_update` mechanism false as explanation; sub-claims (a)–(e) false/unproven.
- **A.2d:** 126,681 cases, strict max **= 5** (small `target_length` 0..~8, runs-tail histories); `>= 10`: 0. A.2 skewed history reproduced as strict `= 2`.
- **A.2e:** 18,668 cases (runs to 131072), max **= 5**; `>= 10`/`>= 150`: 0. Bound `< 150` **UNPROVEN** (telescoping sketch gaps: `litlen > 0` negative `ll_inc_price`, `goto_last` with `cur > initial last_pos`, finder ordering, weight monotonicity / `scale_stats` not formalized, `Predef` branch).
- **A.3:** `docs/11.3-strategies-split.md` §11.3.8.6 corrected (long-run / partition `>= 150` / RLE condition exact; short-run `<= 1` and `<= 2` FALSE, `<= 5` empirical over ~436k cases total, `< 150` empirical-only, NOT proven); parser-level pinning tests added — strict `= 2` `[(0,1,31),(2,1,31)]` (65 A, repeated X+A*32 history) and strict `= 5` (128 A, `runs_r4`, opt 0, `MinMatch5`, target 8). No product code changed.

Итог: эмпирический максимум **5**, граница `< 150` не доказана; residual gap — short-run bound. Не утверждается недостижимость для short runs как proven.

1. **Поиск контрпримера / верхней границы** (инструментированные Rust/C probes в `target/`): перебор `opt_level`, `target_length`/`sufficient_len`, `PriceType::Predef` vs `Dynamic`, история статистики после `rescale_freqs`/`add_sequence_stats`, длина run `1..4095`, префикс (литералы/dict), offsets/rep. Фиксировать максимум `run_seqs` на чистом run. Если максимум `> 2`, но `< 150` — proof должен быть про границу `< 150`, а не про `≤ 2`; если `≥ 150` — claim ложен, искать frame-level golden.
2. **Лемма цен** (если максимум `≤ 2`): доказать, что вторая match в `set_match_prices` (`src/compress/strategy/btopt_price/mod.rs:504-559`) никогда не строго дешевле initial stretch из `set_initial_match_prices` (`:430-473`) на уже покрытых позициях — границы приростов `get_match_price` (`:311-335`) по `ml_code`/`off_code`, стоимость `lit_length_price(0)`, монотонность по `mlen`, недостижимость `maybe_goto_last` при `max_ml <= sufficient_len` (`src/compress/strategy/btopt_sequences/opt.rs:137-164`). Сюда же — `fix_with_one_literal` и early-abort `opt_level == 0`.
3. **Фиксация**: proof в `docs/11.3-strategies-split.md` §11.3.8.6 (разделив точное доказательство от эмпирики), pinning-тесты на parser-уровне (не только fabricated store). Стоп, если лемма ложна — отчёт с контрпримером, без утверждения недостижимости.

## B. API-expansion upstream

Порядок по зависимостям, а не по размеру. Каждый батч: probe C-поведения → failing test → реализация → feature matrix → `./checks.sh` → коммит; стоп при конфликте с Sans-I/O / минимальностью публичного API, с отчётом вместо подделки.

1. **Incremental decompression core** — `nextSrcSize` / `decompressContinue` / `decompressBegin` (bufferless streaming, `decompressContinueWithoutBegin`). Основание для всех streaming-батчей. Дизайн: Sans-I/O, caller-owned buffers, без eager read-all; портировать bufferless + byte-by-byte + split-header сценарии.
   - **B.1.1 done:** C probe + design (`target/probe-b1/design.md`, gitignored): no `decompressContinueWithoutBegin` / `ZSTD_CONTINUE` in C 1.6.0; exact `srcSize` (raw partial only); poison on errors except `srcSize` mismatch.
   - **B.1.2 done:** internal `pub(crate)` `IncrementalDecoder` in `src/decompress/incremental.rs` (`new`/`begin`/`next_src_size`/`next_input`/`decompress_continue`/`reset`), 19 unit tests; existing `Decoder`/`Decompressor` unchanged. Divergences recorded in code: all `dst` errors poison (C raw `dst` retryable); `reset` → `Uninitialized` (C preserves stage); single-segment FCS-0 verified to match C (`parse_header`, no change).
   - **B.1.3 deferred:** public bufferless API shape needs owner decision; byte-by-byte feeding needs buffering (B.3 `decompressStream`-style wrapper), not the core.
2. **Dictionary set** — `refDDict` / `refMultipleDDicts` / `refPrefix` / `reset` (multi-DDict, `FUZ_pfx_*`, session reset, rejected header). Строится на state-модели декодера из шага 1; `reset`/`refPrefix` — отдельными подбатчами.
   - **B.2.1 done:** C probe + design (`target/probe-b2/design.md`, gitignored): set lookup per complete header, duplicate `dictID` replaces, ID 0 is a real key, `refPrefix` single-use, reset directives.
   - **B.2.2a done:** internal `pub(crate)` `DictSet` / `Registration` on `IncrementalDecoder` (`src/dict/state.rs`, `src/decompress/incremental.rs`): `ref_dict` / `ref_prefix` guarded by `Uninitialized|FrameComplete`, `begin` as explicit-dict entry, deferred selection at `DecodeFrameHeader` (prefix loaded on selection, not at `begin`), `reset_session_only` / `reset_parameters` / `reset` = `session_and_parameters`, prefix consumed on first `FrameComplete` (incl. skippable) or reset-after-start, strict header-ID check (nonzero header ID with installed dictID 0 rejected). Raw/prefix/ID-0 only; no public API. Full-magic dicts still load only `dict_prefix` / dictID — full-dict entropy (tables / rep seeding) is **not** claimed.
   - **B.2.2b done:** internal `build_dict_entropy` (`src/dict/state.rs`: Huffman + OFF/ML/LL NCount via `parse_ncount_body`/`FseDecoder::new_with_base`, 12-byte reps, `HuffmanDecoder::new` table_log-12 check; all errors `InvalidDictionary`) seeded in `IncrementalDecoder::decode_frame_header` after selection + ID check (Prepared/full-magic only; `Raw` stays unseeded). Tests: discriminating rep frame (`XAAAXAAAX`), first-block mode-3 / treeless, second-block overwrite, raw-dict `REP_START`, builder corrupt-header cases. **Known gap:** bulk `decompress_frame_with_dict` (`src/decompress/frame/mod.rs`) still uses `REP_START` and no `huf_weights` seed — first-block repeat/treeless frames via `Decoder`/`decompress` remain broken; out of B.2.2b scope.
3. **Stable buffers / `compressStream2` / `decompressStream`** — `stableInBuffer`/`stableOutBuffer`, `_c_stableInBuffer` compat, `getParameter`, `estimate*`/`sizeof_*`, `srcSizeHint`, `maxBlockSize` (PR#3418). Строится на incremental core.
   - **B.3.1 done:** C probe + design (`target/probe-b3/design.md`, gitignored): `decompressStream` accumulates 1-byte feeds in `headerBuffer`/`inBuff`, returns 0 (complete+flushed) / 1 (unflushed) / next-input hint; stableOut checked by `dst` pointer+`pos`+`size`; buffered compressor cannot be a thin wrapper over whole-frame `encode_frame_into_out` (deferred, см. design §3.2).
   - **B.3.2a done:** internal `pub(crate)` `BufferedDecompressor` in `src/decompress/buffered.rs` wrapping `IncrementalDecoder`: `in_buf` accumulates until `next_src_size()`, decode scratch sized to effective block cap (`min(window_size, 131072)` after header), staged output flushed to caller `dst`; `feed(src, dst) -> {consumed, produced, hint, frame_complete}` (hint 0 only when complete+flushed, 1 when unflushed, else `next_src_size + blockHeader preload - pending`). Auto-`begin_with_registration` after `FrameComplete`; pass-through `begin`/`ref_dict`/`ref_prefix`/resets. Minimal accessors on `IncrementalDecoder`: `stage`/`window_size`/`effective_block_cap`. 13 tests: byte-by-byte 5000 B, hint semantics, stableOut violation, multi-frame, dict via `ref_dict`/`begin`/`ref_prefix`, skippable, `dst` too small staged without poisoning the core, partial feeds accumulating exact core chunks. No public API.
   - **B.3.2b done (internal plumbing only, no public API):** `CParameter::StableInBuffer`/`StableOutBuffer`/`SrcSizeHint`/`MaxBlockSize` and `DParameter::StableOutBuffer`/`MaxBlockSize` via existing `set_parameter`; internal stored-value set/get helpers return the stored value, defaults 0; bounds: `maxBlockSize` 0 or 1024..=131072 (C `BLOCKSIZE_MAX_MIN`/`BLOCKSIZE_MAX`), `srcSizeHint` 0..=INT_MAX. `MaxBlockSize` wired into `make_frame_settings`/`FrameSettings.block_size_max` (serial + chunk paths; `resolve_header` applies `MIN(config, window)`) and bulk `settings_for`; encoder blocks `<=` cap. `IncrementalDecoder` stores `max_block_size`/`stable_out_buffer`, shrinks `effective_block_cap` at header time, rejects decoded blocks over the cap (`InvalidBlock`), and guards `set_d_parameter` to `Uninitialized`/`FrameComplete` (C `zdss_init`); `BufferedDecompressor` delegates. `StableInBuffer`/`StableOutBuffer`/`SrcSizeHint` are stored only — no fake effect (whole-frame path resolves params from `data.len()`). Eager decoders store `MaxBlockSize` without enforcing it. MT job paths keep `maxBlockSize` default (0) — deferral recorded.
   - **Divergences / deferrals (B.3.2a):** hint is advisory only (C split-header formula not reproduced); staged output is a growable queue, not C's ring `outBuff`; stableOut check persists by first `dst` pointer+length until reset/`begin` (C: until reset); no stable `dstSize` FCS check (needs `content_size`). `maxBlockSize` plumbing landed in B.3.2b (see below); buffered compressor (B.3.3), public `getParameter`/`estimate*`/`sizeof_*` and public stable-buffer enforcement deferred.
4. **Sequence / FSE writer + public `SeqStore`** — `writeSequences` Compressed (NCount), `compressSequences`/validation, `blockSplitter` public, `get1BlockSummary`, `convertSequences_noRepcodes`. Самый большой internal exposure — только после 1–3, с отдельным аудитом публичной поверхности.
5. **decodecorpus dictionary finalize** — `genRandomDict` / `ZDICT_finalizeDictionary` (часть уже покрыта `dict::train::from_samples`); file-output corpus — только после FSE writer.
6. **MT job abandon** — отмена frame с job in progress; только после stable/incremental stream.

## Deferred (не блокеры)

- `highbit32` — deferred до стабильного `const TryFrom` (E0658 на rustc 1.101).
- MT LIFO при `nbWorkers > 1` — race-dependent в C по определению; документированная дивергенция.
- playTests multi-GB (`-g270000000` … `-g5000000000`), `--memory=`, `--auto-threads=physical/logical` — deferred, не входят в критерии закрытия DoD upstream.

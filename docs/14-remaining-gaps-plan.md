# 14 — План оставшихся gaps (price-теорема + API-expansion)

Status: planned (не начат; имплементация — отдельными последовательными субагентами)

Scope: два направления, подтверждённые владельцем после финального аудита Этапа 7 (HEAD `ab15b05`): (1) price-теорема Partition RLE, (2) API-expansion upstream. Приняты как deferred/дивергенция и не являются блокерами: `highbit32` (deferred до стабильного `const TryFrom`, `E0658` на rustc 1.101), MT LIFO при `nbWorkers > 1` (race-dependent в C по определению, Rust — детерминированный job-index), playTests multi-GB (`-g270000000` … `-g5000000000`), `--memory=`, `--auto-threads=physical/logical`.

## Принципы

- Субагенты **строго последовательно**, никогда параллельно; каждый коммитит свою работу; push — только по явному разрешению владельца.
- TDD: тест/фикстура сначала, затем реализация. После каждой партии — `./checks.sh` (exit 0).
- Доки обновляются в той же партии, что и код.
- Probe сначала: C-поведение проверяется до кода; при конфликте с Sans-I/O / минимальностью публичного API — стоп с отчётом, без подделки.

## A. Price-теорема Partition RLE

Цель: превратить short-run «price-аргумент» из `docs/11.3-strategies-split.md` §11.3.8.6 в доказательство или найти контрпример.

1. **Поиск контрпримера / верхней границы** (инструментированные Rust/C probes в `target/`): перебор `opt_level`, `target_length`/`sufficient_len`, `PriceType::Predef` vs `Dynamic`, история статистики после `rescale_freqs`/`add_sequence_stats`, длина run `1..4095`, префикс (литералы/dict), offsets/rep. Фиксировать максимум `run_seqs` на чистом run. Если максимум `> 2`, но `< 150` — proof должен быть про границу `< 150`, а не про `≤ 2`; если `≥ 150` — claim ложен, искать frame-level golden.
2. **Лемма цен** (если максимум `≤ 2`): доказать, что вторая match в `set_match_prices` (`src/compress/strategy/btopt_price/mod.rs:504-559`) никогда не строго дешевле initial stretch из `set_initial_match_prices` (`:430-473`) на уже покрытых позициях — границы приростов `get_match_price` (`:311-335`) по `ml_code`/`off_code`, стоимость `lit_length_price(0)`, монотонность по `mlen`, недостижимость `maybe_goto_last` при `max_ml <= sufficient_len` (`src/compress/strategy/btopt_sequences/opt.rs:137-164`). Сюда же — `fix_with_one_literal` и early-abort `opt_level == 0`.
3. **Фиксация**: proof в `docs/11.3-strategies-split.md` §11.3.8.6 (разделив точное доказательство от эмпирики), pinning-тесты на parser-уровне (не только fabricated store). Стоп, если лемма ложна — отчёт с контрпримером, без утверждения недостижимости.

## B. API-expansion upstream

Порядок по зависимостям, а не по размеру. Каждый батч: probe C-поведения → failing test → реализация → feature matrix → `./checks.sh` → коммит; стоп при конфликте с Sans-I/O / минимальностью публичного API, с отчётом вместо подделки.

1. **Incremental decompression core** — `nextSrcSize` / `decompressContinue` / `decompressBegin` (bufferless streaming, `decompressContinueWithoutBegin`). Основание для всех streaming-батчей. Дизайн: Sans-I/O, caller-owned buffers, без eager read-all; портировать bufferless + byte-by-byte + split-header сценарии.
2. **Dictionary set** — `refDDict` / `refMultipleDDicts` / `refPrefix` / `reset` (multi-DDict, `FUZ_pfx_*`, session reset, rejected header). Строится на state-модели декодера из шага 1; `reset`/`refPrefix` — отдельными подбатчами.
3. **Stable buffers / `compressStream2` / `decompressStream`** — `stableInBuffer`/`stableOutBuffer`, `_c_stableInBuffer` compat, `getParameter`, `estimate*`/`sizeof_*`, `srcSizeHint`, `maxBlockSize` (PR#3418). Строится на incremental core.
4. **Sequence / FSE writer + public `SeqStore`** — `writeSequences` Compressed (NCount), `compressSequences`/validation, `blockSplitter` public, `get1BlockSummary`, `convertSequences_noRepcodes`. Самый большой internal exposure — только после 1–3, с отдельным аудитом публичной поверхности.
5. **decodecorpus dictionary finalize** — `genRandomDict` / `ZDICT_finalizeDictionary` (часть уже покрыта `dict::train::from_samples`); file-output corpus — только после FSE writer.
6. **MT job abandon** — отмена frame с job in progress; только после stable/incremental stream.

## Deferred (не блокеры)

- `highbit32` — deferred до стабильного `const TryFrom` (E0658 на rustc 1.101).
- MT LIFO при `nbWorkers > 1` — race-dependent в C по определению; документированная дивергенция.
- playTests multi-GB (`-g270000000` … `-g5000000000`), `--memory=`, `--auto-threads=physical/logical` — deferred, не входят в критерии закрытия DoD upstream.

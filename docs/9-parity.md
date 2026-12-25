# 9: Parameter parity и остаточные gaps

Статус: pending

Цель: закрыть все remaining gaps по CParameter / API-паритету с референсом (C reference implementation / zstd-rs), которые не привязаны к experimental-вариантам.

Scope (feature-parity, non-experimental):
- **9.1 — Parameter parity.** Реализовать все неэкспериментальные CParameter-варианты, которых rustdz не поддерживает (сейчас возвращают `NotYetImplemented`), включая MT-параметры JobSize / OverlapSizeLog; убрать `NbWorkers` из публичного enum (отдельный публичный путь остаётся `multithread()`); new public error variant `Error::NotYetImplemented`; stale-scaffold comments cleanup.
- **9.2 — Row-scaffold persistence.** Tag-table и 8-entry hash-cache в greedy_row/lazy_row/lazy2_row должны создаваться per-job (сохраняются между вызовами в рамках job/фрейма), как в C, а не свежо на каждый вызов.
- **9.3 — Divergences и stale comments.** Записать в docs как divergence/решение: NbWorkers=None/Some(0)/Some(N) semantics, JobSize/OverlapSizeLog clamping, MT-only параметров ignore в non-MT пути; убрать устаревшие scaffold-комментарии.

Не scope: все experimental-варианты zstd-rs (RSyncable, ForceMaxWindow, ForceAttachDict, LiteralCompressionMode, SrcSizeHint, EnableDedicatedDictSearch, StableInBuffer, StableOutBuffer, BlockDelimiters, ValidateSequences, UseBlockSplitter, UseRowMatchFinder, DeterministicRefPrefix, PrefetchCDictTables, EnableSeqProducerFallback, MaxBlockSize, SearchForExternalRepcodes, Format? (Format — ок, уже поддержан) — явно НЕ задачи.

Ключевые решения (подтверждены владельцем):
- `NbWorkers` — УДАЛЯЕТСЯ из `CParameter` (public API можно менять, у библиотеки нет потребителей). Публичный MT-toggle остаётся единственным — `multithread(Option<u32>)`: `None` = single-thread (аналог zstd `--single-thread`), `Some(0)` = auto-resolve (аналог zstd `-T0`: `available_parallelism()`), `Some(n)` = `-TN`.
- `Error::NotYetImplemented` — новый вариант общего error type; заменяет `Error::InvalidArgument("parameter not implemented")` для всех мест, где нет feature-parity (кроме experimental — их вообще не реализуем). `Unsupported` НЕ добавляем (не существует); experimental не возвращает error, варианта нет в enum.
- `JobSize` / `OverlapSizeLog`: silently ignore в non-MT путях (без ошибки); clamp по C-reference (JobSize: 0 = default; 0<value<512 KB → 512 KB; clamp to 0..ZSTDMT_JOBSIZE_MAX = 256 MB (32-bit) / 1024 MB (64-bit); OverlapSizeLog: 0 = strategy default; clamp 0..9); applied only при worker threads (MT path). Verified в [9.1.2-bounds-audit.md](9.1.2-bounds-audit.md).

Subtasks:
- [ ] 9.1 — Parameter parity ([9.1-parameter-parity.md](9.1-parameter-parity.md)); подзадачи:
  - [ ] 9.1.1 — Error::NotYetImplemented ([9.1.1-error-notyetimplemented.md](9.1.1-error-notyetimplemented.md))
  - [x] 9.1.2 — Bounds audit ([9.1.2-bounds-audit.md](9.1.2-bounds-audit.md))
  - [ ] 9.1.3 — CParams wire-through (HashLog/ChainLog/SearchLog/MinMatch/TargetLength) ([9.1.3-cparams-wire.md](9.1.3-cparams-wire.md))
  - [ ] 9.1.4 — NbWorkers removal ([9.1.4-nbworkers-removal.md](9.1.4-nbworkers-removal.md))
  - [ ] 9.1.5 — LDM-параметры wire-through ([9.1.5-ldm-wire.md](9.1.5-ldm-wire.md))
  - [ ] 9.1.6 — MT-параметры JobSize/OverlapSizeLog ([9.1.6-mt-params.md](9.1.6-mt-params.md))
  - [ ] 9.1.7 — Golden byte-exact verify ([9.1.7-golden-verify.md](9.1.7-golden-verify.md))
- [ ] 9.2 — Row-scaffold persistence ([9.2-row-scaffold.md](9.2-row-scaffold.md)); подзадачи:
  - [ ] 9.2.1 — Row-scaffold persistence impl ([9.2.1-persistence.md](9.2.1-persistence.md))
  - [ ] 9.2.2 — Golden verification ([9.2.2-golden-check.md](9.2.2-golden-check.md))
- [ ] 9.3 — Divergences + stale scaffold comments ([9.3-divergences-comments.md](9.3-divergences-comments.md)); подзадачи:
  - [ ] 9.3.1 — Stale comments + divergences doc ([9.3.1-stale-comments.md](9.3.1-stale-comments.md))

Definition of done:
- All non-experimental CParameter variants supported (stream + bulk + MT path).
- Golden byte-exact tests green (tests/golden_mt.rs, tests/port_zstd_rs_*, golden_mt fixtures).
- Divergences записаны в docs (this phase + rfc-amendments/5.4.3 consistency).
- `./checks.sh` green; `docs/README.md` обновлён.

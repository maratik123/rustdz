# 15 — Разделение на crate: core / zstd-rs-compat / c-compat / cli

Status: planned (имплементация — отдельной сессией субагентами; этот файл — только план)

## Принцип

Ядро **не** 1:1 с C. Faithful port rule (см. `AGENTS.md`): сохранять видимое поведение (параметры, решения стратегий, фреймы), не буквальный код C. C-специфика (exact-feed, poison, hints, stable-buffer pointer-identity) живёт только в `c-compat`; API близкое к `zstd` crate — в `zstd-rs-compat`; алгоритм — в `core` (Sans-I/O, caller-owned buffers, `pub(crate)`-cores из B.1–B.6 становятся `pub` внутри workspace).

## Целевая структура

```
Cargo.toml            # workspace root: [workspace] members = ["crates/core", "crates/zstd-rs-compat", "crates/c-compat", "crates/cli"]; workspace lints (existing); no dependencies
crates/core/
  Cargo.toml         # package rustdz-core, edition 2024, rust-version 1.101; deps: thiserror, tinyvec, xxhash-rust, futures-io/pin-project-lite/atomic-waker/rayon (optional, features std/async/parallel/rayon)
  src/              # moved from src/: cancel.rs, common.rs, format/, compress/, decompress/, dict/, parameters.rs, workspace.rs, frame_toggles.rs, error.rs, write_buf.rs
  src/lib.rs        # pub modules: format, compress, decompress, dict, parameters, error, write_buf, cancel; IncrementalDecoder/IncrementalCompressor/BufferedDecompressor/external/finalize become pub (workspace-internal API)
  tests/            # unit tests stay in src/** (#[cfg(test)]); integration tests: tests/*.rs that only exercise core internals; tests/data/ stays at repo root (shared fixtures; generator scripts in tests/data/scripts/)
crates/zstd-rs-compat/
  Cargo.toml       # package zstd-rs-compat (crate name rustdz? — decide at implementation; lib name zstd_rs_compat), depends on rustdz-core (path)
  src/            # moved from src/: bulk/, stream/, dict training facade (train.rs), lib.rs re-exporting core Error/parameters + bulk/stream API
  tests/          # tests/upstream_*.rs, tests/golden_*.rs, tests/*.rs exercising public bulk/stream API
crates/c-compat/
  Cargo.toml       # package c-compat (crate name zstd_c_compat), depends on rustdz-core (path)
  src/            # DCtx/CCtx wrappers over core IncrementalDecoder/IncrementalCompressor/BufferedDecompressor/external/finalize: nextSrcSize, decompressContinue, decompressBegin, compressStream2, stable buffers, SeqStore/compressSequences, getParameter/estimate*/sizeof_*, refDDict/refMultipleDDicts/refPrefix, finalize/genRandomDict
  tests/          # C-semantics tests: exact-feed, poison, hints, stableOut, SeqStore round-trips, dictID set
crates/cli/
  Cargo.toml       # package zstd-cli, [[bin]] name = "zstd", depends on zstd-rs-compat (and/or c-compat)
  src/main.rs     # CLI flags -> compat API; no algorithm code
```

## Правила

- Root `Cargo.toml` становится workspace-only (без `[package]`/`[dependencies]`); `checks.sh`/`coverage.sh` уже используют `--workspace` — обновить только feature-matrix (`cargo test --workspace --features ...` per member).
- `Cargo.toml` каждого crate self-contained; local `path` deps only; **не** зависеть от `zstd-rs/` (gitignored, read-only).
- `unsafe` запрещён во всех crates (`forbid(unsafe_code)`); `unwrap`/`expect`/`panic!`/`assert!` в product code — запрещены; public errors — `Error` (core), `io::Error` только на `Read`/`Write` границах.
- Fixtures: `tests/data/` остаётся в корне репо (tracked); generator scripts — там же; `cargo clean` не должен ломать тесты.
- Public API: только entry points consumers call; всё остальное `pub` только внутри workspace (`pub` в core = workspace-internal, не обещание стабильности).
- `highbit32`, MT LIFO `nbWorkers > 1`, playTests multi-GB / `--memory=` / `--auto-threads` — deferred, не блокеры split.

## Этапы (последовательные субагенты, каждый коммитит)

1. **Workspace scaffolding** — root `Cargo.toml` -> workspace; `crates/core` с текущим `src/` (git mv); `checks.sh`/`coverage.sh` на `--workspace`; `./checks.sh` exit 0. Никаких изменений кода.
2. **core visibility** — internal `pub(crate)` cores (IncrementalDecoder, IncrementalCompressor, BufferedDecompressor, external, finalize, DictSet) -> `pub` в core; `compress`/`decompress` internals остаются `pub` (как сейчас); тесты core остаются в `src/**`.
3. **zstd-rs-compat** — `bulk/` + `stream/` + dict-training facade переезжают; `lib.rs` re-export'ит core `Error`/`parameters`; integration tests (`upstream_*`, `golden_*`) переезжают; `./checks.sh` exit 0.
4. **c-compat** — DCtx/CCtx + SeqStore + getParameter/estimate/sizeof + dict ref* поверх core (TDD: exact-feed/poison/hints/stableOut); public shape — только из этого crate.
5. **cli** — бинарь `zstd` поверх compat; smoke tests (compress/decompress round-trip через CLI).
6. **Final audit** — `docs/14` + `docs/15` статусы, coverage на финальном HEAD, `docs/README.md` index.

## Не входит

- Public API shape до split (B.1.3/B.3/B.4/B.5/B.6 deferred) — public API реализуется в `c-compat`/`zstd-rs-compat` после split, не до него.
- Streaming-MT abandon, bulk dict-entropy path, MT job `maxBlockSize` — deferred (см. `docs/14`).
- Partition RLE short-run proof — unproven (см. `docs/11.3-strategies-split.md` §11.3.8.6); split не меняет verdict.

# 15 — Разделение на crate: core / zstd-rs-compat / c-compat / cli

Status: done (Option B — core самодостаточен; имплементация — последовательными субагентами по `docs/15.1`–`docs/15.6`; закрытие — финальный аудит `docs/15.6-final-audit.md`)

## Принцип (Option B)

Ядро **не** 1:1 с C. Faithful port rule (см. `AGENTS.md`): сохранять видимое поведение (параметры, решения стратегий, фреймы), не буквальный код C. Core — самодостаточный: содержит алгоритм + `bulk`/`stream`/`dict`/`format`/`parameters` (всё текущее `src/`), low-level `Incremental*`/`BufferedDecompressor`/`external`/`finalize`. Package/lib core — `rustdz` (имя текущего crate, сохраняется). Новые потребители пользуются `rustdz`; CLI — только `rustdz` (bin `rustdz`). `zstd-rs-compat` — тонкий re-export (lib name `zstd` — оригинальное имя `zstd` crate, настоящий drop-in: `bulk`/`dict`/`stream` + top-level). `c-compat` — тонкие врапперы `DCtx`/`CCtx` над core low-level API (exact-feed, poison, hints, stable-buffer pointer-identity). C-специфика живёт только в `c-compat`; `bulk`/`stream` **не** переезжают в compat. Дублирования lib name `rustdz` в core и compat **не** допустимы — проверено на scratch-workspace (Cargo терпит, но `use rustdz::` внутри compat неоднозначен).

## Целевая структура

```
Cargo.toml            # workspace root: [workspace] members = ["crates/core", "crates/zstd-rs-compat", "crates/c-compat", "crates/cli"]; workspace lints (existing); no [package]/[dependencies]
crates/core/
  Cargo.toml         # package rustdz, edition 2024, rust-version 1.101; deps: thiserror, tinyvec, xxhash-rust, futures-io/pin-project-lite/atomic-waker/rayon (optional, features std/async/parallel/rayon); dev-deps + [[bench]] as today
  src/              # git mv of src/ (all: bulk/, stream/, dict/, format/, compress/, decompress/, cancel.rs, common.rs, parameters.rs, workspace.rs, frame_toggles.rs, error.rs, write_buf.rs, parallel/)
  benches/         # git mv of benches/ (histogram, workspace_reuse; rustdz:: imports unchanged)
  tests/           # only tests using rustdz::compress::encode_frame / internals (compress.rs, corrupted_inputs.rs); unit tests stay in src/** (#[cfg(test)])
crates/zstd-rs-compat/
  Cargo.toml       # package zstd-rs-compat, [lib] name = "zstd", depends on rustdz (path); features std/async/parallel/rayon forwarding to core
  src/lib.rs       # thin re-export only: rustdz::{bulk, dict, stream, format, parameters, error, write_buf, parallel}; top-level compress_bound/compression_level_range/DEFAULT_COMPRESSION_LEVEL/CancelFlag/Async*/stream functions. No code.
  tests/          # all current tests/*.rs except the two core-internal ones; tests/common/ (format-only); rustdz:: -> zstd:: rename
crates/c-compat/
  Cargo.toml       # package c-compat, lib zstd_c_compat, depends on rustdz (path); no features (std only)
  src/            # DCtx/CCtx wrappers over core IncrementalDecoder/IncrementalCompressor/BufferedDecompressor/external/finalize: nextSrcSize, decompressContinue, decompressBegin, compressStream2, stable buffers, SeqStore (internal re-export, public shape deferred), getParameter/estimate*/sizeof_*, refDDict/refMultipleDDicts/refPrefix, finalize/genRandomDict (deferred byte-parity)
  tests/          # C-semantics tests: exact-feed, poison, hints, stableOut, SeqStore round-trips, dictID set
crates/cli/
  Cargo.toml       # package zstd-cli, [[bin]] name = "rustdz", depends on rustdz only (no compat)
  src/main.rs     # CLI flags -> core bulk/stream/Incremental* API; no algorithm code
tests/data/         # stays at repo root (shared fixtures; generator scripts in tests/data/scripts/)
```

## Правила

- Root `Cargo.toml` становится workspace-only; `checks.sh`/`coverage.sh` уже используют `--workspace` — обновить feature matrix per `-p` (см. `docs/15.1`).
- `Cargo.toml` каждого crate self-contained; local `path` deps only; **не** зависеть от `zstd-rs/` (gitignored, read-only).
- `unsafe` запрещён во всех crates (`forbid(unsafe_code)`); `unwrap`/`expect`/`panic!`/`assert!` в product code — запрещены; public errors — `Error` (core), `io::Error` только на `Read`/`Write` границах.
- Fixtures: `tests/data/` остаётся в корне репо (tracked); `CARGO_MANIFEST_DIR`-based paths в core unit tests → `../../tests/data/...`.
- Public API core = workspace-internal superset (Incremental*, workspace, compress/decompress internals — не обещание стабильности); compat — curated drop-in subset.
- `highbit32`, MT LIFO `nbWorkers > 1`, playTests multi-GB / `--memory=` / `--auto-threads` — deferred, не блокеры split.

## Этапы (последовательные субагенты, каждый коммитит)

- [x] **Workspace scaffolding** — `docs/15.1`
- [x] **core visibility** — `docs/15.2`
- [x] **zstd-rs-compat (тонкий re-export)** — `docs/15.3`
- [x] **c-compat (тонкие DCtx/CCtx)** — `docs/15.4`
- [x] **cli на core** — `docs/15.5`
- [x] **Final audit** — `docs/15.6`

## Не входит

- Public API shape до split (B.1.3/B.3/B.4/B.5/B.6 deferred) — public API реализуется в `c-compat`/`zstd-rs-compat` после split, не до него.
- Streaming-MT abandon, bulk dict-entropy path, MT job `maxBlockSize` — deferred (см. `docs/14`).
- Partition RLE short-run proof — unproven (см. `docs/11.3-strategies-split.md` §11.3.8.6); split не меняет verdict.

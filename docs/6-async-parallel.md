# Phase 6: Async, concurrency and cancellation (Cargo features)

Статус: done — 6.1–6.8 done (см. `6.8-mt-parity.md`)

Цель: заложить архитектурный каркас для async-обёрток, многопоточности и
отмены долгих операций — без раздвоения кода (один Sans-I/O автомат) и без
блокирующих вызовов внутри `poll_*`. Фочи аддитивны и не конфликтуют при
одновременном включении.

## Cargo feature matrix

```toml
[features]
default = ["std"]
std = []
async = ["std", "dep:futures-io", "dep:pin-project-lite"]
parallel = ["std", "dep:atomic-waker"]
rayon = ["parallel", "dep:rayon"]

[dependencies]
futures-io = { version = "0.3", optional = true }
pin-project-lite = { version = "0.2", optional = true }
atomic-waker = { version = "1.1", optional = true }
rayon = { version = "1.10", optional = true }
```

## Subtasks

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

## Архитектура (решения зафиксированы)

- Sans-I/O ядро остаётся на месте в `src/compress/` и `src/bulk/` — чисто
  архитектурное выделение, без переименования/переноса файлов.
- Токен отмены: `CancelFlag` — zero-cost newtype over
  `core::sync::atomic::AtomicBool` (`#[repr(transparent)] pub struct CancelFlag`).
  Варианты `NEVER` (статика) и `Arc<AtomicBool>` клонируются воркерам.
  Метод `cancel.is_cancelled()` инкапсулирует memory ordering.
- `Error::Cancelled` — новый публичный вариант; маппится в
  `io::Error::new(io::ErrorKind::Interrupted, err)`.
- Публичный тип `CancelToken` НЕ вводится: отмена выражается Drop самой
  обёртки (внутренний `Arc<AtomicBool>` очереди). Опционально:
  `AsyncEncoder::cancel(&self)` и `AsyncEncoder::with_cancel_flag(inner, flag)`.
- I/O-обёртки тонкие: `Encoder<W: Write>` / `Decoder<R: Read>` над ядром;
  async-пары `AsyncEncoder<W: futures_io::AsyncWrite>` /
  `AsyncDecoder<R: futures_io::AsyncRead>` — зеркально.
- `parallel` — трейт `BlockExecutor` + кольцевой буфер; sync и async обёртки
  используют ту же очередь.
- `AsyncEncoder`/`Encoder` принимают `Arc<dyn BlockExecutor>`; дефолт —
  `SequentialExecutor` (100% обратная совместимость). `RayonExecutor` — под
  `#[cfg(feature = "rayon")]`, метод `with_rayon(writer)`.
- Sync-продюсер паркуется на ожидании свободного слота; async-продюсер не
  паркуется — возвращает `Poll::Pending`.

## Order of implementation

6.1 → 6.2 → 6.3 → 6.3.1 → 6.4 → 6.5 → 6.6 → 6.7 → 6.8

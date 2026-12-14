# Phase 6: Async, concurrency and cancellation (Cargo features)

Статус: not started

Цель: заложить архитектурный каркас для async-обёрток, многопоточности (parallel)
и отмены долгих операций, без раздвоения кода (один конечный автомат Sans-I/O)
и без блокирующих вызовов внутри `poll_*`. Фочи аддитивны, не конфликтуют при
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

- `default` — только `std`, без зависимостей.
- `async` — Sans-I/O ядро + async-стримы (1 поток), без привязки к рантайму
  (строгий `#[cfg(feature = "async")]`).
- `parallel` — `BlockExecutor` + кольцевой буфер + отмена; бэкенд независим
  от rayon/ОС.
- `rayon` — готовый бэкенд над `parallel`.
- Матрица проверок в `checks.sh`: `--no-default-features`, `async`, `parallel`,
  `async,rayon`.

## Шаг 1. Sans-I/O ядро + токен отмены

- Добавить в ядро лёгкую проверку отмены: передавайте
  `&AtomicBool` (или `impl Fn() -> bool`) в `compress_chunk` /
  `decompress_chunk`, или храните внутри `CompressorContext`.
  В однопоточном режиме компилятор оптимизирует проверку в константу `false`.
- Точки проверки отмены:
  - в начале `compress_chunk` / `decompress_chunk`;
  - на границе блоков zstd (каждые 128 КБ). При срабатывании —
    `Err(Error::Cancelled)`.
- Требуется новый вариант `Error::Cancelled` (добавить в `src/error.rs`).
- Изолировать I/O: синхронные `Encoder<W: Write>` / `Decoder<R: Read>` —
  только тонкие обёртки над Sans-I/O автоматом.

## Шаг 2. Абстракция исполнителя (BlockExecutor)

Под `#[cfg(feature = "parallel")]`:

```rust
pub trait BlockExecutor: Send + Sync {
    fn execute<F>(&self, job: F)
    where F: FnOnce() + Send + 'static;
}
```

Встроенные бэкенды:
- `SequentialExecutor` — вызывает `job()` синхронно в текущем потоке; дефолт.
- `RayonExecutor` (под `#[cfg(feature = "rayon")]`) — `rayon::spawn(job)`.

Трейт независим от rayon и ОС — позволяет в будущем подключить Web Workers
(WASM).

## Шаг 3. Ring Buffer + Cancellation (JobSlot)

Кольцевой буфер размера `N = num_threads * 2` заменяет `std::sync::mpsc`.
Решает: упорядочивание чанков, backpressure, неблокирующее ожидание.

```rust
struct JobSlot {
    state: AtomicU8,   // 0 = FREE, 1 = IN_PROGRESS, 2 = READY
    data: Mutex<Option<Result<CompressedChunk, Error>>>,
    ready_waker: AtomicWaker,
    sync_waiter: Mutex<Option<std::thread::Thread>>,
}
```

- Структура очереди хранит `head`/`tail` (разница ≤ N), `free_slot_waker: AtomicWaker`
  и `free_slot_sync: Mutex<Option<Thread>>` — для пробуждения продюсера,
  когда потребитель освободил слот (READY → FREE).
- Жизненный цикл задачи:
  1. Продюсер кладёт входной буфер (и опционально overlap-словарь) в свободный слот,
     `state = IN_PROGRESS`, отправляет замыкание в `BlockExecutor`.
  2. Воркер: проверяет `cancel_flag.load(Acquire)` → если true, выходит;
     сжимает чанк (периодически проверяя cancel_flag); кладёт `Result` в
     `slot.data`, `state = READY` (`Release`), вызывает `ready_waker.wake()` и
     `unpark()` для `sync_waiter` (если есть).
- Отмена: управляющая структура очереди хранит `cancel_flag: Arc<AtomicBool>`;
  в `impl Drop` — `store(true, Release)`; незапущенные и выполняющиеся задачи
  завершаются досрочно.

## Шаг 4. Async обёртки (futures-io)

Под `#[cfg(feature = "async")]`. pin-project-lite для `AsyncWrite`/`AsyncRead`.

`AsyncEncoder::poll_write`:
- Накапливаем байты в чанк размера `job_size`.
- Когда чанк заполнен:
  - если свободного слота нет — регистрируем `free_slot_waker.register(cx.waker())`;
    сначала пытаемся дренировать готовые слоты из `tail` во внутренний `AsyncWrite`
    (через `ready!(this.inner.poll_write(...))`); если место не освободилось —
    `Poll::Pending`.
  - если слот свободен — отправляем задачу в `BlockExecutor`.

`AsyncEncoder::poll_close`:
- Отправляем остаток в последний слот.
- В цикле опрашиваем слоты от `tail` до `head`: IN_PROGRESS →
  `ready_waker.register(cx.waker())` + `Poll::Pending`; READY → пишем в inner.
- Дописываем zstd-эпилог фрейма и `ready!(this.inner.poll_close(cx))`.

## Шаг 5. Синхронные обёртки поверх той же очереди

Синхронный параллельный `Encoder<W: Write>` использует тот же кольцевой буфер.
Вместо AtomicWaker/Poll::Pending — записывает `std::thread::current()` в
`sync_waiter` и вызывает `std::thread::park()` (цикл с проверкой атомика state
от ложных пробуждений).

## Порядок внедрения и тестирования

1. **Этап 1** — Sans-I/O + токен отмены (`Error::Cancelled`, проверки на 128 КБ).
   Прогнать существующие тесты.
2. **Этап 2** — async для однопоточного режима (`--features async`). Тесты через
   `futures::executor::block_on` и `tokio` (через `tokio_util::compat`).
3. **Этап 3** — `BlockExecutor` + `JobSlot` кольцевой буфер
   (`--features parallel,rayon`). Проверить синхронный параллельный режим, замерить
   отсутствие утечек и работу `Drop` (отмены) на больших файлах.
4. **Этап 4** — матричная проверка в `checks.sh`
   (`cargo check --no-default-features`, `--features async`, `--features parallel`,
   `--features async,rayon`); убедиться, что внутри `poll_*` нет блокирующих
   вызовов.

## Требования к коду

- Без раздвоения: одна логика чанков/отмены используется sync и async обёртками.
- Никаких блокирующих вызовов внутри `poll_*`.
- `#[cfg(feature = ...)]` строго; `std` — обязателен для async/parallel (обе фичи
  зависят от `std`).
- Тесты-матрицы покрываются `--features async,parallel,rayon`.

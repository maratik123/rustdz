# 3 — Phase 3: Compression

Статус: in progress

## Цель

Реализация компрессии Zstandard-кадров (hash tables, match finding, entropy coding) и интеграция с bulk/stream API.

## Контекст

- Decompression реализован (Phase 2): `src/format/`, `src/decompress/`.
- zstd-rs — read-only reference (`zstd-rs/src`) для поведения, не для копирования кода.
- Round-trip tests (compress → decompress) отложены из 2.2 — Phase 3 обязан их покрыть.
- См. `docs/roadmap.md` (Phase 3) и `docs/plan.md`.

## Чеклист

- [x] 3.1 — compress core ([3.1-compress-core.md](3.1-compress-core.md))
- [ ] 3.2 — compress bulk API ([3.2-compress-bulk.md](3.2-compress-bulk.md))
- [x] 3.3 — compress stream write side ([3.3-compress-stream.md](3.3-compress-stream.md))
- [x] 3.4 — ported tests (round-trip) ([3.4-tests.md](3.4-tests.md))

## DoD

Compress → decompress round-trip via bulk API; stream write side implemented (или осознанно отложено).

## Примечание

Файлы не привязаны к имени модуля.

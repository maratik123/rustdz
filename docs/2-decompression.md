# 2 — decompression

Статус: done

## Цель

Модуль `decompress`: декодирование Zstandard-кадров (FSE/Huffman, literals и repeat blocks) и порт тестов декомпрессии.

## Чеклист

- [x] 2.1 — decompress ([2.1-decompress.md](2.1-decompress.md))
- [x] 2.2 — tests ([2.2-tests.md](2.2-tests.md))
- [x] 2.3 — fixes before Phase 3 ([2.3-fixes.md](2.3-fixes.md))
- [x] 2.4 — code-review fixes ([2.4-code-review-fixes.md](2.4-code-review-fixes.md))

## DoD

Valid frames decode; round-trip with known vectors. Round-trip deferred to Phase 3 (compression not implemented); decode-only coverage is complete in 2.2.

## Примечание

Модуль может состоять из субмодулей (`src/decompress/mod.rs`); файлы не привязаны к имени модуля.

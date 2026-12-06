# 2 — decompression

Статус: pending

## Цель

Модуль `decompress`: декодирование Zstandard-кадров (FSE/Huffman, literals и repeat blocks) и порт тестов декомпрессии.

## Чеклист

- [ ] 2.1 — decompress ([2.1-decompress.md](2.1-decompress.md))
- [ ] 2.2 — tests ([2.2-tests.md](2.2-tests.md))

## DoD

Valid frames decode; round-trip with known vectors.

## Примечание

Модуль может состоять из субмодулей (`src/decompress/mod.rs`); файлы не привязаны к имени модуля.

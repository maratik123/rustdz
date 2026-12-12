# 4 — dictionary API

Статус: planned

## Цель

Модуль `dict`: словарная компрессия/декомпрессия — подготовка словарей (`EncoderDictionary`/`DecoderDictionary`), обучение словарей (training: `from_continuous`/`from_samples`/`from_sample_iterator`/`from_files`) и интеграция с `Compressor`/`Decompressor` (bulk + stream).

## Чеклист

- [ ] 4.1 — dict implementation ([4.1-dict-api.md](4.1-dict-api.md))
- [ ] 4.2 — integration with compress/decompress ([4.2-dict-integration.md](4.2-dict-integration.md))
- [ ] 4.3 — port tests ([4.3-tests.md](4.3-tests.md))

## DoD

Compress/decompress with dictionary works; training functions return a usable dictionary; dict-aware bulk and stream compressors/decompressors work.

## Примечание

`as_cdict`/`as_ddict`/`from_cdict` остаются в Phase 5 ([5.3-dict-types.md](5.3-dict-types.md)) — у rustdz нет `CDict`/`DDict` типов.

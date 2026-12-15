# 7. Tests and DoD

Статус: planned

## Цель и исходные требования

1. Port every test that passes via the zstd-rs API that is not yet ported in earlier phases.
2. Port every Zstandard test that is not yet ported in earlier phases (C golden fixtures already ported in 2.2.5/2.2.6, 3.1.10, 6.8.5 are explicitly excluded from duplication).
3. Final DoD: all zstd-rs tests and all Zstandard tests pass in rustdz across all Cargo feature combinations and i686, with zero FFI dependencies (zstd-rs, zstd-safe, zstd-sys) in Cargo.toml.

## Мастер-чек-лист

- [x] 7.1 Инвентаризация и аудит тестов zstd-rs и upstream Zstandard ([7.1-inventory-and-audit.md](7.1-inventory-and-audit.md) — подзадачи 7.1.1/7.1.2)
  - [x] 7.1.1 — аудит zstd-rs API + сверка с текущим tests/ ([7.1.1-inventory-zstd-rs-api.md](7.1.1-inventory-zstd-rs-api.md))
  - [x] 7.1.2 — аудит upstream C zstd/tests/ ([7.1.2-inventory-upstream-c.md](7.1.2-inventory-upstream-c.md))
- [x] 7.2 Детерминированный генератор корпусов tests/common/datagen.rs ([7.2-deterministic-datagen.md](7.2-deterministic-datagen.md))
- [x] 7.3 Портирование всех недостающих тестов zstd-rs API: bulk, stream, dict ([7.3-port-zstd-rs-suite.md](7.3-port-zstd-rs-suite.md))
- [x] 7.4 Портирование сценариев upstream Zstandard: fuzzer.c, zstreamtest.c, playTests.sh ([7.4-port-upstream-zstd-suite.md](7.4-port-upstream-zstd-suite.md))
- [ ] 7.5 Портирование негативных и adversarial тестов (decodecorpus, bit-flip, truncation, OOM-защита) ([7.5-corrupted-and-adversarial-inputs.md](7.5-corrupted-and-adversarial-inputs.md))
- [ ] 7.6 Стресс-тесты конкурентности, async и Drop-отмены под нагрузкой ([7.6-async-parallel-stress.md](7.6-async-parallel-stress.md))
- [ ] 7.7 Финальный DoD-аудит (cargo tree, rustdoc, miri, ./checks.sh) и закрытие проекта ([7.7-final-dod-and-release-readiness.md](7.7-final-dod-and-release-readiness.md))

## Делимость работ (границы)

- 7.1 покрывает оба источника, разделённо: 7.1.1 — zstd-rs API тесты (src/ + tests/) + сверка с текущим tests/, 7.1.2 — upstream C-сценарии (zstd/tests/).
- 7.3 портирует тесты zstd-rs API (bulk/stream/dict). Существующие тесты в tests/ не переименовываются; 7.3 добавляет только новые файлы (tests/port_zstd_rs_*.rs).
- 7.4 портирует валидные сценарии upstream (fuzzer.c, zstreamtest.c, playTests.sh).
- 7.5 портирует все негативные сценарии (decodecorpus.c, truncation, bit-flip, adversarial, OOM-защита) — независимо от источника.
- 7.6 покрывает стресс async/parallel/Drop-отмены; не дублирует 6.7/6.8.5.
- 7.7 фиксирует финальные статус/коммит закрытия Phase 7 (без version bump, CHANGELOG, release notes).

## Цепочка запуска субагентов

1. Субагент 1 (7.1.1): аудит zstd-rs/ (src/ + tests/) + сверка с текущим tests/ -> docs/7.1.1-inventory-zstd-rs-api.md.
2. Субагент 2 (7.1.2): аудит upstream zstd/tests/ (fuzzer.c, zstreamtest.c, decodecorpus.c, playTests.sh, regression/) -> docs/7.1.2-inventory-upstream-c.md.
3. Оба 7.1.* субагента коммитятся до старта 7.2; docs/7.1-inventory-and-audit.md получает Статус: done только после 7.1.2.
4. Субагент 4 (7.2): tests/common/datagen.rs + unit-тесты -> коммит.
5. Субагент 5 (7.3.1): tests/port_zstd_rs_bulk.rs -> коммит.
6. Субагент 6 (7.3.2): tests/port_zstd_rs_stream.rs -> коммит.
7. Субагент 7 (7.3.3): tests/port_zstd_rs_dict.rs -> коммит.
8. Субагент 8 (7.4.1): tests/upstream_fuzzer.rs -> коммит.
9. Субагент 9 (7.4.2): tests/upstream_zstream.rs -> коммит.
10. Субагент 10 (7.5): tests/corrupted_inputs.rs -> коммит.
11. Субагент 11 (7.6): tests/async_parallel_stress.rs -> коммит.
12. Субагент 12 (7.7): аудит графа зависимостей, rustdoc, полный ./checks.sh + i686 -> закрытие Phase 7 и коммит.

Каждому субагенту в начале задачи передаётся соответствующий docs/7.x-*.md как входной контракт.

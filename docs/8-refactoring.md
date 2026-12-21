# 8. Refactoring and cleanup

Статус: done

## Цель
Инвентаризованный аудит (см. отчёт по Phase 8.1): устранить дублирование и
структурные проблемы в кодовой базе rustdz без изменения публичного API
(кроме явно отмеченных — RayonExecutor/cancel-semantics) и без изменения
поведения. 8.2 done; Фазы 8.N зарезервированы для дальнейших рефакторингов и оптимизаций;
здесь создаётся только 8.1.

## Задачи

- [x] 8.1 — Локальный рефакторинг high-value-рисков (этот документ)
  - [x] 8.1.1 — RayonExecutor: исправить execute (rayon::spawn(job).wait())
  - [x] 8.1.2 — RingBuffer::Drop: wake parked threads + cancel checks в циклах wait/poll
  - [x] 8.1.3 — Один frame-walk helper в decompress/frame.rs (4 потребителя)
  - [x] 8.1.4 — Общий apply_cparam/apply_dparam для set_parameter (write.rs/read.rs)
  - [x] 8.1.5 — make_frame_settings/make_owned_frame_input + base-state builder для конструкторов
  - [x] 8.1.6 — emit_final_frame из flush_parallel/do_finish_parallel
  - [x] 8.1.7 — Общий dispatch_and_drain + poll_write_slice для write.rs/sync_parallel.rs/async_io.rs
  - [x] 8.1.8 — Единый RepeatMode + FseEntropy::confirm_after_block
  - [x] 8.1.9 — train_from_iter для dict.rs (from_continuous/from_samples/from_sample_iterator/from_files)
  - [x] 8.1.10 — Распад крупных функций на именованные этапы (decode_sequences, parse_ncount_body, build_content, huf_compress, encode_sequences_body)
  - [x] 8.1.11 — Консолидация тестовых фикстур в test_util.rs
  - [x] 8.1.12 — Финальная проверка: ./checks.sh + закрытие 8.1
  - [x] 8.1.13 — Распад encode_frame_core на resolve_header/build_shared/run
  - [x] 8.1.14 — Fingerprint/split_block/merge_events → compress/split_plan.rs
  - [x] 8.1.15 — literals_slice O(n²) → предвычисленный prefix array
  - [x] 8.1.16 — FrameToggles → FrameSettings
  - [x] 8.1.17 — Явный маппинг io::Error для InvalidHeaderConversion/ContentSizeOutOfRange
  - [x] 8.1.18 — Мелкие чистки (mt.rs constants + largest_count)
  - [x] 8.1.19 — Clippy warnings в тестах
  - [x] 8.1.20 — lib.rs устаревшая doc
  - [x] 8.1.21 — magic constants → consts.rs
  - [x] 8.1.22 — Возврат FrameToggles (откат регрессии 8.1.16) + blocking-comment на RayonExecutor
  - [x] 8.1.23 — Ревью-фиксации: submit → Result, literals_slice → Result, тесты dispatch_and_drain, comment drain_pending
- [x] 8.4 — CPU Hot-Path Optimization (docs/8.4-cpu-hotpath-optimization.md; 8.4.1–8.4.5)
- [x] 8.5 — Перевод slice-методов с runtime-размером на const-generic аналоги (docs/8.5-const-generic-slices.md)
- [x] 8.6 — Алгоритмическая оптимизация горячих путей сжатия и распаковки (docs/8.6-algorithmic-hotpath-optimization.md; 8.6.1–8.6.5)
  - [x] 8.6.1 — Ускорение декодирования Хаффмана (flat 2-byte entry table + branchless 4-symbol hot loop)
  - [x] 8.6.2 — Ускорение сжатия L3 (`double_fast.rs`: 8-байтовый backward_extension, устранение `.get()` в check_*, аудит lazy2 на L3)
  - [x] 8.6.3 — Оптимизация копирования перекрывающихся матчей (`execute_with_prev`, doubling-step)
  - [x] 8.6.5 — Интерливированное 4-поточное декодирование Хаффмана (таблица `[DecodeEntry; 2048]`)
  - [x] 8.6.4 — Аудит и приведение `adjust_c_params` к спецификации C libzstd
- [x] 8.3 — Zero-Allocation / Workspace архитектура (docs/8.3-zero-allocation.md; 8.3.1–8.3.8)

## Цепочка запуска субагентов

Субагенты запускаются последовательно. Каждому передаётся docs/8.1.*.md как
входной контракт. Каждый субагент обязан:

1. прогнать ./checks.sh и, если он не проходит, устранить проблемы;
2. выполнить задачу по docs/8.1.*.md;
3. прогнать ./checks.sh и закоммитить.

Порядок:

1. 8.1.19 — clippy warnings в тестах (чистота checks.sh на входе)
2. 8.1.1 — RayonExecutor::execute (корректность)
3. 8.1.2 — RingBuffer::Drop (корректность)
4. 8.1.17 — явный маппинг io::Error
5. 8.1.3 — frame-walk helper
6. 8.1.4 — shared apply_cparam/apply_dparam
7. 8.1.5 — frame-settings helpers + base-state builder
8. 8.1.6 — emit_final_frame
9. 8.1.7 — dispatch_and_drain + poll_write_slice
10. 8.1.9 — train_from_iter
11. 8.1.10 — распад крупных функций
12. 8.1.8 — RepeatMode + confirm_after_block
13. 8.1.11 — test fixtures
14. 8.1.13 — encode_frame_core
15. 8.1.14 — split_plan.rs
16. 8.1.15 — literals_slice prefix array
17. 8.1.16 — FrameToggles → FrameSettings
18. 8.1.18 — мелкие чистки
19. 8.1.20 — lib.rs doc
20. 8.1.21 — consts.rs
21. 8.1.12 — финальная проверка + закрытие 8.1
22. 8.1.23 — ревью-фиксации (submit → Result, literals_slice → Result, тесты dispatch_and_drain, comment drain_pending)

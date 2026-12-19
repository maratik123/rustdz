# 8. Refactoring and cleanup

Статус: in progress (task 8.1)

## Цель
Инвентаризованный аудит (см. отчёт по Phase 8.1): устранить дублирование и
структурные проблемы в кодовой базе rustdz без изменения публичного API
(кроме явно отмеченных — RayonExecutor/cancel-semantics) и без изменения
поведения. Фазы 8.2–8.N (про дальнейшие рефакторинги и оптимизации) не создаются
здесь — только 8.1.

## Задачи

- [ ] 8.1 — Локальный рефакторинг high-value-рисков (этот документ)
  - [ ] 8.1.1 — RayonExecutor: исправить execute (rayon::spawn(job).wait())
  - [ ] 8.1.2 — RingBuffer::Drop: wake parked threads + cancel checks в циклах wait/poll
  - [ ] 8.1.3 — Один frame-walk helper в decompress/frame.rs (4 потребителя)
  - [ ] 8.1.4 — Общий apply_cparam/apply_dparam для set_parameter (write.rs/read.rs)
  - [ ] 8.1.5 — make_frame_settings/make_owned_frame_input + base-state builder для конструкторов
  - [ ] 8.1.6 — emit_final_frame из flush_parallel/do_finish_parallel
  - [ ] 8.1.7 — Общий dispatch_and_drain + poll_write_slice для write.rs/sync_parallel.rs/async_io.rs
  - [ ] 8.1.8 — Единый RepeatMode + FseEntropy::confirm_after_block
  - [ ] 8.1.9 — train_from_iter для dict.rs (from_continuous/from_samples/from_sample_iterator/from_files)
  - [ ] 8.1.10 — Распад крупных функций на именованные этапы (decode_sequences, parse_ncount_body, build_content, huf_compress, encode_sequences_body)
  - [ ] 8.1.11 — Консолидация тестовых фикстур в test_util.rs
  - [ ] 8.1.12 — Финальная проверка: ./checks.sh + закрытие 8.1

## Цепочка запуска субагентов

Субагенты запускаются последовательно (по правилам репозитория). Каждому
субагенту передаётся соответствующий docs/8.1.*.md как входной контракт.
Каждый субагент коммитит свою задачу в конце работы. 8.1.1–8.1.2 (корректность)
стартуют до любых остальных работ.

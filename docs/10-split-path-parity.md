# 10: Split path parity — residual gaps

Статус: open / in progress (частично done, см. ниже)

Зона: plain non-LDM, non-target row path (Greedy/Lazy/Lazy2) и partition-split
path (`encode_split_block` / `encode_partition` / `encode_single_block`),
сопоставление с C reference (`zstd_compress.c`).

## Done (2026-12-26, commits `44e598d`, `6f5b97e`)

- Cross-block row state (`row_rep`, `row_next_to_update`, `prev_huf`, `fse`)
  сохраняется между блоками (`FrameShared`), как C `prevCBlock`.
- C clamp перед matcher'ом (`curr > row_next_to_update + 384`).
- Per-block clearing hash/tag/chain table удалено; `init_row_segment` больше
  не зануляет tag table per call.
- `confirm_after_block` убран: потеря/promote repeat modes `Check → Valid`
  исключена; confirm — чистый swap; offcode `Valid → Check` shared-code после
  каждого исхода блока.
- Split path: `d_rep`/`c_rep` seed'ятся от persisted rep state (C:
  `prevCBlock->rep`); save/restore row state на split early-return и
  `encode_single_block`; dRep write-back на commit path; `carry_forward_fse`
  без min_gain gate; raw только при `cSeqsSize == 0`; RLE — только при
  `cSeqsSize == 1` (без confirm entropy state — как C).

## Open (не зафиксировано в golden-fixtures)

1. **Нет golden-фикстуры с real splitBlock/partition loop.** W17 300 KiB
   multi-block fixtures (`tests/data/row/`) не триггерят split path
   (block size 4096 B, `block_size_max` достаточно большой). Реальный
   partition-frame path (large input + `target_cblock_size`) не имеет
   byte-exact покрытия. Для закрытия: добавить golden-фикстуру с реальной
   splitting-строкой (large input, splitter/partition loop) + byte-exact тест.
2. **Нет unit-теста на `encode_split_block`/partition-rep carry.** Существующие
   проверки — только via `golden_row` / golden_row_fixtures. Для закрытия:
   unit-тест, который проверяет, что второй блок после split получает
   partition-simulated `dRep` (off-bases восстановлены).

## Test coverage that is green

- `row_path_carries_rep_across_blocks` (src/compress/block/tests.rs)
- `golden_row_fixtures` byte-exact + roundtrip (W17 L3 Greedy/Lazy/Lazy2)
- `golden_row` — single/multi-block W16 Greedy/Lazy/Lazy2 + MT single-job identity
- Full `cargo test` + `./checks.sh`

## Known out-of-scope (намеренно не трогали)

- LDM row arm (`ldm/block.rs`), column dispatch, fast/dfast/btopt arms,
  target-cblock path — не изменялись.

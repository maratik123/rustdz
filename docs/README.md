# rustdz — docs index

- `plan.md` — goals, structure, status.
- `conventions.md` — lints, product-code rules, verification.
- `roadmap.md` — phased plan (Phase 1–6).
- `5-parity.md` — Phase 5: feature parity с zstd-rs (bulk/stream WriteBuf, set_parameter, dict-типы, parity-аудит).
- `2-decompression.md` — Phase 2: decompression (FSE/Huffman, literals/repeat blocks; ported tests).

## Workflow

- Read this index before starting work and pick a subtask; do not touch other phases.
- After completing a subtask: mark its `[x]` checkbox in the parent doc and set `Статус: done` in the subtask doc.
- When a top-level task is created, add it to this index (e.g. 6.3); subtasks (e.g. 6.3.1) are not added.
- Do not check a parent task's checkbox until all its subtasks are done; mark the top-level task done here only when the whole task/phase is closed.

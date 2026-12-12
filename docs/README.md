# rustdz — docs index

- `plan.md` — goals, structure, status.
- `conventions.md` — lints, product-code rules, verification.
- `roadmap.md` — phased plan (Phase 1–6).
- `rfc-amendments.md` — divergences from RFC 8878 (C implementation wins).

## Status

- Phase 1 (Foundation): done.
- Phase 2 (Decompression): done.
- Phase 3 (Compression): done.
- Phase 4 (Dictionary API): done (4.1 done; 4.2 done; 4.3 done) — [4-dictionary.md](4-dictionary.md): 4.1 — dict implementation ([4.1-dict-api.md](4.1-dict-api.md)); 4.2 — integration ([4.2-dict-integration.md](4.2-dict-integration.md)); 4.3 — tests ([4.3-tests.md](4.3-tests.md)).
- Public API notes (see `plan.md`): `decompress`/`format` are adopted public
  modules; `compress_bound` and `compression_level_range()` are implemented
  (Phase 3); RFC 9659's 8 MB HTTP window cap is NOT enforced by rustdz —
  it is the responsibility of consumers (Phase 5, see 5.7).

- Phase 5 (Feature parity with zstd-rs): draft — see `docs/5-parity.md` (not started). Scoped Phase 5 items: 5.5 `windowLog` override + w14/w17 golden tests, 5.6 LDM port, 5.7 RFC 9659 8 MB window cap (consumer responsibility).
- Phase 6 (Tests and DoD): not started — see `docs/roadmap.md`.

## Workflow

- Read this index before starting work and pick a subtask; do not touch other phases.
- After completing a subtask: mark its `[x]` checkbox in the parent doc and set `Статус: done` in the subtask doc.
- When a top-level task is created, add it to this index (e.g. 6.3); subtasks (e.g. 6.3.1) are not added.
- Do not check a parent task's checkbox until all its subtasks are done; mark the top-level task done here only when the whole task/phase is closed.

## References

- [rfc8878.txt](rfc8878.txt) — RFC 8878, "Zstandard Compression and the 'application/zstd' Media Type" (IETF, February 2021).
- [rfc9659.txt](rfc9659.txt) — RFC 9659, "Window Sizing for Zstandard Content Encoding" (IETF, September 2024). Updates RFC 8878: for the HTTP "zstd" content coding, decoders MUST support a Window_Size up to and including 8 MB and encoders MUST NOT generate frames requiring a larger window.

# rustdz — docs index

- `plan.md` — goals, structure, status.
- `conventions.md` — lints, product-code rules, verification.
- `roadmap.md` — phased plan (Phase 1–6).
- `rfc-amendments.md` — divergences from RFC 8878 (C implementation wins).

## Status

- Phase 1 (Foundation): done.
- Phase 2 (Decompression): done for 2.1–2.4 (code-review fixes closed). Round-trip tests deferred to Phase 3.
- Phase 3 (Compression): done — 3.1 compress core (3.1.1–3.1.10; 10/10 byte-exact fixtures via internal core, 8/10 via public bulk::compress — w14/w17 windowLog-override fixtures recorded as skipped, bulk::compress exposes no windowLog override; 10/10 decompress), 3.2 done, 3.3 done, 3.4 done (round-trip + latent-issue fixes 3.4.5/3.4.7–3.4.9).
- Public API notes (see `plan.md`): `decompress`/`format` are adopted public
  modules; `compress_bound` and `compression_level_range()` are documented
  scaffolds (Phase 3); RFC 9659's 8 MB HTTP window cap is documented but not
  enforced by default (enforcement — Phase 5).

## Workflow

- Read this index before starting work and pick a subtask; do not touch other phases.
- After completing a subtask: mark its `[x]` checkbox in the parent doc and set `Статус: done` in the subtask doc.
- When a top-level task is created, add it to this index (e.g. 6.3); subtasks (e.g. 6.3.1) are not added.
- Do not check a parent task's checkbox until all its subtasks are done; mark the top-level task done here only when the whole task/phase is closed.

## References

- [rfc8878.txt](rfc8878.txt) — RFC 8878, "Zstandard Compression and the 'application/zstd' Media Type" (IETF, February 2021).
- [rfc9659.txt](rfc9659.txt) — RFC 9659, "Window Sizing for Zstandard Content Encoding" (IETF, September 2024). Updates RFC 8878: for the HTTP "zstd" content coding, decoders MUST support a Window_Size up to and including 8 MB and encoders MUST NOT generate frames requiring a larger window.

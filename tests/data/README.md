# Test fixtures

Pre-compressed zstd frames produced by the zstd CLI, used by `tests/external_fixtures.rs`.

## How they were created

Regenerate with:

```sh
./generate.sh
```

Requirements: git, zstd, python3, sha256sum. The script is deterministic:
same commit + same zstd version + same level => same bytes.

- `.rs` fixtures (`lib.rs`, `error.rs`, `decompress.rs`, `format.rs`) are taken
  from commit `be8a9c5a7d8458b0f287dfdfdfedce938d3a30d7` via `git show`.
- `binary.bin` (4 MiB) and `large.bin` (16 MiB) are generated with a fixed
  splitmix64 PRNG (seed `0x5EED`): a 4 KiB random block repeated with a
  per-block counter, so the data is binary-like but compresses well.
- All fixtures are compressed with `zstd -19 -q`.

`manifest.txt` records, per `.zst` file, the sha256 of the original content and
of the `.zst` file itself.

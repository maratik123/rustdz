#!/usr/bin/env bash
# Regenerates the fixtures in tests/data. Requires: git, zstd, python3, sha256sum.
# Deterministic: same commit + same zstd version + same level => same bytes.
set -euo pipefail

cd "$(dirname "$0")/.."

COMMIT="be8a9c5a7d8458b0f287dfdfdfedce938d3a30d7"
LEVEL=19
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# .rs sources from the pinned commit
git show "$COMMIT:src/lib.rs" > "$TMP/lib.rs"
git show "$COMMIT:src/error.rs" > "$TMP/error.rs"
git show "$COMMIT:tests/decompress.rs" > "$TMP/decompress.rs"
git show "$COMMIT:tests/format.rs" > "$TMP/format.rs"

# Deterministic binary and large files (splitmix64, fixed seed)
python3 - "$TMP" <<'PY'
import sys

tmp = sys.argv[1]

class SplitMix64:
    def __init__(self, seed):
        self.state = seed

    def next(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & 0xFFFFFFFFFFFFFFFF
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & 0xFFFFFFFFFFFFFFFF
        return z ^ (z >> 31)

rng = SplitMix64(0x5EED)
# Compressible binary: 4 KiB random block repeated with a per-block counter.
block = bytearray()
for _ in range(4096 // 8):
    block += rng.next().to_bytes(8, "little")
for name, size in (("binary.bin", 4 * 1024 * 1024), ("large.bin", 16 * 1024 * 1024)):
    with open(f"{tmp}/{name}", "wb") as f:
        block_count = size // 4096
        for i in range(block_count):
            f.write(block[:4092])
            f.write(i.to_bytes(4, "little"))
PY

# Compress and record sha256 of original and .zst
: > manifest.txt
for src in "$TMP"/*; do
    name="$(basename "$src")"
    zst="$name.zst"
    zstd -"$LEVEL" -q --force --single-thread -o "$zst" "$src"
    orig_sha="$(sha256sum "$src" | cut -d' ' -f1)"
    zst_sha="$(sha256sum "$zst" | cut -d' ' -f1)"
    echo "$zst $orig_sha $zst_sha" >> manifest.txt
done

sort -o manifest.txt manifest.txt

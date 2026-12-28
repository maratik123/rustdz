#!/usr/bin/env bash
# Regenerates the 4.4 BtLazy2 golden fixtures in tests/data/audit/.
# Builds the C reference implementation (gitignored zstd-rs/) into target/ref-build-13-4.4/.
# Deterministic: same C source + same compiler flags => same bytes.
# Usage: generate-13-4.4.sh [audit-outdir]
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build-13-4.4"
SRC="$ROOT/zstd-rs/zstd-safe/zstd-sys/zstd"
OUT="${1:-$ROOT/tests/data/audit}"

if [ ! -d "$SRC" ]; then
    echo "error: C reference not found at $SRC (is zstd-rs/ checked out?)" >&2
    exit 1
fi

rm -rf "$BUILD"
mkdir -p "$BUILD/zstd" "$OUT"
cp -r "$SRC/." "$BUILD/zstd/"

cat > "$BUILD/gen.c" <<'EOF'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#define ZSTD_STATIC_LINKING_ONLY
#include "zstd.h"

static uint64_t s_rng = 0x5EED;
static uint64_t next_u64(void) {
    s_rng += 0x9E3779B97F4A7C15ULL;
    uint64_t z = s_rng;
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ULL;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBULL;
    return z ^ (z >> 31);
}
static uint32_t next_u32(void) { return (uint32_t)(next_u64() >> 32); }
static uint32_t gen_range(uint32_t lo, uint32_t hi) { return lo + next_u32() % (hi - lo + 1); }

/* Mirror of tests/common/datagen.rs mixed_data (SplitMix64 seed 0x5EED,
 * _p_seed ignored). */
static void mixed_data(unsigned char *out, size_t len) {
    s_rng = 0x5EED;
    size_t done = 0;
    while (done < len) {
        size_t remaining = len - done;
        uint32_t r = next_u32() % 4;
        if (r == 0) {
            size_t n = gen_range(1, 32);
            if (n > remaining) n = remaining;
            for (size_t i = 0; i < n; i++) out[done++] = (unsigned char)(next_u64() & 0xFF);
        } else if (r == 1 || r == 2) {
            if (done == 0) {
                out[done++] = (unsigned char)(next_u64() & 0xFF);
            } else {
                size_t dist = gen_range(1, (uint32_t)done);
                size_t n = gen_range(1, 64);
                if (n > remaining) n = remaining;
                for (size_t i = 0; i < n; i++) out[done] = out[done - dist], done++;
            }
        } else {
            if (done > 128 * 1024) {
                size_t dist = gen_range(128 * 1024 + 1, 256 * 1024);
                if (dist > done) dist = done;
                size_t n = gen_range(1, 32);
                if (n > remaining) n = remaining;
                for (size_t i = 0; i < n; i++) out[done] = out[done - dist], done++;
            } else {
                size_t n = gen_range(1, 32);
                if (n > remaining) n = remaining;
                for (size_t i = 0; i < n; i++) out[done++] = (unsigned char)(next_u64() & 0xFF);
            }
        }
    }
}

static int make_frame(const char *path, const unsigned char *in, size_t in_size, int level, int strategy) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 0);
    size_t bound = ZSTD_compressBound(in_size);
    unsigned char *out = malloc(bound);
    if (!out) { ZSTD_freeCCtx(ctx); return 1; }
    size_t out_size = ZSTD_compress2(ctx, out, bound, in, in_size);
    int rc = (out_size == (size_t)-1) ? 1 : 0;
    if (!rc) {
        FILE *f = fopen(path, "wb");
        if (!f) rc = 1;
        else { if (fwrite(out, 1, out_size, f) != out_size) rc = 1; fclose(f); }
    }
    free(out);
    ZSTD_freeCCtx(ctx);
    return rc;
}

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/audit";
    size_t len = 655384;
    unsigned char *in = malloc(len); if (!in) return 1;
    mixed_data(in, len);
    char path[1024];
    snprintf(path, sizeof(path), "%s/%s", outdir, "btlazy2-mixed-655384-l1.zst");
    if (make_frame(path, in, len, 1, 6)) { fprintf(stderr, "failed: btlazy2-mixed-655384-l1.zst\n"); free(in); return 1; }
    snprintf(path, sizeof(path), "%s/%s", outdir, "btlazy2-mixed-655384-l3.zst");
    if (make_frame(path, in, len, 3, 6)) { fprintf(stderr, "failed: btlazy2-mixed-655384-l3.zst\n"); free(in); return 1; }
    free(in);
    return 0;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -DZSTD_MULTITHREAD -pthread -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"
echo "done. 4.4 fixtures in $OUT"

#!/usr/bin/env bash
# Regenerates the LDM-enabled golden fixture in tests/data/ldm/.
# Builds the C reference implementation (gitignored zstd-rs/) into target/ref-build/.
# Deterministic: same C source + same compiler flags => same bytes.
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build"
SRC="$ROOT/zstd-rs/zstd-safe/zstd-sys/zstd"
OUT="$ROOT/tests/data/ldm"

if [ ! -d "$SRC" ]; then
    echo "error: C reference not found at $SRC (is zstd-rs/ checked out?)" >&2
    exit 1
fi

rm -rf "$BUILD"
mkdir -p "$BUILD/zstd" "$OUT"
cp -r "$SRC/." "$BUILD/zstd/"

cat > "$BUILD/gen.c" <<'C_EOF'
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

static void fill_deterministic(unsigned char *buf, size_t n, size_t block_size) {
    unsigned char block[4096];
    for (size_t i = 0; i < sizeof(block); i += 8) {
        uint64_t v = next_u64();
        size_t r = sizeof(block) - i < 8 ? sizeof(block) - i : 8;
        memcpy(block + i, &v, r);
    }
    size_t done = 0;
    size_t counter = 0;
    while (done < n) {
        size_t want = block_size;
        if (done + want > n) want = n - done;
        memcpy(buf + done, block, want);
        if (want >= 4) {
            buf[done + want - 4] = (unsigned char)(counter & 0xff);
            buf[done + want - 3] = (unsigned char)((counter >> 8) & 0xff);
            buf[done + want - 2] = (unsigned char)((counter >> 16) & 0xff);
            buf[done + want - 1] = (unsigned char)((counter >> 24) & 0xff);
        }
        counter++;
        done += want;
    }
}

static int make_frame(const char *path, const unsigned char *in, size_t in_size,
                      int level, int window_log) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    if (window_log >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, window_log);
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
    const char *outdir = argc > 1 ? argv[1] : "tests/data/ldm";
    static const size_t SIZE = 68 * 1024 * 1024;

    unsigned char *in = malloc(SIZE);
    if (!in) return 1;
    memset(in, 0, SIZE);
    fill_deterministic(in, SIZE, 4096);

    char path[1024];
    snprintf(path, sizeof(path), "%s/btopt-w27.zst", outdir);
    /* Level 17 = BtOpt; windowLog 27 keeps LDM auto-enabled (strategy >= btopt && windowLog >= 27). */
    int rc = make_frame(path, in, SIZE, 17, 27);
    free(in);
    if (rc) { fprintf(stderr, "failed: %s\n", path); return rc; }
    fprintf(stderr, "wrote %s\n", path);
    return 0;
}
C_EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"

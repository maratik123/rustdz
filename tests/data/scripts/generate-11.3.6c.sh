#!/usr/bin/env bash
# Regenerates the 11.3.6c golden audit fixtures in tests/data/audit/.
# Builds the C reference implementation (gitignored zstd-rs/) into target/ref-build-11.3.6c/.
# Deterministic: same C source + same compiler flags => same bytes.
# Usage: generate-11.3.6c.sh [audit-outdir]
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build-11.3.6c"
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

static void fill_repeat(unsigned char *buf, size_t n) {
    static const char *pat = "the quick brown fox jumps over the lazy dog\n";
    size_t plen = strlen(pat);
    for (size_t i = 0; i < n; i++) buf[i] = (unsigned char)pat[i % plen];
}

static void fill_incompressible(unsigned char *buf, size_t n) {
    uint32_t state = 1;
    for (size_t i = 0; i < n; i++) {
        state = state * 1103515245u + 12345u;
        buf[i] = (unsigned char)((state >> 16) & 0xff);
    }
}

static void fill_lazy_crafted(unsigned char *buf, size_t n) {
    size_t done = 0;
    while (done < n) {
        uint64_t v = next_u64();
        size_t r = n - done < 8 ? n - done : 8;
        memcpy(buf + done, &v, r);
        done += r;
    }
    static const unsigned char shared[19] = {10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28};
    buf[100] = 200; memcpy(buf + 101, shared, 19); buf[120] = 201;
    buf[1200] = 202; memcpy(buf + 1201, shared, 19); buf[1220] = 203;
    for (size_t idx = 0; idx < 44; idx++) buf[1221 + idx] = (unsigned char)(30 + idx);
    buf[1265] = 254;
    buf[3373] = 200; memcpy(buf + 3374, shared, 19); buf[3393] = 203;
    for (size_t idx = 0; idx < 44; idx++) buf[3394 + idx] = (unsigned char)(30 + idx);
    buf[3439] = 255;
}

static int make_frame(const char *path, const unsigned char *in, size_t in_size,
                      int level, int window_log, int strategy, int target, int ldm) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    if (window_log >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, window_log);
    if (strategy >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy);
    if (target >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_targetCBlockSize, target);
    if (ldm) ZSTD_CCtx_setParameter(ctx, ZSTD_c_enableLongDistanceMatching, ZSTD_ps_enable);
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

static int make_frame_dict(const char *path, const unsigned char *dict, size_t dict_size,
                          const unsigned char *in, size_t in_size,
                          int level, int window_log, int strategy, int ldm) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    if (window_log >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, window_log);
    if (strategy >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy);
    if (ldm) ZSTD_CCtx_setParameter(ctx, ZSTD_c_enableLongDistanceMatching, ZSTD_ps_enable);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 0);
    if (ZSTD_isError(ZSTD_CCtx_loadDictionary(ctx, dict, dict_size))) { ZSTD_freeCCtx(ctx); return 1; }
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

static int write_one(const char *outdir, const char *name, unsigned char *in, size_t n,
                     int level, int window_log, int strategy, int target, int ldm) {
    char path[1024];
    snprintf(path, sizeof(path), "%s/%s", outdir, name);
    if (make_frame(path, in, n, level, window_log, strategy, target, ldm)) {
        fprintf(stderr, "failed: %s\n", name);
        return 1;
    }
    return 0;
}

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/audit";

    /* lazy-skipping crafted frame: Lazy (4) and Lazy2 (5), L3, W17 */
    {
        unsigned char *in = malloc(4000); if (!in) return 1;
        s_rng = 0x5EED; fill_lazy_crafted(in, 4000);
        if (write_one(outdir, "lazy-skipping-lazy-w17.zst", in, 4000, 3, 17, 4, -1, 0)) return 1;
        if (write_one(outdir, "lazy-skipping-lazy2-w17.zst", in, 4000, 3, 17, 5, -1, 0)) return 1;
        free(in);
    }
    /* split RLE: first block 8192 repeat + 1000 'A', W13 L3 (DFast default) */
    {
        unsigned char *in = malloc(9192); if (!in) return 1;
        fill_repeat(in, 8192);
        memset(in + 8192, 'A', 1000);
        if (write_one(outdir, "split-rle-w13.zst", in, 9192, 3, 13, -1, -1, 0)) return 1;
        free(in);
    }
    /* split raw/minGain: first block 8192 repeat + 1000 incompressible, W13 L3 */
    {
        unsigned char *in = malloc(9192); if (!in) return 1;
        fill_repeat(in, 8192);
        fill_incompressible(in + 8192, 1000);
        if (write_one(outdir, "split-raw-w13.zst", in, 9192, 3, 13, -1, -1, 0)) return 1;
        free(in);
    }
    /* double_fast marginal RLE: 1024 repeat + 1024 'A' + 1024 repeat, W10 L3 */
    {
        unsigned char *in = malloc(3072); if (!in) return 1;
        fill_repeat(in, 1024); memset(in + 1024, 'A', 1024); fill_repeat(in + 2048, 1024);
        if (write_one(outdir, "double-fast-rle-w10.zst", in, 3072, 3, 10, -1, -1, 0)) return 1;
        free(in);
    }
    /* double_fast marginal raw: 1024 repeat + 1024 incompressible + 1024 repeat, W10 L3 */
    {
        unsigned char *in = malloc(3072); if (!in) return 1;
        fill_repeat(in, 1024); fill_incompressible(in + 1024, 1024); fill_repeat(in + 2048, 1024);
        if (write_one(outdir, "double-fast-raw-w10.zst", in, 3072, 3, 10, -1, -1, 0)) return 1;
        free(in);
    }
    /* superblock / targetCBlockSize: deterministic 100000 bytes, W17 L3, target 1024 */
    {
        unsigned char *in = malloc(100000); if (!in) return 1;
        s_rng = 0x5EED; fill_deterministic(in, 100000, 4096);
        if (write_one(outdir, "superblock-target1024-w17.zst", in, 100000, 3, 17, -1, 1024, 0)) return 1;
        free(in);
    }
    /* dict+LDM BtOpt single-thread: dict = first 4096 deterministic block,
       input = 300 KiB deterministic (same seed, so dict matches input prefix), W27 L17 BtOpt + LDM */
    {
        unsigned char *dict = malloc(4096); if (!dict) return 1;
        s_rng = 0x5EED; fill_deterministic(dict, 4096, 4096);
        unsigned char *in = malloc(300 * 1024); if (!in) { free(dict); return 1; }
        s_rng = 0x5EED; fill_deterministic(in, 300 * 1024, 4096);
        char path[1024];
        snprintf(path, sizeof(path), "%s/%s", outdir, "dict-ldm-btopt-w27.zst");
        if (make_frame_dict(path, dict, 4096, in, 300 * 1024, 17, 27, 7, 1)) {
            fprintf(stderr, "failed: dict-ldm-btopt-w27.zst\n");
            free(dict); free(in); return 1;
        }
        free(dict); free(in);
    }
    return 0;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"
echo "done. Audit fixtures in $OUT"

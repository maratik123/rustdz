#!/usr/bin/env bash
# Regenerates the 13.6.2 seed_prefix LDM-fill golden fixtures in tests/data/audit/.
# Builds the C reference implementation into target/ref-build-13-6.2/.
# Decoy family: dict = 64-byte pattern repeated (4096 bytes); input =
# decoys sharing the first 4 pattern bytes but differing in the 64-byte
# window, then 20 pattern repeats, then SplitMix64 seed 1 filler.
# Prepared goldens use the param-matched ZSTD_createCDict_advanced
# (ZSTD_getCParams(level, UNKNOWN, 4096) + strategy/W17 override), like
# generate-13-6.3.sh. BtOpt (7), W17, levels 3/5/9, sizes 8192/32768/131072,
# LDM on/off. Usage: generate-13-6.2.sh [audit-outdir]
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build-13-6.2"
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
static void make_pattern(unsigned char *p) {
    for (int i = 0; i < 64; i++) p[i] = (unsigned char)((i * 37 + 11) & 0xff);
}
static void make_dict(unsigned char *dict) {
    unsigned char p[64]; make_pattern(p);
    for (int i = 0; i < 4096; i++) dict[i] = p[i % 64];
}
static void make_input(unsigned char *in, size_t n) {
    unsigned char p[64]; make_pattern(p);
    size_t decoy_bytes = (n * 3) / 4;
    decoy_bytes = (decoy_bytes / 64) * 64;
    size_t pos = 0;
    for (size_t k = 0; k < decoy_bytes / 64; k++) {
        memcpy(in + pos, p, 4);
        for (int j = 0; j < 60; j++)
            in[pos + 4 + j] = (unsigned char)((k * 31 + (size_t)j * 17 + 7) & 0xff);
        pos += 64;
    }
    for (int i = 0; i < 20; i++) { memcpy(in + pos, p, 64); pos += 64; }
    s_rng = 1;
    while (pos < n) {
        uint64_t v = next_u64();
        size_t r = n - pos < 8 ? n - pos : 8;
        memcpy(in + pos, &v, r);
        pos += r;
    }
}
static int write_out(const char *path, unsigned char *out, size_t out_size) {
    FILE *f = fopen(path, "wb");
    if (!f) return 1;
    int rc = (fwrite(out, 1, out_size, f) != out_size);
    fclose(f);
    return rc;
}
static int make_prepared(const char *path, const unsigned char *dict,
                        const unsigned char *in, size_t n,
                        int level, int strategy, int ldm) {
    ZSTD_compressionParameters cParams =
        ZSTD_getCParams(level, ZSTD_CONTENTSIZE_UNKNOWN, 4096);
    if (strategy >= 0) cParams.strategy = (ZSTD_strategy)strategy;
    cParams.windowLog = 17;
    ZSTD_CDict *cdict = ZSTD_createCDict_advanced(
        dict, 4096, ZSTD_dlm_byCopy, ZSTD_dct_auto, cParams, ZSTD_defaultCMem);
    if (!cdict) return 1;
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) { ZSTD_freeCDict(cdict); return 1; }
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, 17);
    if (strategy >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy);
    if (ldm) ZSTD_CCtx_setParameter(ctx, ZSTD_c_enableLongDistanceMatching, ZSTD_ps_enable);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 0);
    int rc = 0;
    if (ZSTD_isError(ZSTD_CCtx_refCDict(ctx, cdict))) rc = 1;
    size_t bound = ZSTD_compressBound(n);
    unsigned char *out = malloc(bound);
    if (!out) rc = 1;
    else {
        size_t os = ZSTD_compress2(ctx, out, bound, in, n);
        rc = (os == (size_t)-1) ? 1 : write_out(path, out, os);
        free(out);
    }
    ZSTD_freeCCtx(ctx);
    ZSTD_freeCDict(cdict);
    return rc;
}
int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/audit";
    unsigned char *dict = malloc(4096);
    if (!dict) return 1;
    make_dict(dict);
    int levels[] = {3, 5, 9};
    size_t sizes[] = {8192, 32768, 131072};
    int failures = 0;
    for (size_t ni = 0; ni < 3; ni++) {
        unsigned char *in = malloc(sizes[ni]);
        if (!in) { free(dict); return 1; }
        make_input(in, sizes[ni]);
        for (size_t li = 0; li < 3; li++)
            for (int ldm = 0; ldm <= 1; ldm++) {
                char name[256], path[1024];
                snprintf(name, sizeof(name),
                         "btopt-decoy-prep-L%d-N%zu-LDM%d.zst",
                         levels[li], sizes[ni], ldm);
                snprintf(path, sizeof(path), "%s/%s", outdir, name);
                if (make_prepared(path, dict, in, sizes[ni], levels[li], 7, ldm)) {
                    fprintf(stderr, "failed %s\n", name);
                    failures++;
                }
            }
        free(in);
    }
    free(dict);
    printf("failures=%d\n", failures);
    return failures ? 1 : 0;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"
echo "done. Fixtures in $OUT"

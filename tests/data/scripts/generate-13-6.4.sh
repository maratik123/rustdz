#!/usr/bin/env bash
# Regenerates the 13.6.4 ultra-dict golden fixtures in tests/data/audit/.
# Builds the C reference implementation into target/ref-build-13-6.4/.
# Text family: dict 4096 (fill_text seed 0x5EED), input fill_text seed 1,
# sizes 6144..262144, levels 3/5/9, strategies BtUltra/BtUltra2,
# LDM on/off, W17. Prepared goldens use the param-matched
# ZSTD_createCDict_advanced (ZSTD_getCParams(level, UNKNOWN, 4096) +
# strategy/W17 override); Raw goldens use ZSTD_CCtx_loadDictionary.
# Usage: generate-13-6.4.sh [audit-outdir]
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build-13-6.4"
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

static void fill_text(unsigned char *buf, size_t n) {
    static const char *vocab[10] = {"alpha", "beta", "gamma", "delta",
                                   "epsilon", "zeta", "eta", "theta",
                                   "iota", "kappa"};
    size_t done = 0;
    while (done < n) {
        const char *word = vocab[next_u64() % 10];
        size_t len = strlen(word);
        size_t want = len + 1;
        if (done + want > n) want = n - done;
        memcpy(buf + done, word, want < len ? want : len);
        if (want > len) buf[done + len] = ' ';
        done += want;
    }
}

static int write_out(const char *path, unsigned char *out, size_t out_size) {
    FILE *f = fopen(path, "wb");
    if (!f) return 1;
    int rc = (fwrite(out, 1, out_size, f) != out_size);
    fclose(f);
    return rc;
}

static void set_ctx_params(ZSTD_CCtx *ctx, int level, int window_log,
                          int strategy, int ldm) {
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    if (window_log >= 0)
        ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, window_log);
    if (strategy >= 0)
        ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy);
    if (ldm)
        ZSTD_CCtx_setParameter(ctx, ZSTD_c_enableLongDistanceMatching,
                              ZSTD_ps_enable);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 0);
}

static int compress_with_cdict(const char *path, const unsigned char *in,
                              size_t in_size, int level, int window_log,
                              int strategy, int ldm, const ZSTD_CDict *cdict) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    set_ctx_params(ctx, level, window_log, strategy, ldm);
    if (ZSTD_isError(ZSTD_CCtx_refCDict(ctx, cdict))) {
        ZSTD_freeCCtx(ctx);
        return 1;
    }
    size_t bound = ZSTD_compressBound(in_size);
    unsigned char *out = malloc(bound);
    if (!out) {
        ZSTD_freeCCtx(ctx);
        return 1;
    }
    size_t out_size = ZSTD_compress2(ctx, out, bound, in, in_size);
    int rc = (out_size == (size_t)-1) ? 1 : write_out(path, out, out_size);
    free(out);
    ZSTD_freeCCtx(ctx);
    return rc;
}

static int make_prepared(const char *path, const unsigned char *dict,
                        size_t dict_size, const unsigned char *in,
                        size_t in_size, int level, int strategy, int ldm) {
    ZSTD_compressionParameters cParams =
        ZSTD_getCParams(level, ZSTD_CONTENTSIZE_UNKNOWN, dict_size);
    if (strategy >= 0) cParams.strategy = (ZSTD_strategy)strategy;
    cParams.windowLog = 17;
    ZSTD_CDict *cdict = ZSTD_createCDict_advanced(
        dict, dict_size, ZSTD_dlm_byCopy, ZSTD_dct_auto, cParams,
        ZSTD_defaultCMem);
    if (!cdict) return 1;
    int rc = compress_with_cdict(path, in, in_size, level, 17, strategy, ldm,
                                cdict);
    ZSTD_freeCDict(cdict);
    return rc;
}

static int make_raw(const char *path, const unsigned char *dict,
                    size_t dict_size, const unsigned char *in,
                    size_t in_size, int level, int strategy, int ldm) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    set_ctx_params(ctx, level, 17, strategy, ldm);
    if (ZSTD_isError(ZSTD_CCtx_loadDictionary(ctx, dict, dict_size))) {
        ZSTD_freeCCtx(ctx);
        return 1;
    }
    size_t bound = ZSTD_compressBound(in_size);
    unsigned char *out = malloc(bound);
    if (!out) {
        ZSTD_freeCCtx(ctx);
        return 1;
    }
    size_t out_size = ZSTD_compress2(ctx, out, bound, in, in_size);
    int rc = (out_size == (size_t)-1) ? 1 : write_out(path, out, out_size);
    free(out);
    ZSTD_freeCCtx(ctx);
    return rc;
}

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/audit";
    unsigned char *dict = malloc(4096);
    if (!dict) return 1;
    s_rng = 0x5EED;
    fill_text(dict, 4096);
    int levels[] = {3, 5, 9};
    int strategies[] = {8, 9}; /* btultra, btultra2 */
    size_t sizes[] = {6144, 8192, 16384, 32768, 65536, 131072, 262144};
    int failures = 0;
    for (size_t ni = 0; ni < 7; ni++)
        for (size_t li = 0; li < 3; li++)
            for (size_t si = 0; si < 2; si++)
                for (int ldm = 0; ldm <= 1; ldm++) {
                    unsigned char *in = malloc(sizes[ni]);
                    if (!in) {
                        free(dict);
                        return 1;
                    }
                    s_rng = 1;
                    fill_text(in, sizes[ni]);
                    char name[256];
                    snprintf(name, sizeof(name),
                             "ultra-dict-prep-L%d-S%d-N%zu-LDM%d.zst",
                             levels[li], strategies[si], sizes[ni], ldm);
                    char path[1024];
                    snprintf(path, sizeof(path), "%s/%s", outdir, name);
                    if (make_prepared(path, dict, 4096, in, sizes[ni],
                                      levels[li], strategies[si], ldm)) {
                        fprintf(stderr, "prep failed %s\n", name);
                        failures++;
                    }
                    snprintf(name, sizeof(name),
                             "ultra-dict-raw-L%d-S%d-N%zu-LDM%d.zst",
                             levels[li], strategies[si], sizes[ni], ldm);
                    snprintf(path, sizeof(path), "%s/%s", outdir, name);
                    if (make_raw(path, dict, 4096, in, sizes[ni],
                                 levels[li], strategies[si], ldm)) {
                        fprintf(stderr, "raw failed %s\n", name);
                        failures++;
                    }
                    free(in);
                }
    free(dict);
    if (failures) return 1;
    printf("generated ultra goldens\n");
    return 0;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"
echo "done. Fixtures in $OUT"

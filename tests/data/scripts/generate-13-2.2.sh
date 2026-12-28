#!/usr/bin/env bash
# Regenerates the stream MT second-frame golden fixture in tests/data/audit/.
# Builds the C reference implementation with -DZSTD_MULTITHREAD into
# target/ref-build-13-2.2/. Deterministic for nbWorkers=1: one CCtx in the
# pool, reused across the two e_end frames on the same ZSTD_CCtx.
# Usage: generate-13-2.2.sh [audit-outdir]
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build-13-2.2"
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
#include <zstd.h>

static const char LINE[] = "the quick brown fox jumps over the lazy dog\n";

static void fill_repeating(unsigned char *buf, size_t n) {
    size_t pos = 0;
    while (pos < n) {
        size_t want = n - pos < sizeof(LINE) - 1 ? n - pos : sizeof(LINE) - 1;
        memcpy(buf + pos, LINE, want);
        pos += want;
    }
}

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

/* Compress one frame with ZSTD_e_end, draining until the return is 0. */
static int compress_end(ZSTD_CCtx *ctx, const unsigned char *in, size_t n,
                       unsigned char *out, size_t *out_len) {
    ZSTD_inBuffer input = { (const void *)in, n, 0 };
    size_t bound = ZSTD_compressBound(n);
    unsigned char *dst = malloc(bound);
    if (!dst) return 1;
    ZSTD_outBuffer output = { dst, bound, 0 };
    size_t rc = ZSTD_compressStream2(ctx, &output, &input, ZSTD_e_end);
    while (rc != 0 && !ZSTD_isError(rc)) {
        rc = ZSTD_compressStream2(ctx, &output, &input, ZSTD_e_end);
    }
    if (ZSTD_isError(rc) || input.pos != n) {
        free(dst);
        return 1;
    }
    *out_len = output.pos;
    memcpy(out, dst, output.pos);
    free(dst);
    return 0;
}

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/audit";
    const size_t n = 600000;
    unsigned char *in1 = malloc(n);
    unsigned char *in2 = malloc(n);
    unsigned char *frame1 = malloc(ZSTD_compressBound(n));
    unsigned char *frame2 = malloc(ZSTD_compressBound(n));
    if (!in1 || !in2 || !frame1 || !frame2) return 1;
    fill_repeating(in1, n);
    fill_deterministic(in2, n, 4096);
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    if (ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, 5))) return 1;
    if (ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, 17))) return 1;
    if (ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, ZSTD_greedy))) return 1;
    if (ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 1))) return 1;
    size_t len1 = 0, len2 = 0;
    int rc = compress_end(ctx, in1, n, frame1, &len1);
    if (!rc) rc = compress_end(ctx, in2, n, frame2, &len2);
    if (!rc) {
        char path[1024];
        snprintf(path, sizeof(path), "%s/stream-mt-second-l5-w17-greedy-t1.zst", outdir);
        FILE *f = fopen(path, "wb");
        if (!f) rc = 1;
        else {
            if (fwrite(frame2, 1, len2, f) != len2) rc = 1;
            fclose(f);
        }
    }
    ZSTD_freeCCtx(ctx);
    free(in1);
    free(in2);
    free(frame1);
    free(frame2);
    return rc;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -DZSTD_MULTITHREAD -pthread -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"
echo "done. Fixture in $OUT"

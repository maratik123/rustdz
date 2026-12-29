#!/usr/bin/env bash
# Regenerates byte-exact golden fixtures in tests/data/parity/ and tests/data/row/.
# Builds the C reference implementation (gitignored zstd-rs/) into target/ref-build/.
# Deterministic: same C source + same compiler flags => same bytes.
# Usage: generate-goldens.sh [parity-outdir] [row-outdir]
#   ""                     — regenerate row fixtures only (parity fixtures untouched)
#   tests/data/parity     — regenerate parity fixtures AND row fixtures
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build"
SRC="$ROOT/zstd-rs/zstd-safe/zstd-sys/zstd"
PARITY_OUTDIR="${1:-}"
ROW_OUTDIR="${2:-$ROOT/tests/data/row}"
OUT="$PARITY_OUTDIR"

if [ ! -d "$SRC" ]; then
    echo "error: C reference not found at $SRC (is zstd-rs/ checked out?)" >&2
    exit 1
fi

rm -rf "$BUILD"
mkdir -p "$BUILD/zstd" "$ROW_OUTDIR"
[ -n "$OUT" ] && mkdir -p "$OUT"
cp -r "$SRC/." "$BUILD/zstd/"

cat > "$BUILD/gen.c" <<'EOF'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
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
    /* 4 KiB seeded-PRNG block, repeated with a per-block counter appended */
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

static void fill_text(unsigned char *buf, size_t n) {
    size_t pos = 0;
    size_t counter = 0;
    while (pos < n) {
        int w = snprintf((char *)buf + pos, (n - pos) > 0 ? n - pos : 0,
            "The quick brown fox jumps over the lazy dog %06zu. ", counter++);
        if (w <= 0) break;
        if ((size_t)w > n - pos) break;
        pos += (size_t)w;
    }
}

static void fill_text2(unsigned char *buf, size_t n) {
    /* Matches tests/bulk_roundtrip.rs text_data(): whole lines, then truncate */
    size_t pos = 0;
    size_t counter = 0;
    while (pos < n) {
        char line[256];
        int w = snprintf(line, sizeof(line),
            "line %06zu: the quick brown fox jumps over the lazy dog\n", counter++);
        if (w <= 0) break;
        size_t rem = n - pos;
        if ((size_t)w > rem) { memcpy(buf + pos, line, rem); pos = n; break; }
        memcpy(buf + pos, line, (size_t)w);
        pos += (size_t)w;
    }
}

static int make_frame(const char *path, const unsigned char *in, size_t in_size,
                      int level, int window_log, int strategy) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    if (window_log >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, window_log);
    if (strategy >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 0); /* single-threaded */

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

static int gen_one(const char *outdir, const char *name, size_t input_kind,
                   int level, int window_log, int strategy) {
    static const size_t TEXT_SIZE = 8192;
    static const size_t SINGLE_SIZE = 100 * 1024;
    static const size_t MULTI_SIZE = 300 * 1024;
    static const size_t LARGE_SIZE = 1024 * 1024;
    static const size_t TEXT2_SIZE = 2 * 1024 * 1024;

    size_t n = 0;
    switch (input_kind) {
    case 1: n = TEXT_SIZE; break;
    case 2: n = SINGLE_SIZE; break;
    case 3: n = MULTI_SIZE; break;
    case 4: n = LARGE_SIZE; break;
    case 5: n = TEXT2_SIZE; break;
    default: n = 0; break;
    }

    unsigned char *in = malloc(n ? n : 1);
    if (!in) return 1;
    memset(in, 0, n);
    if (input_kind == 1) fill_text(in, n);
    else if (input_kind == 5) fill_text2(in, n);
    else if (input_kind > 1) fill_deterministic(in, n, 4096);

    char path[1024];
    snprintf(path, sizeof(path), "%s/%s", outdir, name);
    int rc = make_frame(path, in, n, level, window_log, strategy);
    free(in);
    if (rc) { fprintf(stderr, "failed: %s\n", name); return rc; }
    return 0;
}

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "";

    /* Matrix per docs/3.1.7-parity-fixtures.md — only when an explicit parity
       outdir is given, so row-only regeneration cannot overwrite committed fixtures. */
    if (*outdir) {
    s_rng = 0x5EED; /* w13 standalone fresh (matches l1_saved_offset test) */
    if (gen_one(outdir, "multi-block-l3-w13.zst", 3, 3, 13, -1)) return 1;
    s_rng = 0x5EED; /* parity sequence starts fresh at w14, as originally generated */
    if (gen_one(outdir, "multi-block-l3-w14.zst", 3, 3, 14, -1)) return 1;
    if (gen_one(outdir, "multi-block-l3-w17.zst", 3, 3, 17, -1)) return 1;
    if (gen_one(outdir, "multi-block-l3-w23.zst", 3, 3, 23, -1)) return 1;
    if (gen_one(outdir, "text-l0-w17.zst",   1, 0, 17, -1)) return 1;
    if (gen_one(outdir, "text-l1-w17.zst",   1, 1, 17, -1)) return 1;
    if (gen_one(outdir, "text-l10-w17.zst",  1, 10, 17, -1)) return 1;
    if (gen_one(outdir, "text-l22-w17.zst",  1, 22, 17, -1)) return 1;
    if (gen_one(outdir, "single-block-l3-w17.zst", 2, 3, 17, -1)) return 1;
    if (gen_one(outdir, "large-l3-w23.zst",  4, 3, 23, -1)) return 1;
    if (gen_one(outdir, "empty-l3-w17.zst",  0, 3, 17, -1)) return 1;
    if (gen_one(outdir, "text-l3-2mb.zst",    5, 3, -1, -1)) return 1;
    }

    /* Row-path fixtures: explicit strategies, windowLog 17 (row-enabled),
       multi-block deterministic input. Script args: [parity-outdir] [row-outdir] */
    const char *row_dir = argc > 2 ? argv[2] : "";
    if (*row_dir) {
        const char *row_names[3] = { "greedy", "lazy", "lazy2" };
        const int strategies[3] = { 3, 4, 5 }; /* ZSTD_greedy, ZSTD_lazy, ZSTD_lazy2 */
        for (int i = 0; i < 3; i++) {
            char name[1024];
            snprintf(name, sizeof(name), "row-%s-w17.zst", row_names[i]);
            s_rng = 0x5EED; /* fresh per-fixture seed (matches tests/golden_row_fixtures.rs) */
            if (gen_one(row_dir, name, 3, 3, 17, strategies[i])) return 1;
        }
        /* Split-path fixture: BtOpt (strategy 7) + windowLog 17 enables the
           splitter; text2 input (2 MiB) produces enough sequences to split. */
        if (gen_one(row_dir, "split-btopt-w17.zst", 5, 3, 17, 7)) return 1;
    }
    return 0;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "${PARITY_OUTDIR:-}" "${ROW_OUTDIR:-$ROOT/tests/data/row}"

# Report sizes
[ -n "$OUT" ] && find "$OUT" -name '*.zst' -type f -size +1M -print | grep . && {
    echo "error: fixture exceeds 1 MB" >&2; exit 1;
}
find "$ROW_OUTDIR" -name '*.zst' -type f -size +1M -print | grep . && {
    echo "error: row fixture exceeds 1 MB" >&2; exit 1;
}
echo "done. Row fixtures in $ROW_OUTDIR"

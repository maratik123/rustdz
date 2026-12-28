#!/usr/bin/env bash
# Regenerates chunked compressStream2 golden fixtures in tests/data/compressStream2/.
# Builds the C reference implementation (gitignored zstd-rs/) into target/compressStream2-build/.
# Deterministic: same C source + same compiler flags => same bytes.
# Usage: generate-compressStream2.sh [outdir]
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/compressStream2-build"
SRC="$ROOT/zstd-rs/zstd-safe/zstd-sys/zstd"
OUT="${1:-$ROOT/tests/data/compressStream2}"

if [ ! -d "$SRC" ]; then
    echo "error: C reference not found at $SRC (is zstd-rs/ checked out?)" >&2
    exit 1
fi

rm -rf "$BUILD"
mkdir -p "$BUILD/zstd" "$OUT"
cp -r "$SRC/." "$BUILD/zstd/"

cat > "$BUILD/gen.c" <<'EOF'
#define ZSTD_STATIC_LINKING_ONLY
#include "zstd.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>

static unsigned char *make_data(size_t n, int kind) {
    unsigned char *d = malloc(n ? n : 1);
    if (!d) return NULL;
    if (kind == 0) {
        for (size_t i = 0; i < n; i++) d[i] = (unsigned char)('A' + (i % 26));
    } else if (kind == 2) {
        for (size_t i = 0; i < n; i++) d[i] = (i % 97 == 0) ? 'X' : (unsigned char)('a' + (i % 23));
    }
    return d;
}

static ZSTD_CCtx *make_ctx(int level, int checksum, int content_flag, long pledged,
                           int hint, unsigned maxb, const unsigned char *dict, size_t dict_len) {
    ZSTD_CCtx *c = ZSTD_createCCtx();
    if (!c) return NULL;
    ZSTD_CCtx_setParameter(c, ZSTD_c_compressionLevel, level);
    ZSTD_CCtx_setParameter(c, ZSTD_c_nbWorkers, 0);
    if (checksum) ZSTD_CCtx_setParameter(c, ZSTD_c_checksumFlag, 1);
    if (content_flag >= 0) ZSTD_CCtx_setParameter(c, ZSTD_c_contentSizeFlag, content_flag);
    if (hint) ZSTD_CCtx_setParameter(c, ZSTD_c_srcSizeHint, hint);
    if (maxb) ZSTD_CCtx_setParameter(c, ZSTD_c_maxBlockSize, maxb);
    if (pledged >= 0) ZSTD_CCtx_setPledgedSrcSize(c, (unsigned long long)pledged);
    if (dict) {
        size_t r = ZSTD_CCtx_loadDictionary(c, dict, dict_len);
        if (ZSTD_isError(r)) { fprintf(stderr, "loadDictionary err %s\n", ZSTD_getErrorName(r)); exit(1); }
    }
    return c;
}

/* Accumulate chunked compressStream2 output for one case; write it to a file. */
static int gen_stream(const char *outdir, const char *name,
                      const unsigned char *src, size_t total,
                      const size_t *chunks, const int *dirs, int nchunks,
                      int level, int checksum, int content_flag, long pledged,
                      int hint, unsigned maxb, const unsigned char *dict, size_t dict_len) {
    ZSTD_CCtx *c = make_ctx(level, checksum, content_flag, pledged, hint, maxb, dict, dict_len);
    if (!c) return 1;
    unsigned char *tmp = malloc(ZSTD_CStreamOutSize() + 1024);
    unsigned char *acc = malloc(ZSTD_compressBound(total > 0 ? total : 1) + 1024);
    if (!tmp || !acc) { free(tmp); free(acc); ZSTD_freeCCtx(c); return 1; }
    size_t acc_len = 0;
    size_t off = 0;
    int rc = 0;
    for (int i = 0; i < nchunks && !rc; i++) {
        ZSTD_inBuffer in = { (unsigned char *)src + off, chunks[i], 0 };
        int iter = 0;
        size_t r = 0;
        do {
            ZSTD_outBuffer out = { tmp, ZSTD_CStreamOutSize() + 1024, 0 };
            r = ZSTD_compressStream2(c, &out, &in, (ZSTD_EndDirective)dirs[i]);
            if (ZSTD_isError(r)) { fprintf(stderr, "%s chunk %d err %s\n", name, i, ZSTD_getErrorName(r)); rc = 1; break; }
            memcpy(acc + acc_len, tmp, out.pos);
            acc_len += out.pos;
            if (dirs[i] == ZSTD_e_continue) break;
            iter++;
        } while (r != 0 && iter < 30);
        if (r != 0 && !ZSTD_isError(r)) rc = 1;
        off += chunks[i];
    }
    ZSTD_freeCCtx(c);
    if (!rc) {
        char path[1024];
        snprintf(path, sizeof(path), "%s/%s", outdir, name);
        FILE *f = fopen(path, "wb");
        if (!f || fwrite(acc, 1, acc_len, f) != acc_len) rc = 1;
        if (f) fclose(f);
    }
    free(tmp);
    free(acc);
    if (rc) fprintf(stderr, "failed: %s\n", name);
    return rc;
}

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/compressStream2";
    unsigned char *src5000 = make_data(5000, 0);
    unsigned char *src200k = make_data(200000, 2);
    unsigned char *src20000 = make_data(20000, 0);
    unsigned char *dict = make_data(4096, 0);
    unsigned char *dict_src = malloc(5000);
    if (!src5000 || !src200k || !src20000 || !dict || !dict_src) return 1;
    memcpy(dict_src, dict, 4096);
    for (size_t i = 4096; i < 5000; i++) dict_src[i] = (unsigned char)('B' + (i % 26));

    /* e_continue only, UNKNOWN pledged (header FCS unknown) */
    { size_t ch[] = {1000, 1000, 1000, 1000, 1000}; int d[] = {ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "cont1000-unknown-l3.zst", src5000, 5000, ch, d, 5, 3, 0, -1, -1, 0, 0, NULL, 0)) return 1; }
    /* e_flush @1000, pledged */
    { size_t ch[] = {1000, 1000, 1000, 1000, 1000}; int d[] = {ZSTD_e_flush, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "flush1000-pledged-l3.zst", src5000, 5000, ch, d, 5, 3, 0, -1, 5000, 0, 0, NULL, 0)) return 1; }
    /* e_flush every 32768, pledged */
    { size_t ch[] = {32768, 32768, 32768, 32768, 32768, 32768, 3392}; int d[] = {ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_end};
      if (gen_stream(outdir, "flush32768-pledged-l3.zst", src200k, 200000, ch, d, 7, 3, 0, -1, 200000, 0, 0, NULL, 0)) return 1; }
    /* e_continue only, pledged (byte-identical to one-shot) */
    { size_t ch[] = {50000, 50000, 50000, 50000}; int d[] = {ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "cont50k-pledged-l3.zst", src200k, 200000, ch, d, 4, 3, 0, -1, 200000, 0, 0, NULL, 0)) return 1; }
    /* UNKNOWN pledged with srcSizeHint 200000 */
    { size_t ch[] = {50000, 50000, 50000, 50000}; int d[] = {ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "cont50k-unknown-hint200000-l3.zst", src200k, 200000, ch, d, 4, 3, 0, -1, -1, 200000, 0, NULL, 0)) return 1; }
    /* UNKNOWN pledged with srcSizeHint 1000 (parameters adapted to the hint) */
    { size_t ch[] = {50000, 50000, 50000, 50000}; int d[] = {ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "cont50k-unknown-hint1000-l3.zst", src200k, 200000, ch, d, 4, 3, 0, -1, -1, 1000, 0, NULL, 0)) return 1; }
    /* maxBlockSize 4096, e_continue only, pledged */
    { size_t ch[] = {4096, 4096, 4096, 4096, 3616}; int d[] = {ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "maxblock4096-cont-pledged-l3.zst", src20000, 20000, ch, d, 5, 3, 0, -1, 20000, 0, 4096, NULL, 0)) return 1; }
    /* maxBlockSize 4096, e_flush every 1024, pledged */
    { size_t ch[] = {1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 544};
      int d[] = {ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_flush, ZSTD_e_end};
      if (gen_stream(outdir, "maxblock4096-flush1024-pledged-l3.zst", src20000, 20000, ch, d, 20, 3, 0, -1, 20000, 0, 4096, NULL, 0)) return 1; }
    /* checksum on, e_flush @1000, pledged */
    { size_t ch[] = {1000, 1000, 1000, 1000, 1000}; int d[] = {ZSTD_e_flush, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "checksum-flush1000-pledged-l3.zst", src5000, 5000, ch, d, 5, 3, 1, -1, 5000, 0, 0, NULL, 0)) return 1; }
    /* raw dictionary, e_flush @1000, pledged */
    { size_t ch[] = {1000, 1000, 1000, 1000, 1000}; int d[] = {ZSTD_e_flush, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "dict-raw-flush1000-pledged-l3.zst", dict_src, 5000, ch, d, 5, 3, 0, -1, 5000, 0, 0, dict, 4096)) return 1; }
    /* raw dictionary, e_continue only, pledged */
    { size_t ch[] = {2500, 2500}; int d[] = {ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "dict-raw-cont-pledged-l3.zst", dict_src, 5000, ch, d, 2, 3, 0, -1, 5000, 0, 0, dict, 4096)) return 1; }
    /* contentSizeFlag 0, e_continue only, pledged */
    { size_t ch[] = {2500, 2500}; int d[] = {ZSTD_e_continue, ZSTD_e_end};
      if (gen_stream(outdir, "contentflag0-cont-pledged-l3.zst", src5000, 5000, ch, d, 2, 3, 0, 0, 5000, 0, 0, NULL, 0)) return 1; }
    /* empty e_end (first call, auto-pledged 0) */
    { size_t ch[] = {0}; int d[] = {ZSTD_e_end};
      if (gen_stream(outdir, "empty-end-l3.zst", src5000, 0, ch, d, 1, 3, 0, -1, -1, 0, 0, NULL, 0)) return 1; }
    free(src5000);
    free(src200k);
    free(src20000);
    free(dict);
    free(dict_src);
    return 0;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -DZSTD_DISABLE_ASM -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"
echo "done. Fixtures in $OUT"

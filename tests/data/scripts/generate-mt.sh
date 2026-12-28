#!/usr/bin/env bash
# Regenerates the multithread golden fixtures in tests/data/mt/.
# Builds the C reference implementation with -DZSTD_MULTITHREAD into target/ref-build-mt/.
# Deterministic: same C source + same compiler flags => same bytes.
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build-mt"
SRC="$ROOT/zstd-rs/zstd-safe/zstd-sys/zstd"
OUT="$ROOT/tests/data/mt"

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
#include <zstd.h>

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

/* strategy < 0 = level default; row_mode < 0 = auto, 0 = disable, 1 = enable;
   target_cblock_size < 0 = unset; dict NULL = no dictionary. */
static int make_frame_opt(const char *path, const unsigned char *in, size_t in_size,
                         int level, int window_log, int nb_workers, int strategy,
                         int ldm, int checksum, int magicless, int target_cblock_size,
                         int row_mode, const unsigned char *dict, size_t dict_size) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    if (ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (window_log >= 0 &&
        ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, window_log))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (strategy >= 0 &&
        ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (ldm &&
        ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_enableLongDistanceMatching,
                                           ZSTD_ps_enable))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (checksum &&
        ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_checksumFlag, 1))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (magicless &&
        ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_format,
                                           ZSTD_f_zstd1_magicless))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (target_cblock_size >= 0 &&
        ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_targetCBlockSize,
                                           target_cblock_size))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (row_mode >= 0 &&
        ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_useRowMatchFinder,
                                           row_mode ? ZSTD_ps_enable : ZSTD_ps_disable))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (ZSTD_isError(ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, nb_workers))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
    if (dict &&
        ZSTD_isError(ZSTD_CCtx_loadDictionary(ctx, dict, dict_size))) {
        ZSTD_freeCCtx(ctx); return 1;
    }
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

static int make_frame(const char *path, const unsigned char *in, size_t in_size,
                      int level, int window_log, int nb_workers) {
    return make_frame_opt(path, in, in_size, level, window_log, nb_workers,
                         -1, 0, 0, 0, -1, -1, NULL, 0);
}

static void abort_mt(const char *ctx_label) {
    fprintf(stderr, "error: %s setParameter rejected nbWorkers (ZSTD_MULTITHREAD "
                    "not compiled in?)\n", ctx_label);
    abort();
}

static int gen_one(const char *outdir, const char *name, size_t input_kind,
                   int level, int window_log, int nb_workers) {
    static const size_t EMPTY = 0;
    static const size_t SMALL_SIZE = 100 * 1024;
    static const size_t SINGLE_SIZE = 512 * 1024;
    static const size_t MULTI_SIZE = 1536 * 1024; /* 1.5 MiB */
    static const size_t TEXT2_SIZE = 2 * 1024 * 1024;

    size_t n = 0;
    switch (input_kind) {
    case 0: n = EMPTY; break;
    case 2: n = SMALL_SIZE; break;
    case 3: n = SINGLE_SIZE; break;
    case 4: n = MULTI_SIZE; break;
    case 5: n = TEXT2_SIZE; break;
    default: n = 0; break;
    }

    unsigned char *in = malloc(n ? n : 1);
    if (!in) return 1;
    memset(in, 0, n);
    if (input_kind == 0) { /* empty */ }
    else if (input_kind == 5) fill_text2(in, n);
    else fill_deterministic(in, n, 4096);

    /* Verify MT activation: nbWorkers != 0 is rejected (ZSTD_error_invalid)
       when ZSTD_MULTITHREAD is not compiled in. Abort loudly on error. */
    ZSTD_CCtx *check = ZSTD_createCCtx();
    if (!check) { free(in); return 1; }
    size_t set_rc = ZSTD_CCtx_setParameter(check, ZSTD_c_nbWorkers, nb_workers);
    if (ZSTD_isError(set_rc)) { free(in); ZSTD_freeCCtx(check); abort_mt(name); }
    ZSTD_freeCCtx(check);

    char path[1024];
    snprintf(path, sizeof(path), "%s/%s", outdir, name);
    int rc = make_frame(path, in, n, level, window_log, nb_workers);
    free(in);
    if (rc) { fprintf(stderr, "failed: %s\n", name); return rc; }
    return 0;
}

/* Helpers for the ad-hoc fixtures: each consumes one 4096-byte block of
   512 u64s from the shared RNG, so the ordinal of a fill is the number of
   deterministic fills run since the last s_rng reset. */
static unsigned char *alloc_fill(size_t n) {
    unsigned char *in = malloc(n ? n : 1);
    if (!in) return NULL;
    memset(in, 0, n);
    if (n) fill_deterministic(in, n, 4096);
    return in;
}

static void skip_fill(size_t n) {
    unsigned char *in = alloc_fill(n);
    free(in);
}

static int encode_owned(const char *outdir, const char *name, unsigned char *in,
                        size_t n, int level, int window_log, int nb_workers,
                        int strategy, int ldm, int checksum, int magicless,
                        int target_cblock_size, int row_mode,
                        const unsigned char *dict, size_t dict_size) {
    if (!in) return 1;
    if (nb_workers != 0) {
        ZSTD_CCtx *check = ZSTD_createCCtx();
        if (!check) { free(in); return 1; }
        size_t set_rc = ZSTD_CCtx_setParameter(check, ZSTD_c_nbWorkers, nb_workers);
        if (ZSTD_isError(set_rc)) { free(in); ZSTD_freeCCtx(check); abort_mt(name); }
        ZSTD_freeCCtx(check);
    }
    char path[1024];
    snprintf(path, sizeof(path), "%s/%s", outdir, name);
    int rc = make_frame_opt(path, in, n, level, window_log, nb_workers, strategy,
                            ldm, checksum, magicless, target_cblock_size,
                            row_mode, dict, dict_size);
    free(in);
    if (rc) { fprintf(stderr, "failed: %s\n", name); return rc; }
    return 0;
}

static int gen_fresh(const char *outdir, const char *name, size_t n, int level,
                     int window_log, int nb_workers, int strategy, int ldm,
                     int checksum, int magicless, int target_cblock_size,
                     int row_mode) {
    s_rng = 0x5EED;
    return encode_owned(outdir, name, alloc_fill(n), n, level, window_log,
                        nb_workers, strategy, ldm, checksum, magicless,
                        target_cblock_size, row_mode, NULL, 0);
}

/* Input is the third deterministic fill (small, then single, then multi). */
static int gen_after_small_single(const char *outdir, const char *name,
                                  int level, int window_log, int nb_workers,
                                  int strategy, int ldm, int checksum,
                                  int magicless, int target_cblock_size,
                                  int row_mode) {
    s_rng = 0x5EED;
    skip_fill(100 * 1024);
    skip_fill(512 * 1024);
    return encode_owned(outdir, name, alloc_fill(1536 * 1024), 1536 * 1024,
                        level, window_log, nb_workers, strategy, ldm, checksum,
                        magicless, target_cblock_size, row_mode, NULL, 0);
}

static int write_dict_file(const char *outdir, const char *name,
                           const unsigned char *dict, size_t dict_size) {
    char path[1024];
    snprintf(path, sizeof(path), "%s/%s.dict", outdir, name);
    FILE *f = fopen(path, "wb");
    if (!f) return 1;
    int rc = (fwrite(dict, 1, dict_size, f) != dict_size);
    fclose(f);
    return rc;
}

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/mt";
    int nb_workers = argc > 2 ? atoi(argv[2]) : 1;

    /* Original seven: one shared RNG sequence (empty, small, single,
       multi-l3, text, multi-l1, multi-l19). */
    if (gen_one(outdir, "mt-empty-l3-w17-t1.zst",   0, 3, 17, nb_workers)) return 1;
    if (gen_one(outdir, "mt-small-l3-w17-t1.zst",    2, 3, 17, nb_workers)) return 1;
    if (gen_one(outdir, "mt-single-job-l3-w17-t1.zst", 3, 3, 17, nb_workers)) return 1;
    if (gen_one(outdir, "mt-multi-job-l3-w17-t1.zst", 4, 3, 17, nb_workers)) return 1;
    if (gen_one(outdir, "mt-text-l3-2mb-t1.zst",     5, 3, -1, nb_workers)) return 1;
    if (gen_one(outdir, "mt-multi-job-l1-w17-t1.zst", 4, 1, 17, nb_workers)) return 1;
    if (gen_one(outdir, "mt-multi-job-l19-w17-t1.zst", 4, 19, 17, nb_workers)) return 1;

    /* Empty variants: no RNG consumption. */
    if (gen_fresh(outdir, "mt-empty-with-checksum-l3-w17-t1.zst", 0, 3, 17,
                   nb_workers, -1, 0, 1, 0, -1, -1)) return 1;
    if (gen_fresh(outdir, "mt-empty-magicless-l3-w17-t1.zst", 0, 3, 17,
                   nb_workers, -1, 0, 0, 1, -1, -1)) return 1;

    /* Checksum / magicless multi-job: same input as mt-multi-job-l3. */
    if (gen_after_small_single(outdir, "mt-multi-job-with-checksum-l3-w17-t1.zst",
                               3, 17, nb_workers, -1, 0, 1, 0, -1, -1)) return 1;
    if (gen_after_small_single(outdir, "mt-multi-job-magicless-l3-w17-t1.zst",
                               3, 17, nb_workers, -1, 0, 0, 1, -1, -1)) return 1;

    /* Strategy fixture: fresh fill, BtUltra2 override. The targetcblock
       MT fixture is the next fill (see src/compress/mt/tests.rs). */
    if (gen_fresh(outdir, "mt-multi-job-strategy-l3-w17-t1.zst", 1536 * 1024,
                   3, 17, nb_workers, ZSTD_btultra2, 0, 0, 0, -1, -1)) return 1;
    {
        unsigned char *in = alloc_fill(1536 * 1024);
        if (encode_owned(outdir, "mt-multi-job-targetcblock-l3-w17-t1.zst", in,
                         1536 * 1024, 3, 17, nb_workers, -1, 0, 0, 0, 65536,
                         -1, NULL, 0)) return 1;
    }

    /* Single-thread (nbWorkers=0) targetcblock fixtures: fresh fill,
       targetCBlockSize=65536 (see src/compress/frame/tests.rs). */
    if (gen_fresh(outdir, "mt-single-thread-targetcblock-l3-w17-t0.zst",
                   1536 * 1024, 3, 17, 0, -1, 0, 0, 0, 65536, -1)) return 1;
    if (gen_fresh(outdir, "mt-single-thread-targetcblock-empty-l3-w17-t0.zst",
                   0, 3, 17, 0, -1, 0, 0, 0, 65536, -1)) return 1;

    /* LDM fixtures: each is a fresh 1536 KiB fill, level 3, windowLog 17.
       Column fixtures use useRowMatchFinder=disable, row fixtures enable
       (docs/6.8.8-mt-ldm-column-strategies.md 6.8.8.9). */
    if (gen_fresh(outdir, "mt-multi-job-ldm-l3-w17-t1.zst", 1536 * 1024,
                   3, 17, nb_workers, -1, 1, 0, 0, -1, -1)) return 1;
    if (gen_fresh(outdir, "mt-multi-job-ldm-l3-w17-t1-greedy.zst", 1536 * 1024,
                   3, 17, nb_workers, ZSTD_greedy, 1, 0, 0, -1, 0)) return 1;
    if (gen_fresh(outdir, "mt-multi-job-ldm-l3-w17-t1-greedy-row.zst",
                   1536 * 1024, 3, 17, nb_workers, ZSTD_greedy, 1, 0, 0,
                   -1, 1)) return 1;
    if (gen_fresh(outdir, "mt-multi-job-ldm-l3-w17-t1-lazy.zst", 1536 * 1024,
                   3, 17, nb_workers, ZSTD_lazy, 1, 0, 0, -1, 0)) return 1;
    if (gen_fresh(outdir, "mt-multi-job-ldm-l3-w17-t1-lazy-row.zst",
                   1536 * 1024, 3, 17, nb_workers, ZSTD_lazy, 1, 0, 0,
                   -1, 1)) return 1;
    if (gen_fresh(outdir, "mt-multi-job-ldm-l3-w17-t1-lazy2.zst", 1536 * 1024,
                   3, 17, nb_workers, ZSTD_lazy2, 1, 0, 0, -1, 0)) return 1;
    if (gen_fresh(outdir, "mt-multi-job-ldm-l3-w17-t1-lazy2-row.zst",
                   1536 * 1024, 3, 17, nb_workers, ZSTD_lazy2, 1, 0, 0,
                   -1, 1)) return 1;
    if (gen_fresh(outdir, "mt-multi-job-ldm-l3-w17-t1-btlazy2.zst",
                   1536 * 1024, 3, 17, nb_workers, ZSTD_btlazy2, 1, 0, 0,
                   -1, 0)) return 1;

    /* Dictionary fixture: dict is the first fill from seed 0xDECA, input
       is the next fill; raw dictionary via ZSTD_CCtx_loadDictionary. */
    {
        s_rng = 0xDECA;
        unsigned char *dict = alloc_fill(65536);
        if (!dict) return 1;
        if (write_dict_file(outdir, "mt-multi-job-dict-l3-w17-t1.zst",
                            dict, 65536)) { free(dict); return 1; }
        unsigned char *in = alloc_fill(1536 * 1024);
        int rc = encode_owned(outdir, "mt-multi-job-dict-l3-w17-t1.zst", in,
                              1536 * 1024, 3, 17, nb_workers, -1, 0, 0, 0,
                              -1, -1, dict, 65536);
        free(dict);
        if (rc) return 1;
    }
    return 0;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -DZSTD_MULTITHREAD -pthread -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT" 1

# 1-thread vs 4-thread byte-exactness check (target/scratch)
TMP="$ROOT/target/mt-t4"
rm -rf "$TMP"
mkdir -p "$TMP"
"$BUILD/gen" "$TMP" 4
if cmp -s "$TMP/mt-multi-job-l3-w17-t1.zst" "$OUT/mt-multi-job-l3-w17-t1.zst"; then
    echo "mt-multi-job: nbWorkers=4 byte-identical to nbWorkers=1"
else
    echo "error: mt-multi-job differs between 1 and 4 workers" >&2
    exit 1
fi

# Report sizes
find "$OUT" -name '*.zst' -type f -size +1M -print | grep . && {
    echo "error: fixture exceeds 1 MB" >&2; exit 1;
} || true
echo "done. Fixtures in $OUT"

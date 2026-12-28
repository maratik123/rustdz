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

static void fill_structured(unsigned char *buf, size_t n) {
    uint32_t state = 1;
    size_t done = 0;
    while (done < n) {
        for (size_t k = 0; k < 256 && done < n; k++) {
            state = state * 1103515245u + 12345u;
            buf[done++] = (unsigned char)((state >> 16) & 0xff);
        }
        if (done < n) buf[done++] = 'a';
        if (done < n) buf[done++] = 'b';
        if (done < n) buf[done++] = 'c';
        if (done < n) buf[done++] = 'd';
    }
}

static void fill_deterministic_bs(unsigned char *buf, size_t n, size_t block_size) {
    unsigned char block[4096];
    for (size_t i = 0; i < block_size; i += 8) {
        uint64_t v = next_u64();
        size_t r = block_size - i < 8 ? block_size - i : 8;
        memcpy(block + i, &v, r);
    }
    size_t done = 0; size_t counter = 0;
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
        counter++; done += want;
    }
}

static void fill_rng(unsigned char *buf, size_t n) {
    size_t done = 0;
    while (done < n) {
        uint64_t v = next_u64();
        size_t r = n - done < 8 ? n - done : 8;
        memcpy(buf + done, &v, r);
        done += r;
    }
}

/* 13 1.1: three 1024-byte blocks (W10), LCG state 0x123456789ABCDEF0,
   mirroring the Rust test's double_fast_carried_history_input(). */
static void fill_double_fast_carried_history(unsigned char *buf) {
    uint64_t state = 0x123456789ABCDEF0ULL;
    for (size_t i = 0; i < 256; i++) buf[i] = (unsigned char)i;
    for (size_t i = 0; i < 768; i++) {
        state = state * 1000000009ULL + 12345ULL;
        buf[256 + i] = (i % 5 == 0) ? (unsigned char)'A' : (unsigned char)((state >> 32) & 0xff);
    }
    for (size_t i = 0; i < 1024; i++) {
        state = state * 1000000009ULL + 12345ULL;
        buf[1024 + i] = (i % 9 == 0) ? (unsigned char)'A' : (unsigned char)((state >> 32) & 0xff);
    }
    memcpy(buf + 1024 + 500, buf + 1024 + 100, 12);
    state = state * 1000000009ULL + 12345ULL;
    buf[2048] = (unsigned char)((state >> 32) & 0xff);
    memcpy(buf + 2049, buf + 1649, 32);
    for (size_t i = 33; i < 1024; i++) {
        state = state * 1000000009ULL + 12345ULL;
        buf[2048 + i] = (unsigned char)((state >> 32) & 0xff);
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

/* Like make_frame, but with an explicit nbWorkers (11.3.8.1 fixtures). */
static int make_frame_nb(const char *path, const unsigned char *in, size_t in_size,
                        int level, int window_log, int strategy, int nb_workers, int ldm) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    if (window_log >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, window_log);
    if (strategy >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy);
    if (ldm) ZSTD_CCtx_setParameter(ctx, ZSTD_c_enableLongDistanceMatching, ZSTD_ps_enable);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, nb_workers);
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

static int make_frame_reuse(const char *path1, const unsigned char *in1, size_t in1_size,
                           const char *path2, const unsigned char *in2, size_t in2_size,
                           int level, int window_log, int strategy) {
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, level);
    if (window_log >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, window_log);
    if (strategy >= 0) ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, strategy);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 0);
    size_t bound1 = ZSTD_compressBound(in1_size);
    unsigned char *out1 = malloc(bound1);
    if (!out1) { ZSTD_freeCCtx(ctx); return 1; }
    size_t out1_size = ZSTD_compress2(ctx, out1, bound1, in1, in1_size);
    int rc = (out1_size == (size_t)-1) ? 1 : 0;
    if (!rc) {
        FILE *f = fopen(path1, "wb");
        if (!f) rc = 1;
        else { if (fwrite(out1, 1, out1_size, f) != out1_size) rc = 1; fclose(f); }
    }
    free(out1);
    if (rc) { ZSTD_freeCCtx(ctx); return 1; }
    size_t bound2 = ZSTD_compressBound(in2_size);
    unsigned char *out2 = malloc(bound2);
    if (!out2) { ZSTD_freeCCtx(ctx); return 1; }
    size_t out2_size = ZSTD_compress2(ctx, out2, bound2, in2, in2_size);
    rc = (out2_size == (size_t)-1) ? 1 : 0;
    if (!rc) {
        FILE *f = fopen(path2, "wb");
        if (!f) rc = 1;
        else { if (fwrite(out2, 1, out2_size, f) != out2_size) rc = 1; fclose(f); }
    }
    free(out2);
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
    /* 11.3.7.4: encode_single_block raw: text 131072 + incompressible 98000
       + text 1000, L3/W17/BtOpt (second block: 138 seqs, splits_len == 0,
       saving < min_gain -> raw) */
    {
        unsigned char *in = malloc(230072); if (!in) return 1;
        s_rng = 1; fill_text(in, 131072);
        fill_incompressible(in + 131072, 98000);
        s_rng = 3; fill_text(in + 229072, 1000);
        if (write_one(outdir, "split-single-block-raw-w17.zst", in, 230072, 3, 17, 7, -1, 0)) return 1;
        free(in);
    }
    /* 11.3.7.4: encode_partition raw: text 131072 + text 2000 + structured
       71072, L3/W17/BtOpt (second block splits at 275: first partition
       compressed, final partition raw) */
    {
        unsigned char *in = malloc(204144); if (!in) return 1;
        s_rng = 1; fill_text(in, 131072);
        s_rng = 3; fill_text(in + 131072, 2000);
        fill_structured(in + 133072, 71072);
        if (write_one(outdir, "split-partition-raw-w17.zst", in, 204144, 3, 17, 7, -1, 0)) return 1;
        free(in);
    }
    /* 11.3.7.4: second frame on a reused CCtx: Greedy, L5/W17, two text
       131072 frames (seed 1, then seed 2) */
    {
        unsigned char *in1 = malloc(131072); if (!in1) return 1;
        unsigned char *in2 = malloc(131072); if (!in2) { free(in1); return 1; }
        s_rng = 1; fill_text(in1, 131072);
        s_rng = 2; fill_text(in2, 131072);
        char path1[1024], path2[1024];
        snprintf(path1, sizeof(path1), "%s/%s", outdir, "reuse-greedy-w17-1.zst");
        snprintf(path2, sizeof(path2), "%s/%s", outdir, "reuse-greedy-w17-2.zst");
        if (make_frame_reuse(path1, in1, 131072, path2, in2, 131072, 5, 17, 3)) {
            fprintf(stderr, "failed: reuse-greedy-w17\n");
            free(in1); free(in2); return 1;
        }
        free(in1); free(in2);
    }
    /* 11.3.8.1: double_fast + LDM, single-thread (DFast=2, L3/W17, LDM on).
        det = deterministic 4096-byte blocks (seed 0x5EED). */
    {
        unsigned char *in = malloc(131072); if (!in) return 1;
        s_rng = 0x5EED; fill_deterministic(in, 131072, 4096);
        char path[1024]; snprintf(path, sizeof(path), "%s/%s", outdir, "dfast-ldm-det-alone-st.zst");
        if (make_frame_nb(path, in, 131072, 3, 17, 2, 0, 1)) { fprintf(stderr, "failed: dfast-ldm-det-alone-st\n"); free(in); return 1; }
        free(in);
    }
    {
        unsigned char *in = malloc(262144 + 1024); if (!in) return 1;
        s_rng = 0x5EED; fill_deterministic(in, 131072, 4096);
        memset(in + 131072, 'A', 1024);
        s_rng = 0x5EED; fill_deterministic(in + 131072 + 1024, 131072, 4096);
        char path[1024]; snprintf(path, sizeof(path), "%s/%s", outdir, "dfast-ldm-detA-det-st.zst");
        if (make_frame_nb(path, in, 262144 + 1024, 3, 17, 2, 0, 1)) { fprintf(stderr, "failed: dfast-ldm-detA-det-st\n"); free(in); return 1; }
        free(in);
    }
    {
        unsigned char *in = malloc(262144 + 1024); if (!in) return 1;
        s_rng = 0x5EED; fill_deterministic(in, 131072, 4096);
        fill_incompressible(in + 131072, 1024);
        s_rng = 0x5EED; fill_deterministic(in + 131072 + 1024, 131072, 4096);
        char path[1024]; snprintf(path, sizeof(path), "%s/%s", outdir, "dfast-ldm-detInc-det-st.zst");
        if (make_frame_nb(path, in, 262144 + 1024, 3, 17, 2, 0, 1)) { fprintf(stderr, "failed: dfast-ldm-detInc-det-st\n"); free(in); return 1; }
        free(in);
    }
    /* 11.3.8.1: big multi-block DFast+LDM (det 300KiB + 'A' 1024 + det 300KiB),
        single-thread and nbWorkers=1. */
    {
        unsigned char *in = malloc(600 * 1024 + 1024); if (!in) return 1;
        s_rng = 0x5EED; fill_deterministic(in, 300 * 1024, 4096);
        memset(in + 300 * 1024, 'A', 1024);
        s_rng = 0x5EED; fill_deterministic(in + 300 * 1024 + 1024, 300 * 1024, 4096);
        char path[1024]; snprintf(path, sizeof(path), "%s/%s", outdir, "dfast-ldm-big-st.zst");
        if (make_frame_nb(path, in, 600 * 1024 + 1024, 3, 17, 2, 0, 1)) { fprintf(stderr, "failed: dfast-ldm-big-st\n"); free(in); return 1; }
        snprintf(path, sizeof(path), "%s/%s", outdir, "dfast-ldm-big-mt1.zst");
        if (make_frame_nb(path, in, 600 * 1024 + 1024, 3, 17, 2, 1, 1)) { fprintf(stderr, "failed: dfast-ldm-big-mt1\n"); free(in); return 1; }
        free(in);
    }
    /* 11.3.8.1: marginal-segment DFast+LDM (256-byte deterministic blocks,
        det 300KiB + 'A' 1024 + det 300KiB), single-thread and nbWorkers=1. */
    {
        unsigned char *in = malloc(600 * 1024 + 1024); if (!in) return 1;
        s_rng = 0x5EED; fill_deterministic_bs(in, 300 * 1024, 256);
        memset(in + 300 * 1024, 'A', 1024);
        s_rng = 0x5EED; fill_deterministic_bs(in + 300 * 1024 + 1024, 300 * 1024, 256);
        char path[1024]; snprintf(path, sizeof(path), "%s/%s", outdir, "dfast-ldm-marginal-st.zst");
        if (make_frame_nb(path, in, 600 * 1024 + 1024, 3, 17, 2, 0, 1)) { fprintf(stderr, "failed: dfast-ldm-marginal-st\n"); free(in); return 1; }
        snprintf(path, sizeof(path), "%s/%s", outdir, "dfast-ldm-marginal-mt1.zst");
        if (make_frame_nb(path, in, 600 * 1024 + 1024, 3, 17, 2, 1, 1)) { fprintf(stderr, "failed: dfast-ldm-marginal-mt1\n"); free(in); return 1; }
        free(in);
    }
    /* 11.3.8.2: dict (4096 deterministic, same seed as input) + non-opt
     * strategies, L3/W17 (W27 for the DFast pair), LDM off and on. */
    {
        unsigned char *dict = malloc(4096); if (!dict) return 1;
        s_rng = 0x5EED; fill_deterministic(dict, 4096, 4096);
        struct { size_t n; int w; int strat; int ldm; const char *name; } cases[] = {
            {8192, 17, 2, 0, "dict-dfast-w17-8192.zst"},
            {16384, 17, 2, 0, "dict-dfast-w17-16384.zst"},
            {32768, 17, 2, 0, "dict-dfast-w17-32768.zst"},
            {131072, 17, 2, 0, "dict-dfast-w17-131072.zst"},
            {300 * 1024, 17, 2, 0, "dict-dfast-w17-300k.zst"},
            {131072, 17, 2, 1, "dict-dfast-w17-131072-ldm.zst"},
            {131072, 27, 2, 0, "dict-dfast-w27-131072.zst"},
            {131072, 27, 2, 1, "dict-dfast-w27-131072-ldm.zst"},
            {131072, 17, 1, 0, "dict-fast-w17-131072.zst"},
            {131072, 17, 3, 0, "dict-greedy-w17-131072.zst"},
            {131072, 17, 4, 0, "dict-lazy-w17-131072.zst"},
            {131072, 17, 5, 0, "dict-lazy2-w17-131072.zst"},
            {131072, 17, 6, 0, "dict-btlazy2-w17-131072.zst"},
            {131072, 17, 1, 1, "dict-fast-w17-131072-ldm.zst"},
            {131072, 17, 3, 1, "dict-greedy-w17-131072-ldm.zst"},
            {131072, 17, 4, 1, "dict-lazy-w17-131072-ldm.zst"},
            {131072, 17, 5, 1, "dict-lazy2-w17-131072-ldm.zst"},
            {131072, 17, 6, 1, "dict-btlazy2-w17-131072-ldm.zst"},
        };
        for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
            unsigned char *in = malloc(cases[i].n); if (!in) { free(dict); return 1; }
            s_rng = 0x5EED; fill_deterministic(in, cases[i].n, 4096);
            char path[1024];
            snprintf(path, sizeof(path), "%s/%s", outdir, cases[i].name);
            if (make_frame_dict(path, dict, 4096, in, cases[i].n, 3, cases[i].w, cases[i].strat, cases[i].ldm)) {
                fprintf(stderr, "failed: %s\n", cases[i].name);
                free(in); free(dict); return 1;
            }
            free(in);
        }
        free(dict);
    }
    /* 11.3.8.4.6: dict 4096 deterministic (seed 0x5EED); input =
       fill_rng seed 1 (1024) + dict + fill_rng seed 2 (1024) = 6144,
       L3/W17, LDM off, BtOpt (7) / BtUltra (8) / BtUltra2 (9). */
    {
        unsigned char *dict = malloc(4096); if (!dict) return 1;
        s_rng = 0x5EED; fill_deterministic(dict, 4096, 4096);
        unsigned char *in = malloc(6144); if (!in) { free(dict); return 1; }
        s_rng = 1; fill_rng(in, 1024);
        memcpy(in + 1024, dict, 4096);
        s_rng = 2; fill_rng(in + 1024 + 4096, 1024);
        struct { int strat; const char *name; } cases[] = {
            {7, "dict-btopt-w17-6144-noldm.zst"},
            {8, "dict-btultra-w17-6144-noldm.zst"},
            {9, "dict-btultra2-w17-6144-noldm.zst"},
        };
        for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
            char path[1024];
            snprintf(path, sizeof(path), "%s/%s", outdir, cases[i].name);
            if (make_frame_dict(path, dict, 4096, in, 6144, 3, 17, cases[i].strat, 0)) {
                fprintf(stderr, "failed: %s\n", cases[i].name);
                free(in); free(dict); return 1;
            }
        }
        free(in); free(dict);
    }
    /* 13 1.3: DFast `attachDict`: dict 4096 deterministic (seed 0x5EED);
       input = fill_rng seed 1 (1024) + dict + fill_rng seed 2 (1024) =
       6144 (< the DFast attach cutoff of 16 KiB), L3/W17, DFast (2),
       LDM off and on. */
    {
        unsigned char *dict = malloc(4096); if (!dict) return 1;
        s_rng = 0x5EED; fill_deterministic(dict, 4096, 4096);
        unsigned char *in = malloc(6144); if (!in) { free(dict); return 1; }
        s_rng = 1; fill_rng(in, 1024);
        memcpy(in + 1024, dict, 4096);
        s_rng = 2; fill_rng(in + 1024 + 4096, 1024);
        struct { int ldm; const char *name; } cases[] = {
            {0, "dict-dfast-w17-6144-noldm.zst"},
            {1, "dict-dfast-w17-6144-ldm.zst"},
        };
        for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
            char path[1024];
            snprintf(path, sizeof(path), "%s/%s", outdir, cases[i].name);
            if (make_frame_dict(path, dict, 4096, in, 6144, 3, 17, 2, cases[i].ldm)) {
                fprintf(stderr, "failed: %s\n", cases[i].name);
                free(in); free(dict); return 1;
            }
        }
        free(in); free(dict);
    }
    /* 11.3.8.4: probe_repeat_pattern: dict 4096 deterministic (seed 0x5EED);
       input = fill_repeat(n) with input[4096..8192] = dict, L3/W17,
       DFast (2), LDM off. */
    {
        unsigned char *dict = malloc(4096); if (!dict) return 1;
        s_rng = 0x5EED; fill_deterministic(dict, 4096, 4096);
        struct { size_t n; const char *name; } cases[] = {
            {8192, "probe2-dfast-w17-8192-noldm.zst"},
            {16384, "probe2-dfast-w17-16384-noldm.zst"},
            {32768, "probe2-dfast-w17-32768-noldm.zst"},
        };
        for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
            unsigned char *in = malloc(cases[i].n); if (!in) { free(dict); return 1; }
            fill_repeat(in, cases[i].n);
            memcpy(in + 4096, dict, 4096);
            char path[1024];
            snprintf(path, sizeof(path), "%s/%s", outdir, cases[i].name);
            if (make_frame_dict(path, dict, 4096, in, cases[i].n, 3, 17, 2, 0)) {
                fprintf(stderr, "failed: %s\n", cases[i].name);
                free(in); free(dict); return 1;
            }
            free(in);
        }
        free(dict);
    }
    /* 13 1.1: double_fast carried entropy history: 3x1024 (W10, L3,
       DFast=2, LDM off). */
    {
        unsigned char *in = malloc(3072); if (!in) return 1;
        fill_double_fast_carried_history(in);
        if (write_one(outdir, "double-fast-carried-history-w10.zst", in, 3072, 3, 10, 2, -1, 0)) return 1;
        free(in);
    }
    return 0;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -DZSTD_MULTITHREAD -pthread -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"

cat > "$BUILD/gen_mt.c" <<'EOF'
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

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/audit";
    unsigned char *dict = malloc(4096); if (!dict) return 1;
    s_rng = 0x5EED; fill_deterministic(dict, 4096, 4096);
    unsigned char *in = malloc(1536 * 1024); if (!in) { free(dict); return 1; }
    s_rng = 0x5EED; fill_deterministic(in, 1536 * 1024, 4096);
    ZSTD_CCtx *ctx = ZSTD_createCCtx(); if (!ctx) { free(dict); free(in); return 1; }
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, 17);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_windowLog, 27);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_strategy, 7);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_enableLongDistanceMatching, ZSTD_ps_enable);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 1);
    if (ZSTD_isError(ZSTD_CCtx_loadDictionary(ctx, dict, 4096))) { ZSTD_freeCCtx(ctx); free(dict); free(in); return 1; }
    size_t bound = ZSTD_compressBound(1536 * 1024);
    unsigned char *out = malloc(bound); if (!out) { ZSTD_freeCCtx(ctx); free(dict); free(in); return 1; }
    size_t out_size = ZSTD_compress2(ctx, out, bound, in, 1536 * 1024);
    int rc = (out_size == (size_t)-1) ? 1 : 0;
    if (!rc) {
        char path[1024];
        snprintf(path, sizeof(path), "%s/%s", outdir, "dict-ldm-btopt-w27-mt.zst");
        FILE *f = fopen(path, "wb");
        if (!f) rc = 1;
        else { if (fwrite(out, 1, out_size, f) != out_size) rc = 1; fclose(f); }
    }
    free(out); ZSTD_freeCCtx(ctx); free(dict); free(in);
    return rc;
}
EOF

gcc -O2 -DZSTD_MULTITHREAD -pthread -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen_mt.c" \
    -o "$BUILD/gen_mt" -lm

"$BUILD/gen_mt" "$OUT"
echo "done. Audit fixtures in $OUT"

#!/usr/bin/env bash
# Regenerates byte-exact ZDICT finalize / genRandomDict fixtures in
# tests/data/zdict/. Builds the C reference implementation (gitignored
# zstd-rs/) into target/zdict16.6-build/. Deterministic: same C source
# + same compiler flags => same bytes.
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/zdict16.6-build"
SRC="$ROOT/zstd-rs/zstd-safe/zstd-sys/zstd"
OUT="$ROOT/tests/data/zdict"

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
#include "zstd.h"
#include "zdict.h"

static uint32_t rotl32(uint32_t x, int r) { return (x << r) | (x >> (32 - r)); }

static uint32_t RAND(uint32_t *src) {
    static const uint32_t prime1 = 2654435761U;
    static const uint32_t prime2 = 2246822519U;
    uint32_t rand32 = *src;
    rand32 *= prime1;
    rand32 += prime2;
    rand32 = rotl32(rand32, 13);
    *src = rand32;
    return rotl32(rand32, 27);
}

static void RAND_buffer(uint32_t *seed, void *ptr, size_t size) {
    size_t i;
    unsigned char *op = ptr;
    for (i = 0; i + 4 <= size; i += 4) {
        uint32_t v = RAND(seed);
        memcpy(op + i, &v, 4);
    }
    for (; i < size; i++)
        op[i] = RAND(seed) & 0xff;
}

static int genRandomDict(uint32_t dictID, uint32_t seed, size_t dictSize,
                         unsigned char *fullDict) {
    unsigned numSamples = 4;
    size_t sampleSizes[4];
    unsigned char *samples = malloc(5000);
    if (!samples)
        return 1;
    unsigned literalValue = 1;
    size_t samplesPos = 0;
    size_t currSize = 1;
    while (literalValue <= 4) {
        sampleSizes[literalValue - 1] = currSize;
        for (size_t k = 0; k < currSize; k++)
            samples[samplesPos++] = (unsigned char)literalValue;
        literalValue++;
        currSize *= 16;
    }
    size_t headerSize = dictSize / 4;
    if (headerSize < 256)
        headerSize = 256;
    size_t dictContentSize = dictSize - headerSize;
    unsigned char *dictContent = fullDict + headerSize;
    if (dictContentSize < 128 || dictSize < 256) {
        free(samples);
        return 1;
    }
    ZDICT_params_t p;
    memset(&p, 0, sizeof(p));
    p.dictID = dictID;
    p.notificationLevel = 1;
    RAND_buffer(&seed, dictContent, dictContentSize);
    size_t r = ZDICT_finalizeDictionary(fullDict, dictSize, dictContent,
                                        dictContentSize, samples, sampleSizes,
                                        numSamples, p);
    free(samples);
    return ZDICT_isError(r) ? 1 : 0;
}

static void write_file(const char *path, const unsigned char *data, size_t n) {
    FILE *f = fopen(path, "wb");
    if (!f) {
        perror(path);
        exit(1);
    }
    if (fwrite(data, 1, n, f) != n) {
        perror("fwrite");
        exit(1);
    }
    fclose(f);
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s <outdir>\n", argv[0]);
        return 1;
    }
    const char *outdir = argv[1];
    unsigned char content[1000];
    for (int i = 0; i < 1000; i++)
        content[i] = (unsigned char)('A' + (i % 251));
    size_t sizes[4] = {1, 16, 256, 4096};
    unsigned char samples[4373];
    size_t pos = 0;
    for (int v = 1; v <= 4; v++)
        for (size_t k = 0; k < sizes[v - 1]; k++)
            samples[pos++] = (unsigned char)v;
    const char *names[3] = {"finalize_level0", "finalize_level3",
                            "finalize_level22"};
    int levels[3] = {0, 3, 22};
    for (int idx = 0; idx < 3; idx++) {
        unsigned char out[2000];
        memset(out, 0, sizeof(out));
        ZDICT_params_t p;
        memset(&p, 0, sizeof(p));
        p.dictID = 12345;
        p.compressionLevel = levels[idx];
        p.notificationLevel = 0;
        size_t r = ZDICT_finalizeDictionary(out, 2000, content, 1000, samples,
                                            sizes, 4, p);
        if (ZDICT_isError(r)) {
            fprintf(stderr, "%s failed: %s\n", names[idx],
                    ZDICT_getErrorName(r));
            return 1;
        }
        char path[512];
        snprintf(path, sizeof(path), "%s/%s.bin", outdir, names[idx]);
        write_file(path, out, r);
    }
    struct {
        uint32_t id, seed;
        size_t size;
    } cases[3] = {{12345, 42, 1024}, {7, 1, 512}, {999, 123456, 4096}};
    for (int i = 0; i < 3; i++) {
        unsigned char *full = malloc(cases[i].size);
        if (!full || genRandomDict(cases[i].id, cases[i].seed,
                                   cases[i].size, full)) {
            fprintf(stderr, "genRandomDict case %d failed\n", i);
            return 1;
        }
        char path[512];
        snprintf(path, sizeof(path), "%s/genrandom_%d.bin", outdir, i);
        write_file(path, full, cases[i].size);
        free(full);
    }
    return 0;
}
EOF

gcc -O2 -DZSTD_DISABLE_ASM -I "$BUILD/zstd/lib" -o "$BUILD/gen" "$BUILD/gen.c" \
    "$BUILD/zstd/lib/common/"*.c \
    "$BUILD/zstd/lib/compress/"*.c \
    "$BUILD/zstd/lib/decompress/"*.c \
    "$BUILD/zstd/lib/dictBuilder/"*.c

"$BUILD/gen" "$OUT"

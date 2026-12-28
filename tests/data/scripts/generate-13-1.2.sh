#!/usr/bin/env bash
# Regenerates the 13.1.2 superblock write_entropy edge fixture in tests/data/audit/.
# Builds the C reference implementation (gitignored zstd-rs/) into target/ref-build-13-1.2/.
# Deterministic: same C source + same compiler flags => same bytes.
# Usage: generate-13-1.2.sh [audit-outdir]
set -euo pipefail

cd "$(dirname "$0")/../../.."
ROOT="$(pwd)"
BUILD="$ROOT/target/ref-build-13-1.2"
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

int main(int argc, char **argv) {
    const char *outdir = argc > 1 ? argv[1] : "tests/data/audit";
    unsigned char in[16];
    memset(in, 'A', sizeof(in));
    ZSTD_CCtx *ctx = ZSTD_createCCtx();
    if (!ctx) return 1;
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_compressionLevel, 3);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_targetCBlockSize, 1024);
    ZSTD_CCtx_setParameter(ctx, ZSTD_c_nbWorkers, 0);
    size_t bound = ZSTD_compressBound(sizeof(in));
    unsigned char *out = malloc(bound);
    if (!out) { ZSTD_freeCCtx(ctx); return 1; }
    size_t out_size = ZSTD_compress2(ctx, out, bound, in, sizeof(in));
    int rc = (out_size == (size_t)-1) ? 1 : 0;
    if (!rc) {
        char path[1024];
        snprintf(path, sizeof(path), "%s/superblock-write-entropy-seqhead4-l3.zst", outdir);
        FILE *f = fopen(path, "wb");
        if (!f) rc = 1;
        else { if (fwrite(out, 1, out_size, f) != out_size) rc = 1; fclose(f); }
    }
    free(out);
    ZSTD_freeCCtx(ctx);
    return rc;
}
EOF

( cd "$BUILD/zstd/build/single_file_libs" && \
    python3 combine.py -r ../../lib -x legacy/zstd_legacy.h -o "$BUILD/zstd.c" zstd-in.c )

gcc -O2 -DZSTD_MULTITHREAD -pthread -I"$BUILD/zstd/lib" "$BUILD/zstd.c" "$BUILD/gen.c" \
    -o "$BUILD/gen" -lm

"$BUILD/gen" "$OUT"
echo "done. Fixture in $OUT"

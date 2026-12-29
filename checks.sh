#!/usr/bin/env bash
set -euo pipefail

command -v cargo-nextest >/dev/null || { echo "cargo-nextest required"; exit 1; }

shellcheck checks.sh coverage.sh tests/data/scripts/*.sh

cargo fmt --all -- --check

cargo check --quiet --workspace --all-targets --all-features
cargo check --quiet --workspace --no-default-features

cargo clippy --quiet --workspace --all-targets --all-features -- -D warnings -W clippy::all
cargo clippy --quiet --workspace --no-default-features -- -D warnings -W clippy::all

cargo test --quiet --workspace --doc
# nextest runs lib+bins+tests (no benches/doc tests; doc tests run above,
# benches run on i686 below). --fail-fast preserves cargo test's
# abort-on-first-failing-binary behavior.
cargo nextest run --workspace --all-features --fail-fast

AR_i686_unknown_linux_gnu="ar" CC_i686_unknown_linux_gnu="gcc -m32" cargo test --target i686-unknown-linux-gnu --quiet --workspace --doc
AR_i686_unknown_linux_gnu="ar" CC_i686_unknown_linux_gnu="gcc -m32" cargo nextest run --target i686-unknown-linux-gnu --workspace --all-features --fail-fast -- --skip partition_rle_bounded_sweep
AR_i686_unknown_linux_gnu="ar" CC_i686_unknown_linux_gnu="gcc -m32" cargo test --target i686-unknown-linux-gnu --quiet --workspace --bench histogram --bench workspace_reuse --all-features
AR_i686_unknown_linux_gnu="ar" CC_i686_unknown_linux_gnu="gcc -m32" cargo test --release --target i686-unknown-linux-gnu --quiet -p rustdz --features std partition_rle_bounded_sweep

# Feature matrix: each combination must compile and pass tests.
cargo test --quiet -p rustdz --features std -- --skip partition_rle_bounded_sweep
cargo test --quiet -p rustdz --features async -- --skip partition_rle_bounded_sweep
cargo test --quiet -p rustdz --features parallel -- --skip partition_rle_bounded_sweep
cargo test --quiet -p rustdz --features "parallel rayon" -- --skip partition_rle_bounded_sweep
cargo test --quiet -p rustdz --features "async parallel" -- --skip partition_rle_bounded_sweep
cargo test --quiet -p rustdz --features "async parallel rayon" -- --skip partition_rle_bounded_sweep
# zstd-rs-compat: only `std` runs the full suite. Feature-independent tests are
# already covered by `--workspace --all-targets --all-features` above and by the
# `std` run; each other combination runs only the five feature-gated test
# binaries (async_wrappers, parallel_sync, async_parallel_stress, golden_mt,
# golden_13_2_2) — the only tests whose content changes with features.
cargo nextest run -p zstd-rs-compat --features std --fail-fast
cargo test --quiet -p zstd-rs-compat --features async --test async_wrappers --test parallel_sync --test async_parallel_stress --test golden_mt --test golden_13_2_2
cargo test --quiet -p zstd-rs-compat --features parallel --test async_wrappers --test parallel_sync --test async_parallel_stress --test golden_mt --test golden_13_2_2
cargo test --quiet -p zstd-rs-compat --features "parallel rayon" --test async_wrappers --test parallel_sync --test async_parallel_stress --test golden_mt --test golden_13_2_2
cargo test --quiet -p zstd-rs-compat --features "async parallel" --test async_wrappers --test parallel_sync --test async_parallel_stress --test golden_mt --test golden_13_2_2
cargo test --quiet -p zstd-rs-compat --features "async parallel rayon" --test async_wrappers --test parallel_sync --test async_parallel_stress --test golden_mt --test golden_13_2_2
cargo test --quiet -p c-compat
cargo test --quiet -p zstd-cli

cargo audit
cargo outdated
cargo machete

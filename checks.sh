#!/usr/bin/env bash
set -euo pipefail

shellcheck checks.sh coverage.sh tests/data/scripts/*.sh

cargo fmt --all -- --check

cargo check --quiet --workspace --all-targets --all-features
cargo check --quiet --workspace --no-default-features

cargo clippy --quiet --workspace --all-targets --all-features -- -D warnings -W clippy::all
cargo clippy --quiet --workspace --no-default-features -- -D warnings -W clippy::all

cargo test --quiet --workspace --doc
cargo test --quiet --workspace --all-targets --all-features

AR_i686_unknown_linux_gnu="ar" CC_i686_unknown_linux_gnu="gcc -m32" cargo test --target i686-unknown-linux-gnu --quiet --workspace --doc
AR_i686_unknown_linux_gnu="ar" CC_i686_unknown_linux_gnu="gcc -m32" cargo test --target i686-unknown-linux-gnu --quiet --workspace --all-targets --all-features

# Feature matrix: each combination must compile and pass tests.
cargo test --quiet -p rustdz --features std
cargo test --quiet -p rustdz --features async
cargo test --quiet -p rustdz --features parallel
cargo test --quiet -p rustdz --features "parallel rayon"
cargo test --quiet -p rustdz --features "async parallel"
cargo test --quiet -p rustdz --features "async parallel rayon"
cargo test --quiet -p zstd-rs-compat --features std
cargo test --quiet -p zstd-rs-compat --features async
cargo test --quiet -p zstd-rs-compat --features parallel
cargo test --quiet -p zstd-rs-compat --features "parallel rayon"
cargo test --quiet -p zstd-rs-compat --features "async parallel"
cargo test --quiet -p zstd-rs-compat --features "async parallel rayon"
cargo test --quiet -p c-compat
cargo test --quiet -p zstd-cli

cargo audit
cargo outdated
cargo machete

#!/usr/bin/env bash
set -euo pipefail

# Use host gcc -m32 instead of an i686 cross compiler.
export CC_i686_unknown_linux_gnu="gcc -m32"
export AR_i686_unknown_linux_gnu="ar"

shellcheck checks.sh tests/data/scripts/*.sh
cargo check --quiet --workspace --all-targets --all-features
cargo fmt --all -- --check
cargo clippy --quiet --workspace --all-targets --all-features -- -D warnings -W clippy::all
cargo test --quiet --workspace --all-targets --all-features
cargo test --quiet --workspace --doc
cargo test --target i686-unknown-linux-gnu --quiet --workspace --all-targets --all-features
cargo test --target i686-unknown-linux-gnu --quiet --workspace --doc

# Feature matrix: each combination must compile and pass tests.
cargo check --quiet --no-default-features
cargo test --quiet --features std
cargo test --quiet --features async
cargo test --quiet --features parallel
cargo test --quiet --features "parallel rayon"
cargo test --quiet --features "async parallel"
cargo test --quiet --features "async parallel rayon"

cargo audit
cargo outdated
cargo machete

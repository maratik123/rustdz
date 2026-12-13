#!/usr/bin/env bash
set -euo pipefail

shellcheck checks.sh tests/data/scripts/*.sh
cargo check --quiet --workspace --all-targets --all-features
cargo fmt --all -- --check
cargo clippy --quiet --workspace --all-targets --all-features -- -D warnings -W clippy::all
cargo test --quiet --workspace --all-targets --all-features
cargo test --quiet --workspace --doc
cargo audit
cargo outdated
cargo machete

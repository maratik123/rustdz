#!/usr/bin/env bash
set -euo pipefail

cargo +nightly llvm-cov clean --workspace

cargo +nightly llvm-cov --branch --workspace --all-targets --all-features --no-report

for crate in rustdz zstd-rs-compat; do
    for features in "std" "async" "parallel" "parallel rayon" "async parallel" "async parallel rayon"; do
        cargo +nightly llvm-cov --branch --workspace --no-report -p "$crate" --features "$features"
    done
done
cargo +nightly llvm-cov --branch --workspace --no-report -p c-compat
cargo +nightly llvm-cov --branch --workspace --no-report -p zstd-cli

cargo +nightly llvm-cov report --workspace --html
cargo +nightly llvm-cov report --workspace
cargo +nightly llvm-cov report --workspace --json --output-path target/llvm-cov/coverage.json
cargo +nightly llvm-cov report --workspace --lcov --output-path target/llvm-cov/lcov.info

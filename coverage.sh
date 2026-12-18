#!/usr/bin/env bash
set -euo pipefail

cargo llvm-cov clean --workspace

cargo llvm-cov --workspace --all-targets --all-features --no-report

for features in "std" "async" "parallel" "parallel rayon" "async parallel" "async parallel rayon"; do
    cargo llvm-cov --workspace --no-report --features "$features"
done

cargo llvm-cov report --workspace --html
cargo llvm-cov report --workspace

#!/usr/bin/env bash
# CI gate: the exact commands CLAUDE.md requires before declaring work done.
# Called from .github/workflows/ci.yml AND runnable directly by a developer —
# both paths run this same script, so there's no drift between "what CI
# checks" and "what you can check yourself before pushing".
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

echo "==> cargo fmt --check"
cargo fmt --all -- --check

echo "==> cargo clippy"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> cargo build"
cargo build --workspace

echo "==> cargo test"
cargo test --workspace

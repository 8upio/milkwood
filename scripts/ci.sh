#!/usr/bin/env sh
# Local CI: formatting, lints and tests. GitHub only builds.
# Run it by hand, or enable the pre-push hook once per clone:
#   git config core.hooksPath .githooks
set -eu
cd "$(dirname "$0")/.."

echo "==> cargo fmt"
cargo fmt --all -- --check

echo "==> cargo clippy"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> cargo test"
cargo test --workspace --release

echo "==> all checks passed"

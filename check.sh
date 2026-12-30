#!/bin/sh
set -eu

cd "$(dirname "$0")"

./format.sh --check
cargo clippy --locked --all-targets -- -D warnings
for feature in cli reqwest reqwest-blocking uuid; do
    cargo clippy --locked --all-targets --features "$feature" -- -D warnings
done
cargo clippy --locked --all-targets --all-features -- -D warnings
export RUSTDOCFLAGS="${RUSTDOCFLAGS:-} -D warnings"
cargo doc --locked --no-deps
cargo doc --locked --all-features --no-deps

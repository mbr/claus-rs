#!/bin/sh
set -eu

cd "$(dirname "$0")"

cargo test --locked
cargo test --locked --all-features --all-targets
cargo test --locked --all-features --doc

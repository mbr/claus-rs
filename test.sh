#!/bin/sh
set -eu

cd "$(dirname "$0")"

cargo test --locked
cargo test --locked --all-features --all-targets
cargo test --locked --all-features --doc
# Downstream dependencies can change how JSON numbers and raw data decode.
cargo test --locked --test persistent --features serde_json/arbitrary_precision,serde_json/raw_value

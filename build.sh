#!/bin/sh
set -eu

cd "$(dirname "$0")"

cargo build --locked --features cli
cargo build --locked --example streaming --features reqwest
cargo build --locked --example assistant --example simple_chat --features reqwest-blocking

#!/bin/sh
set -eu

cd "$(dirname "$0")"

case "${1:-}" in
    '') mode=--write ;;
    --check) mode=--check ;;
    *) echo "Usage: $0 [--check]" >&2; exit 1 ;;
esac

# Pass import settings on the command line so stable `rustfmt` accepts them.
cargo fmt -- --config group_imports=StdExternalCrate,imports_granularity=Crate "$@"
nixfmt "$@" flake.nix
prettier "$mode" ./*.md tests/fixtures/*/*.md .github/workflows/ci.yml

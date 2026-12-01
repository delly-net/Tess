#!/usr/bin/env bash
# Build the bootstrap frontend and run the M5 (syntax) and M6 (semantic)
# consistency / self-hosting tests.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"

"$here/build.sh"

cd "$root/compiler"
cargo test --test m5 --test m6

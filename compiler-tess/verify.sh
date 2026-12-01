#!/usr/bin/env bash
# Build the bootstrap compiler and run the M5 (syntax), M6 (semantic) and
# M7 (LLVM IR code generation) consistency / self-hosting tests.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"

"$here/build.sh"

cd "$root/compiler"
cargo test --test m5 --test m6 --test m7 --test m8

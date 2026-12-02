#!/usr/bin/env bash
# Build `tess` from the bootstrap module graph with the Rust reference
# compiler. `src/90_main.tess` is the root; its `import "..." as ...;` lines
# load every other fragment. Run from anywhere; paths are resolved from this
# script.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"

tessc="${TESS__TESSC:-$root/compiler/target/debug/tessc.exe}"
if [[ ! -x "$tessc" ]]; then
    echo "tessc not found: $tessc (build compiler/ first or set TESS__TESSC)" >&2
    exit 2
fi

# Embed compiler/src/runtime.c as Tess source so `tess build` can write it out
# when no external runtime.c is found.
python=""
for candidate in python python3; do
    if command -v "$candidate" >/dev/null 2>&1 && "$candidate" -c "import sys" >/dev/null 2>&1; then
        python="$candidate"
        break
    fi
done
if [[ -z "$python" ]]; then
    echo "python not found; needed to embed compiler/src/runtime.c" >&2
    exit 2
fi
"$python" "$here/gen_runtime_src.py"

# The compiler version comes from the build information in compiler/Cargo.toml
# (CARGO_PKG_VERSION for the Rust reference compiler). `--version` reads the
# generated fragment; the Windows VERSIONINFO resource must match it.
"$python" "$here/gen_version_src.py"

cargo_version="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' "$root/compiler/Cargo.toml" | head -n1)"
resource_version="$(sed -n 's/.*VALUE "ProductVersion", "\([^"]*\)".*/\1/p' "$here/resources/tess.rc" | head -n1)"
expected_version="$cargo_version"
case "$expected_version" in
    *.*.*.*) ;;
    *.*.*) expected_version="$expected_version.0" ;;
esac
if [[ "$resource_version" != "$expected_version" ]]; then
    echo "resources/tess.rc ProductVersion ($resource_version) does not match compiler/Cargo.toml ($cargo_version); update the four VERSIONINFO fields" >&2
    exit 2
fi

case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) exe="$here/build/tess.exe" ;;
    *) exe="$here/build/tess" ;;
esac

mkdir -p "$here/build"

# Embed the program icon and VERSIONINFO resource on Windows. `llvm-rc` ships
# with LLVM alongside `clang`; the resulting `.res` is forwarded to `tessc
# build` through `--link-arg` so clang hands it to the linker.
link_args=()
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*)
        llvm_rc="${TESS_LLVM_RC:-}"
        if [[ -z "$llvm_rc" ]]; then
            for prefix in "${TESS_LLVM_PREFIX:-}" "${LLVM_SYS_231_PREFIX:-}" "/c/Program Files/LLVM" "C:/Program Files/LLVM"; do
                prefix="${prefix//\\//}"
                if [[ -n "$prefix" && -x "$prefix/bin/llvm-rc.exe" ]]; then
                    llvm_rc="$prefix/bin/llvm-rc.exe"
                    break
                fi
            done
        fi
        if [[ -z "$llvm_rc" ]] && command -v llvm-rc >/dev/null 2>&1; then
            llvm_rc="$(command -v llvm-rc)"
        fi
        if [[ -z "$llvm_rc" ]]; then
            echo "llvm-rc not found; install LLVM 23.1 or set TESS_LLVM_RC" >&2
            exit 2
        fi
        # `llvm-rc` resolves the icon path against the current directory, so
        # run from `compiler-tess/` where `../design/icon/tess.ico` resolves.
        ( cd "$here" && "$llvm_rc" -fo "$here/build/tess.res" resources/tess.rc )
        link_args+=(--link-arg "$here/build/tess.res")
        ;;
esac

# The driver root imports the other fragments directly; there is no textual
# concatenation. `90_main.tess` is the module graph root, and the Rust
# reference compiler (v0.4) loads the whole graph.
entry="$here/src/90_main.tess"

if [[ ${#link_args[@]} -gt 0 ]]; then
    "$tessc" build -o "$exe" "${link_args[@]}" "$entry"
else
    "$tessc" build -o "$exe" "$entry"
fi
echo "built $exe"

# Self-check: the bootstrap frontend must accept its own module graph.
"$exe" --diag-digest "$entry"
echo "self-check: no diagnostics"

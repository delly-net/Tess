#!/usr/bin/env bash
# Concatenate the bootstrap sources and build `tess` with the Rust
# reference compiler. Run from anywhere; paths are resolved from this script.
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

case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) exe="$here/build/tess.exe" ;;
    *) exe="$here/build/tess" ;;
esac

mkdir -p "$here/build"
cat \
    "$here/src/00_prelude.tess" \
    "$here/src/10_token.tess" \
    "$here/src/15_ast.tess" \
    "$here/src/20_diag.tess" \
    "$here/src/30_lexer.tess" \
    "$here/src/40_parser.tess" \
    "$here/src/45_ast_parser.tess" \
    "$here/src/50_json.tess" \
    "$here/src/55_fmt.tess" \
    "$here/src/58_doc.tess" \
    "$here/src/60_ty.tess" \
    "$here/src/70_sema.tess" \
    "$here/src/80_codegen.tess" \
    "$here/src/82_codegen_expr.tess" \
    "$here/src/85_runtime_src.tess" \
    "$here/src/88_dap.tess" \
    "$here/src/90_main.tess" \
    > "$here/build/tessc_tess.tess"

"$tessc" build -o "$exe" "$here/build/tessc_tess.tess"
echo "built $exe"

# Self-check: the bootstrap frontend must accept its own source.
"$exe" --diag-digest "$here/build/tessc_tess.tess"
echo "self-check: no diagnostics"

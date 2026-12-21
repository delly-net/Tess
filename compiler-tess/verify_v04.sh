#!/usr/bin/env bash
# v0.4 bootstrap parity check (M13-M17).
#
# Compares the bootstrap compiler's module-graph behaviour with the Rust
# reference compiler on the shared `compiler/tests/v04_fixtures` corpus:
#
#   * diagnostics: (code, file basename, 1-based line, column) must match;
#   * `ok/*` programs must run with the expected stdout;
#   * standard-library roots, `E3009` ambiguity and `tessc stdlib` must agree;
#   * `--stdlib-dir` must override `TESS_STDLIB` rather than merge with it.
#
# Run from compiler-tess/verify.sh after build.sh; needs no Python.
set -euo pipefail
export LC_ALL=C

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
fixtures="$root/compiler/tests/v04_fixtures"
# Linux naming first; fall back to Windows `.exe` when run from Git Bash so
# verify.ps1 can share this script.
tessrc="$root/compiler/target/debug/tessrc"
if [[ ! -x "$tessrc" && -x "$tessrc.exe" ]]; then
    tessrc="$tessrc.exe"
fi
tessc="$here/build/tessc"
if [[ ! -x "$tessc" && -x "$tessc.exe" ]]; then
    tessc="$tessc.exe"
fi
# The bootstrap `run` path (M23C) links through the self-hosted `tess-link`
# and the prebuilt runtime archive. Resolve both here so this script also works
# when invoked directly or before the caller exports them. `verify.sh` and
# `verify.ps1` call this script before their own ABI/ctypes steps, and Windows
# Git Bash needs the `.exe` suffix on the linker path.
case "$(uname -s 2>/dev/null || echo unknown)" in
    MINGW*|MSYS*|CYGWIN*)
        runtime_triple="x86_64-pc-windows-msvc"
        runtime_name="tessrt.lib"
        ;;
    *)
        runtime_triple="x86_64-unknown-linux-gnu"
        runtime_name="libtessrt.a"
        ;;
esac
: "${TESS_LINK:=$root/compiler/target/debug/tess-link}"
if [[ ! -x "$TESS_LINK" && -x "$TESS_LINK.exe" ]]; then
    TESS_LINK="$TESS_LINK.exe"
fi
export TESS_LINK
: "${TESS_RUNTIME_ARCHIVE:=$root/runtime/prebuilt/$runtime_triple/$runtime_name}"
export TESS_RUNTIME_ARCHIVE

root_a="$fixtures/stdlib/root_a"
root_b="$fixtures/stdlib/root_b"
stdlib_main="$fixtures/stdlib/main"

failures=()

# Reduce JSON Lines diagnostics on stdin to `code<TAB>basename<TAB>line<TAB>column`
# rows, sorted the same way the former Python check sorted its tuples.
format_diagnostics() {
    sed -n 's/.*"code":"\([^"]*\)".*"span":{"file":"\([^"]*\)","start":{"line":\([0-9]*\),"column":\([0-9]*\)}.*/\1\t\2\t\3\t\4/p' \
        | awk -F'\t' -v OFS='\t' '{
              gsub(/\\/, "/", $2)
              count = split($2, parts, "/")
              $2 = parts[count]
              print
          }' \
        | sort -t$'\t' -k1,1 -k2,2 -k3,3n -k4,4n
}

diagnostics() {
    local exe="$1" path="$2"
    shift 2
    # `check` exits 1 when it reports diagnostics; that is the expected case
    # here, so the pipeline must not fail the script under `set -e`.
    "$exe" check --diagnostics=json "$@" "$path" 2>/dev/null | format_diagnostics || true
}

check_diagnostics() {
    local path="$1"
    shift
    local rust boot
    rust="$(diagnostics "$tessrc" "$path" "$@")"
    boot="$(diagnostics "$tessc" "$path" "$@")"
    if [[ "$rust" != "$boot" ]]; then
        failures+=("diagnostics differ for $path"$'\n'"  rust: $rust"$'\n'"  tessc: $boot")
    fi
}

check_run() {
    local name="$1" want="$2"
    local path="$fixtures/ok/$name/main.tess"
    local out rc=0
    out="$("$tessc" run "$path" 2>/dev/null)" || rc=$?
    if [[ $rc -ne 0 || "$out" != "$want" ]]; then
        failures+=("run $name: exit=$rc stdout=$(printf '%q' "$out") want $(printf '%q' "$want")")
    fi
}

if [[ ! -x "$tessrc" ]]; then
    echo "missing reference compiler: $tessrc" >&2
    exit 2
fi
if [[ ! -x "$tessc" ]]; then
    echo "missing bootstrap compiler: $tessc" >&2
    exit 2
fi

# Relative-path file imports: diagnostics parity.
for entry in "$fixtures/ok"/*; do
    if [[ -f "$entry/main.tess" ]]; then
        check_diagnostics "$entry/main.tess"
    fi
done
for entry in "$fixtures/err"/*; do
    for needle in main.tess usemod.tess; do
        if [[ -f "$entry/$needle" ]]; then
            check_diagnostics "$entry/$needle"
        fi
    done
done

# Standard-library roots (M17): diagnostics parity.
for entry in "$stdlib_main"/*; do
    check_diagnostics "$entry" --stdlib-dir "$root_a" --stdlib-dir "$root_b"
done

# Expected runtime output for the multi-file `ok` programs.
check_run basic "hello, Tess"
check_run types "20 7 5 1"
check_run diamond "6 7"
check_run aliases "10"

# `tessc stdlib` and CLI-over-env precedence.
out=""
rc=0
out="$("$tessc" stdlib --stdlib-dir "$root_a" --stdlib-dir "$root_b" 2>/dev/null)" || rc=$?
if [[ $rc -ne 0 || "$out" != *"stdlib roots (2):"* ]]; then
    failures+=("tessc stdlib roots: $(printf '%q' "$out")")
fi

rc=0
out="$("$tessc" stdlib --stdlib-dir "$root_a" --stdlib-dir "$root_b" \
    "std::fs" 2>/dev/null)" || rc=$?
if [[ $rc -ne 0 || "$out" != *"builtin"* ]]; then
    failures+=("tessc stdlib std::fs: $(printf '%q' "$out")")
fi

rc=0
out="$("$tessc" stdlib --stdlib-dir "$root_a" --stdlib-dir "$root_b" \
    "std::dup" 2>/dev/null)" || rc=$?
if [[ $rc -ne 1 || "$out" != *"ambiguous"* ]]; then
    failures+=("tessc stdlib std::dup: $(printf '%q' "$out")")
fi

rc=0
out="$(TESS_STDLIB="$root_b" "$tessc" stdlib --stdlib-dir "$root_a" \
    "std::dup" 2>/dev/null)" || rc=$?
if [[ $rc -ne 0 || "${out//\\//}" != *"root_a"* ]]; then
    failures+=("CLI should replace TESS_STDLIB: $(printf '%q' "$out")")
fi

if (( ${#failures[@]} > 0 )); then
    printf '%s\n' "${failures[@]}" >&2
    exit 1
fi
echo "v0.4 bootstrap parity: diagnostics, run output and stdlib agree"

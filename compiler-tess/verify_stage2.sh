#!/usr/bin/env bash
# Verify the bootstrap fixed point: stage1 -> stage2 -> stage3.
#
# stage1 is the self-hosted compiler at compiler-tess/build/tessc (produced by
# build.sh from the Rust reference compiler). stage1 builds itself to stage2,
# stage2 builds itself to stage3, and all three binaries must be byte-identical.
# The same check backs compiler/tests/m23d.rs.
#
# Each self-build takes roughly 105s and peaks at about 2.8 GiB on the 8 GiB
# development machine, so run this script serially (never in parallel with
# other bootstrap builds).
#
# Usage:
#   compiler-tess/verify_stage2.sh
#
# Environment overrides:
#   TESS_STAGE1            stage1 compiler (default: compiler-tess/build/tessc)
#   TESS_STAGE2_WORK       output directory (default: compiler-tess/build/stage2)
#   TESS_LINK              tess-link executable
#   TESS_RUNTIME_ARCHIVE   prebuilt runtime archive
#
# Exit codes: 0 fixed point reached; 1 mismatch or self-check failure;
#             2 missing prerequisite.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"

stage1="${TESS_STAGE1:-$here/build/tessc}"
tess_link="${TESS_LINK:-$root/compiler/target/debug/tess-link}"
archive="${TESS_RUNTIME_ARCHIVE:-$root/runtime/prebuilt/x86_64-unknown-linux-gnu/libtessrt.a}"
work="${TESS_STAGE2_WORK:-$here/build/stage2}"
entry="$here/src/90_main.tess"

if [[ ! -x "$stage1" ]]; then
    echo "stage1 compiler missing: $stage1 (run compiler-tess/build.sh first)" >&2
    exit 2
fi
if [[ ! -x "$tess_link" ]]; then
    echo "tess-link missing: $tess_link (run cargo build in compiler/ first)" >&2
    exit 2
fi
if [[ ! -f "$archive" ]]; then
    echo "runtime archive missing: $archive (run tessrc build-runtime first)" >&2
    exit 2
fi

# v0.5 M23D fifth slice: never drain the machine. Keep 20% of physical memory
# for the system and cap this shell (and every build it spawns) at the rest.
if [[ -r /proc/meminfo ]]; then
    mem_total_kb="$(awk '/^MemTotal:/{print $2}' /proc/meminfo)"
    mem_avail_kb="$(awk '/^MemAvailable:/{print $2}' /proc/meminfo)"
    reserve_kb=$((mem_total_kb / 5))
    budget_kb=$((mem_avail_kb - reserve_kb))
    need_kb=$((4 * 1024 * 1024))
    if (( budget_kb < need_kb )); then
        echo "skipped: usable memory $((budget_kb / 1024)) MiB after the 20% reserve is below the 4 GiB fixed-point budget" >&2
        exit 2
    fi
    ulimit -v "$budget_kb" 2>/dev/null || true
fi

mkdir -p "$work"
stage2="$work/tess-stage2"
stage3="$work/tess-stage3"

build_stage() {
    local compiler="$1"
    local out="$2"
    local start end
    start="$(date +%s)"
    # Empty PATH proves the self-developed object writer and tess-link are the
    # only build tools involved (no as/cc/ld).
    if ! PATH="" TESS_LINK="$tess_link" TESS_RUNTIME_ARCHIVE="$archive" \
        "$compiler" build -o "$out" "$entry"; then
        echo "stage build failed: $compiler -> $out" >&2
        exit 1
    fi
    end="$(date +%s)"
    echo "built $out in $((end - start))s"
}

check_version() {
    local label="$1"
    local compiler="$2"
    local version
    if ! version="$(PATH="" "$compiler" --version)"; then
        echo "$label --version failed" >&2
        exit 1
    fi
    printf '%s\n' "$version"
}

check_diag() {
    local label="$1"
    local compiler="$2"
    local out="$work/$label.diag"
    if ! PATH="" "$compiler" --diag-digest "$entry" >"$out" 2>&1; then
        echo "$label --diag-digest failed" >&2
        cat "$out" >&2
        exit 1
    fi
    if [[ -s "$out" ]]; then
        echo "$label --diag-digest reported diagnostics:" >&2
        cat "$out" >&2
        exit 1
    fi
}

echo "stage1: $stage1"
build_stage "$stage1" "$stage2"
if ! cmp "$stage1" "$stage2"; then
    echo "stage1 and stage2 differ" >&2
    exit 1
fi

build_stage "$stage2" "$stage3"
if ! cmp "$stage2" "$stage3"; then
    echo "stage2 and stage3 differ" >&2
    exit 1
fi

v1="$(check_version stage1 "$stage1")"
v2="$(check_version stage2 "$stage2")"
v3="$(check_version stage3 "$stage3")"
if [[ "$v1" != "$v2" || "$v2" != "$v3" ]]; then
    echo "version mismatch:" >&2
    printf 'stage1: %s\nstage2: %s\nstage3: %s\n' "$v1" "$v2" "$v3" >&2
    exit 1
fi
check_diag stage2 "$stage2"
check_diag stage3 "$stage3"

if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$stage1" "$stage2" "$stage3"
fi

echo "fixed point ok: stage1 == stage2 == stage3 ($v1)"

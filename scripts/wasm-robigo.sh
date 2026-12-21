#!/usr/bin/env bash
# Wrapper that runs a wasm32-wasip1 `robigo.wasm` (or precompiled `.cwasm`)
# binary under Wasmtime with the preopened directories and environment variables
# that conformance (`crates/robigo-cli/tests/conformance.rs`) and corpora
# (`scripts/corpus.py`) expect.
#
# Environment:
#   ROBIGO_WASM_BIN      path to robigo.wasm or precompiled robigo.cwasm
#                        (default: <cargo target>/wasm32-wasip1/quick/robigo.wasm)
#   ROBIGO_WASMTIME      path to wasmtime binary
#                        (default: .robigo/wasmtime/wasmtime if executable, else `wasmtime`)
#   ROBIGO_RT_CHECKOUT   host directory containing `.robigo/rt-home-db`
#                        (default: repository root)
set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
repo_root=$(cd "$script_dir/.." && pwd)

wasmtime_bin=${ROBIGO_WASMTIME:-}
if [[ -z "$wasmtime_bin" ]]; then
    if [[ -x "$repo_root/.robigo/wasmtime/wasmtime" ]]; then
        wasmtime_bin="$repo_root/.robigo/wasmtime/wasmtime"
    elif [[ -x "$HOME/.local/bin/wasmtime" ]]; then
        wasmtime_bin="$HOME/.local/bin/wasmtime"
    else
        wasmtime_bin="wasmtime"
    fi
fi

wasm_bin=${ROBIGO_WASM_BIN:-}
if [[ -z "$wasm_bin" ]]; then
    target_dir=$(cargo metadata --format-version 1 --no-deps --manifest-path "$repo_root/Cargo.toml" \
        | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
    wasm_bin="$target_dir/wasm32-wasip1/quick/robigo.wasm"
fi

if [[ ! -f "$wasm_bin" ]]; then
    echo "wasm-robigo.sh: missing wasm binary at $wasm_bin" >&2
    exit 2
fi

r_checkout=${ROBIGO_RT_CHECKOUT:-$repo_root}
if [[ ! -d "$r_checkout/.robigo/rt-home-db" ]]; then
    echo "wasm-robigo.sh: missing .robigo/rt-home-db under $r_checkout" >&2
    exit 2
fi

wt_args=(run)
if [[ "$wasm_bin" == *.cwasm ]]; then
    wt_args+=(--allow-precompiled)
fi
# Match the 8 MiB wasm linear shadow stack (`-zstack-size=8388608`) with 32 MiB
# host stack headroom (in quick profile, deep R/lapply recursion consumes ~15-17 MiB
# of Wasmtime host stack before the shadow stack hits `R_CheckStack`'s ~7.6 MiB limit)
# so `R_CheckStack` always raises `CStackOverflowError` before Wasmtime traps.
wt_args+=(-W max-wasm-stack=33554432)

declare -A seen_dirs=()
add_dir() {
    local host="$1"
    local guest="${2:-$1}"
    [[ -d "$host" ]] || return 0
    local key="${host}::${guest}"
    if [[ -z "${seen_dirs[$key]+x}" ]]; then
        seen_dirs["$key"]=1
        wt_args+=(--dir="${host}::${guest}")
    fi
}

# Mount the checkout holding `.robigo/rt-home-db` at a single top-level guest
# path so WASI `normalizePath` (`std::fs::canonicalize`) never trips on an
# un-preopened ancestor component.
add_dir "$r_checkout" "/r-home"
add_dir "$PWD" "."
add_dir "$PWD" "$PWD"
add_dir "/tmp" "/tmp"
[[ -n "${TMPDIR:-}" ]] && add_dir "$TMPDIR" "$TMPDIR"
[[ -n "${HOME:-}" ]] && add_dir "$HOME" "$HOME"
[[ -n "${TZDIR:-}" ]] && add_dir "$TZDIR" "$TZDIR"
[[ -n "${RT_CAPI_LIBS:-}" ]] && add_dir "$RT_CAPI_LIBS" "$RT_CAPI_LIBS"

# Preopen any existing directory (or parent of an existing file) named by an
# absolute path argument (e.g. scripts passed by conformance / corpus runners).
for arg in "$@"; do
    if [[ "$arg" == /* ]]; then
        if [[ -d "$arg" ]]; then
            add_dir "$arg" "$arg"
        else
            parent=$(dirname "$arg")
            if [[ -d "$parent" ]]; then
                add_dir "$parent" "$parent"
            fi
        fi
    fi
done

wt_args+=(--env "ROBIGO_RT_CHECKOUT=/r-home")
wt_args+=(--env "TMPDIR=${TMPDIR:-/tmp}")

# Forward standard R, locale, timezone, and test-harness environment variables
# when present in the caller's environment.
for var in \
    HOME LANGUAGE LC_ALL LANG LC_CTYPE LC_COLLATE LC_TIME LC_NUMERIC LC_MESSAGES \
    TZ TZDIR \
    R_DEFAULT_PACKAGES R_SCRIPT_DEFAULT_PACKAGES R_PROFILE R_PROFILE_USER \
    R_ENVIRON R_ENVIRON_USER R_LIBS R_LIBS_USER R_LIBS_SITE R_HISTFILE R_HISTSIZE \
    R_KEEP_PKG_SOURCE R_DEFAULT_SAVE_VERSION R_DEFAULT_SERIALIZE_VERSION \
    R_TRANSLATIONS R_BATCH R_TESTS R_VSIZE R_MAX_VSIZE \
    R_ENABLE_JIT R_JIT_STRATEGY R_DISABLE_BYTECODE R_COMPILE_PKGS _R_COMPILE_PKGS_ \
    R_GCTORTURE \
    ROBIGO_JIT ROBIGO_NUMERIC ROBIGO_NUMERIC_OPTION ROBIGO_GCTORTURE \
    ROBIGO_GC_MOVE ROBIGO_NO_INPLACE ROBIGO_MATERIALIZE ROBIGO_RETRY_TORTURE \
    RT_CAPI_LIBS
do
    if [[ -n "${!var+x}" ]]; then
        wt_args+=(--env "${var}=${!var}")
    fi
done

exec "$wasmtime_bin" "${wt_args[@]}" "$wasm_bin" "$@"

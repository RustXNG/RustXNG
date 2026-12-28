#!/usr/bin/env bash
# Host-CPU release build of rxng with two-stage LLVM PGO. The binaries only run
# on CPUs with the same features as the build machine.
set -euo pipefail
export LC_ALL=C

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
RXNG_MANIFEST="$ROOT/crates/rxng/Cargo.toml"
NATIVE_CFLAGS="-O3 -march=native -mtune=native"
COLD_RUNS=200

usage() {
    cat <<'EOF'
usage: tools/build_native_max.sh [--with-rustxng] [--bench]

  --with-rustxng  also build rustxng (startup-path training only)
  --bench         then compile and run bench/hw_limit_bench.c (x86_64 Linux)

env: CC (default cc), LLVM_PROFDATA, RXNG_CATALOG_PATH (extra training input)
EOF
}

die() {
    echo "error: $*" >&2
    exit 1
}

with_rustxng=0
run_bench=0
for arg in "$@"; do
    case $arg in
        --with-rustxng) with_rustxng=1 ;;
        --bench) run_bench=1 ;;
        -h | --help) usage; exit 0 ;;
        *) usage >&2; die "unknown argument: $arg" ;;
    esac
done

HOST=$(rustc -vV | sed -n 's/^host: //p')
[[ -n $HOST ]] || die "cannot read the host triple from rustc"
REAL_CC=${CC:-cc}

llvm_major() {
    "$1" --version 2>/dev/null | sed -n 's/.*LLVM version \([0-9]*\).*/\1/p' | head -n1
}

# Prefers the llvm-tools component, which always matches rustc's profile format.
find_profdata() {
    local want candidate have
    want=$(rustc -vV | sed -n 's/^LLVM version: \([0-9]*\).*/\1/p')
    for candidate in "${LLVM_PROFDATA:-}" \
        "$(rustc --print sysroot)/lib/rustlib/$HOST/bin/llvm-profdata" \
        "llvm-profdata-$want" llvm-profdata; do
        [[ -n $candidate ]] && command -v "$candidate" >/dev/null 2>&1 || continue
        have=$(llvm_major "$candidate")
        if [[ -n $have ]] && ((have >= want)); then
            echo "$candidate"
            return 0
        fi
    done
    die "no llvm-profdata for LLVM $want (try: rustup component add llvm-tools)"
}

PROFDATA=$(find_profdata)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/rxng-pgo.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/home" "$WORK/tmp"

# build.rs ignores CFLAGS, so the compiler wrapper appends them.
cat >"$WORK/cc-native" <<'EOF'
#!/bin/sh
exec "$RXNG_REAL_CC" "$@" $CFLAGS
EOF
# Equal -C metadata gives the unit-test build the same symbol names as the
# binary, so test counts apply wherever the control-flow hash also matches.
cat >"$WORK/rustc-pin" <<'EOF'
#!/usr/bin/env bash
rustc=$1
shift
crate='' prev=''
for a in "$@"; do
    [[ $prev == --crate-name ]] && crate=$a
    prev=$a
done
args=()
for a in "$@"; do
    [[ $crate == rxng && $a == metadata=* ]] && a=metadata=rxngpgo
    args+=("$a")
done
exec "$rustc" "${args[@]}"
EOF
chmod +x "$WORK/cc-native" "$WORK/rustc-pin"

# native_cargo <rustc-wrapper|""> <target-dir> <cargo args...>; flags in FLAGS.
native_cargo() {
    local wrapper=$1 target=$2 encoded
    shift 2
    # Unit-separator encoding survives spaces in paths, unlike RUSTFLAGS.
    encoded=$(IFS=$'\x1f'; echo "${FLAGS[*]}")
    env CC="$WORK/cc-native" RXNG_REAL_CC="$REAL_CC" CFLAGS="$NATIVE_CFLAGS" \
        RUSTC_WRAPPER="$wrapper" CARGO_ENCODED_RUSTFLAGS="$encoded" CARGO_TARGET_DIR="$target" \
        cargo "$@" --release --target "$HOST"
}

# Training runs with a scratch HOME and, where the kernel allows, no network.
ISOLATE=()
if unshare -rn true 2>/dev/null; then
    ISOLATE=(unshare -rn)
else
    echo "note: unshare unavailable; training relies on offline-only commands" >&2
fi

CATALOG=${RXNG_CATALOG_PATH:-}
[[ -n $CATALOG ]] || CATALOG=${HOME:-}/.cache/rxng/doc-catalog.rxng
if [[ -f $CATALOG ]]; then
    CATALOG=$(cd "$(dirname "$CATALOG")" && pwd)/$(basename "$CATALOG")
else
    CATALOG=''
fi

isolated() {
    env -i PATH="$PATH" HOME="$WORK/home" TMPDIR="$WORK/tmp" \
        LLVM_PROFILE_FILE="$PROF_DIR/train-%m-%p.profraw" \
        ${CATALOG:+RXNG_CATALOG_PATH="$CATALOG"} "${ISOLATE[@]}" "$@"
}

# Exit status 1 means "no results" and is not a training failure.
train() {
    local rc=0
    isolated "$@" >"$WORK/train.log" 2>&1 || rc=$?
    if ((rc > 1)); then
        tail -n 20 "$WORK/train.log" >&2
        die "training command failed with status $rc: ${*##*/}"
    fi
}

QUERIES=(
    "rust async tokio select" "python asyncio gather timeout" "nginx try_files"
    "systemd timer oncalendar" "git rebase interactive squash" "docker compose healthcheck"
    "postgres explain analyze" "kubernetes liveness probe" "std::pin::Pin Unpin"
    "linux mmap MAP_POPULATE flag" "Rust の所有権と借用" "Python 仮想環境の作り方"
    "nginx リバースプロキシ 設定" "確定申告 医療費控除" "東京 天気 明日"
    "sqrt(2) * 3^4 + 17" "integral of x^2 dx" "10 km to miles"
    "128 GiB in bytes" "javascript fetch AbortController"
)

train_rxng() {
    local bin=$1 q fmt state="$WORK/home/state"
    train "$bin" --help
    train "$bin" --version
    for q in "${QUERIES[@]}"; do
        for fmt in json jsonl urls text; do
            train "$bin" search "$q" --engines doc_catalog --format "$fmt" --state-dir "$state"
        done
        train "$bin" search "$q" --engines doc_catalog --explain --no-cache -n 20 \
            --max-chars 600 --state-dir "$state"
    done
    {
        echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}'
        echo '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
        echo '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"rxng_list_engines","arguments":{}}}'
        local id=4
        for q in "${QUERIES[@]}"; do
            printf '{"jsonrpc":"2.0","id":%d,"method":"tools/call","params":{"name":"rxng_search","arguments":{"query":"%s","engines":["doc_catalog"]}}}\n' "$id" "$q"
            id=$((id + 1))
        done
    } >"$WORK/mcp.jsonl"
    train "$bin" mcp --state-dir "$state" <"$WORK/mcp.jsonl"
}

train_rustxng() {
    local bin=$1
    train "$bin" --help
    train "$bin" --version
    train "$bin" --check-config
    {
        echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"pgo","version":"0"}}}'
        echo '{"jsonrpc":"2.0","method":"notifications/initialized"}'
        echo '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
    } >"$WORK/mcp-rustxng.jsonl"
    train "$bin" mcp <"$WORK/mcp-rustxng.jsonl"
}

# pgo_build <name> <manifest> <output>
pgo_build() {
    local name=$1 manifest=$2 out=$3 wrapper='' tests mismatches
    PROF_DIR="$WORK/prof-$name"
    mkdir -p "$PROF_DIR" "$(dirname "$out")"
    [[ $name == rxng ]] && wrapper="$WORK/rustc-pin"

    echo "==> $name: stage 1 (instrumented build)"
    FLAGS=(-Ctarget-cpu=native "-Cprofile-generate=$PROF_DIR")
    native_cargo "$wrapper" "$WORK/gen-$name" build --manifest-path "$manifest" --bin "$name"

    echo "==> $name: offline training"
    "train_$name" "$WORK/gen-$name/$HOST/release/$name"
    if [[ $name == rxng ]]; then
        tests=$(native_cargo "$wrapper" "$WORK/gen-$name" test --no-run --manifest-path "$manifest" \
            --bin "$name" --message-format=json-render-diagnostics |
            sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -n1)
        [[ -x $tests ]] || die "unit-test binary not found"
        (cd "$(dirname "$manifest")" && CATALOG='' isolated "$tests" -q) >"$WORK/train.log" 2>&1 || {
            tail -n 40 "$WORK/train.log" >&2
            die "unit tests failed during training"
        }
    fi
    "$PROFDATA" merge -o "$PROF_DIR/merged.profdata" "$PROF_DIR"/*.profraw

    echo "==> $name: stage 2 (profile-guided build)"
    # pgso=false keeps paths the offline training cannot reach optimized for speed.
    FLAGS=(-Ctarget-cpu=native "-Cprofile-use=$PROF_DIR/merged.profdata"
        -Cllvm-args=-pgo-warn-missing-function=false -Cllvm-args=-pgso=false)
    native_cargo "$wrapper" "$WORK/use-$name" build --manifest-path "$manifest" --bin "$name" \
        2>&1 | tee "$WORK/use.log"
    mismatches=$(grep -c 'hash mismatch' "$WORK/use.log" || true)
    echo "    profile hash mismatches: $mismatches"
    install -m 755 "$WORK/use-$name/$HOST/release/$name" "$out.tmp"
    mv -f "$out.tmp" "$out"
}

# portable_build <name> <manifest>: same sources, no native or PGO flags.
portable_build() {
    echo "==> $1: portable release (comparison baseline)"
    env -u CC -u CFLAGS -u RUSTFLAGS CARGO_ENCODED_RUSTFLAGS= CARGO_TARGET_DIR="$WORK/portable-$1" \
        cargo build --release --target "$HOST" --manifest-path "$2" --bin "$1"
}

now_us() {
    local t=$EPOCHREALTIME
    echo "${t/./}"
}

median() {
    sort -n "$1" | awk '{v[NR]=$1} END {print (v[int((NR+1)/2)] + v[int(NR/2)+1]) / 2}'
}

# compare <label> <portable> <pgo> <args...>: alternates order to cancel drift.
compare() {
    local label=$1 portable=$2 pgo=$3 i side bin t0 t1
    shift 3
    : >"$WORK/t-portable"
    : >"$WORK/t-pgo"
    for ((i = 0; i < COLD_RUNS; i++)); do
        local order=(portable pgo)
        ((i % 2)) && order=(pgo portable)
        for side in "${order[@]}"; do
            [[ $side == pgo ]] && bin=$pgo || bin=$portable
            t0=$(now_us)
            HOME="$WORK/home" RXNG_CATALOG_PATH="$CATALOG" "$bin" "$@" >/dev/null 2>&1 || true
            t1=$(now_us)
            echo $((t1 - t0)) >>"$WORK/t-$side"
        done
    done
    printf '    %-24s portable %7s us   native+PGO %7s us  (median of %d, incl. spawn)\n' \
        "$label" "$(median "$WORK/t-portable")" "$(median "$WORK/t-pgo")" "$COLD_RUNS"
}

report() {
    local name=$1 pgo=$2 portable="$WORK/portable-$1/$HOST/release/$1"
    echo "==> $name results"
    printf '    %-24s portable %9d B  native+PGO %9d B\n' "binary size" \
        "$(wc -c <"$portable")" "$(wc -c <"$pgo")"
    compare "--help cold start" "$portable" "$pgo" --help
    if [[ $name == rxng ]]; then
        compare "doc_catalog search" "$portable" "$pgo" search "nginx try_files" \
            --engines doc_catalog --no-cache --state-dir "$WORK/home/state"
    fi
    echo "    output: ${pgo#"$ROOT"/}"
}

RXNG_OUT="$ROOT/crates/rxng/target/release-pgo/rxng"
echo "host: $HOST   profdata: ${PROFDATA##*/} (LLVM $(llvm_major "$PROFDATA"))"
echo "training catalog: ${CATALOG:-none (built-in catalog only)}"
pgo_build rxng "$RXNG_MANIFEST" "$RXNG_OUT"
portable_build rxng "$RXNG_MANIFEST"
if ((with_rustxng)); then
    RUSTXNG_OUT="$ROOT/target/release-pgo/rustxng"
    pgo_build rustxng "$ROOT/Cargo.toml" "$RUSTXNG_OUT"
    portable_build rustxng "$ROOT/Cargo.toml"
fi

report rxng "$RXNG_OUT"
if ((with_rustxng)); then
    report rustxng "$RUSTXNG_OUT"
fi

if ((run_bench)); then
    [[ $HOST == x86_64-*linux* ]] || die "--bench needs x86_64 Linux"
    echo "==> hardware-limit benchmark"
    # shellcheck disable=SC2086 # NATIVE_CFLAGS is a flag list.
    "$REAL_CC" $NATIVE_CFLAGS -std=c11 -Wall -Wextra -Werror -I"$ROOT/native/c" \
        -Wl,--wrap=c_cpu_has_avx2_fma,--wrap=c_cpu_has_sse42_popcnt,--wrap=c_cpu_has_shani \
        "$ROOT/bench/hw_limit_bench.c" "$ROOT"/native/c/{kernels,text_url,sha256_pow}.c \
        "$ROOT"/native/asm/{kernels_avx2_fma,text_simd,sha256_pow}.S \
        -lpthread -o "$WORK/hw_limit_bench"
    "$WORK/hw_limit_bench"
fi

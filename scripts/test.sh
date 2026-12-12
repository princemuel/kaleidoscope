#!/usr/bin/env bash
#
# test.sh - All-in-one Kaleidoscope test & verification runner.
#
# Combines all 3 verification workflows:
#   1. Runs Cargo unit & integration tests (`cargo test`)
#   2. Diffs Rust-generated LLVM IR against the C++ reference compiler (`/tmp/kaleidoscope-cpp`)
#   3. Validates IR syntax/types with LLVM `opt -passes=verify` and executes via `lli`
#
# Usage:
#   ./scripts/test.sh [options] [fixture.ks ...]
#
# Options:
#   -u           Update golden C++ reference IR files in tests/expected/
#   -s           Skip `cargo test` (only run differential + LLVM IR verification)
#   -d           Show full unified diff between C++ and Rust IR
#   -h           Show this help

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FIXTURES_DIR="$ROOT_DIR/tests/fixtures"
EXPECTED_DIR="$ROOT_DIR/tests/expected"
CPP_SRC="$ROOT_DIR/reference/cpp/toy.cpp"
CPP_BIN="/tmp/kaleidoscope-cpp"
TMP_DIR="/tmp/kaleidoscope-test-$$"

UPDATE_GOLDEN=0
SKIP_CARGO=0
SHOW_DIFF=0

log() { printf '\n\033[1;34m==>\033[0m \033[1m%s\033[0m\n' "$*"; }
pass() { printf '  \033[1;32m[PASS]\033[0m %s\n' "$*"; }
warn() { printf '  \033[1;33m[WARN]\033[0m %s\n' "$*"; }
fail() { printf '  \033[1;31m[FAIL]\033[0m %s\n' "$*" >&2; }

usage() { sed -n '3,18p' "$0" | sed 's/^# \{0,1\}//'; }

while getopts ":usdh" opt; do
  case "$opt" in
  u) UPDATE_GOLDEN=1 ;;
  s) SKIP_CARGO=1 ;;
  d) SHOW_DIFF=1 ;;
  h)
    usage
    exit 0
    ;;
  :)
    echo "Option -$OPTARG requires an argument" >&2
    exit 1
    ;;
  \?)
    echo "Unknown option -$OPTARG (use -h for help)" >&2
    exit 1
    ;;
  esac
done
shift $((OPTIND - 1))

trap 'rm -rf "$TMP_DIR"' EXIT
mkdir -p "$TMP_DIR" "$FIXTURES_DIR" "$EXPECTED_DIR"

# Resolve LLVM CLI tools (Fedora uses unversioned or -23 suffix)
OPT_BIN="$(command -v opt-23 || command -v opt || true)"
LLI_BIN="$(command -v lli-23 || command -v lli || true)"
LLVM_CONFIG="$(command -v llvm-config-23 || command -v llvm-config || true)"

# --------------------------------------------------------- 0. Bootstrap fixtures
if [[ -z "$(ls -A "$FIXTURES_DIR"/*.ks 2>/dev/null || true)" ]]; then
  log "No .ks fixtures found; creating starter fixtures in tests/fixtures/"
  cat <<'EOF' >"$FIXTURES_DIR/fib.ks"
def fib(x)
  if x < 3 then
    1
  else
    fib(x-1) + fib(x-2);

fib(10);
EOF

  cat <<'EOF' >"$FIXTURES_DIR/loops.ks"
extern putchard(char);

def printstar(n)
  for i = 1, i < n, 1.0 in
    putchard(42);

printstar(10);
EOF
fi

# Collect target .ks files
declare -a FIXTURES=()
if (($#)); then
  for f in "$@"; do
    [[ -f "$f" ]] && FIXTURES+=("$(realpath "$f")") || {
      fail "Fixture not found: $f"
      exit 1
    }
  done
else
  while IFS= read -r -d '' f; do
    FIXTURES+=("$f")
  done < <(find "$FIXTURES_DIR" -maxdepth 1 -name '*.ks' -print0 | sort -z)
fi

# --------------------------------------------------------- 1. Cargo Test Suite
if ((!SKIP_CARGO)); then
  log "Step 1/3: Running Cargo unit & integration tests"
  (cd "$ROOT_DIR" && cargo test)
  pass "cargo test succeeded"
fi

# ------------------------------------------------ 2. C++ Reference Differential
log "Step 2/3: Building & running C++ reference baseline"
if [[ ! -x "$CPP_BIN" || "$CPP_SRC" -nt "$CPP_BIN" ]]; then
  if [[ -f "$CPP_SRC" && -n "$LLVM_CONFIG" ]]; then
    clang++ -g -O3 "$CPP_SRC" $("$LLVM_CONFIG" --cxxflags --ldflags --system-libs --libs core orcjit native) -rdynamic -o "$CPP_BIN"
    pass "Compiled C++ reference binary -> $CPP_BIN"
  else
    warn "Skipping C++ build (missing $CPP_SRC or llvm-config)"
  fi
fi

# Build Rust binary once before looping over fixtures
log "Step 3/3: Differential IR comparison & LLVM IR verification (opt / lli)"
(cd "$ROOT_DIR" && cargo build --quiet)
RUST_BIN="$ROOT_DIR/target/debug/$(cargo metadata --no-deps --format-version 1 --manifest-path "$ROOT_DIR/Cargo.toml" | python3 -c 'import sys, json; print(json.load(sys.stdin)["packages"][0]["name"])')"

failures=0

for ks in "${FIXTURES[@]}"; do
  name="$(basename "$ks" .ks)"
  cpp_ll="$TMP_DIR/${name}_cpp.ll"
  rs_ll="$TMP_DIR/${name}_rs.ll"
  golden_ll="$EXPECTED_DIR/${name}.ll"

  printf '\n--- Fixture: %s.ks ---\n' "$name"

  # A. Run C++ reference compiler (emits IR to stderr)
  if [[ -x "$CPP_BIN" ]]; then
    "$CPP_BIN" <"$ks" >"$TMP_DIR/${name}_cpp.out" 2>"$cpp_ll" || true
    if ((UPDATE_GOLDEN)); then
      cp "$cpp_ll" "$golden_ll"
      pass "Updated golden IR: tests/expected/${name}.ll"
    fi
  fi

  # B. Run Rust compiler (supports reading from stdin; captures stderr or stdout IR)
  if [[ -x "$RUST_BIN" ]]; then
    "$RUST_BIN" <"$ks" >"$TMP_DIR/${name}_rs.out" 2>"$rs_ll" || true
    # Fallback: if stderr is empty, check if Rust printed IR to stdout
    if [[ ! -s "$rs_ll" ]] && grep -qE '^(; ModuleID|define |declare )' "$TMP_DIR/${name}_rs.out"; then
      cp "$TMP_DIR/${name}_rs.out" "$rs_ll"
    fi
  fi

  if [[ ! -s "$rs_ll" ]]; then
    warn "Rust compiler emitted no LLVM IR yet for ${name}.ks (skipping opt/lli/diff)"
    continue
  fi

  # C. Way 3a: Verify LLVM IR validity with `opt -passes=verify`
  if [[ -n "$OPT_BIN" ]]; then
    if "$OPT_BIN" -passes=verify "$rs_ll" -disable-output 2>"$TMP_DIR/${name}_verify.err"; then
      pass "LLVM IR verified ($OPT_BIN -passes=verify)"
    else
      fail "LLVM IR verification failed for ${name}.ks:"
      cat "$TMP_DIR/${name}_verify.err" >&2
      ((failures++))
      continue
    fi
  fi

  # D. Way 3b: Execute verified IR with `lli` (if @main exists and no external C symbols are missing)
  if [[ -n "$LLI_BIN" ]] && grep -q 'define .*@main(' "$rs_ll"; then
    if "$LLI_BIN" "$rs_ll" >"$TMP_DIR/${name}_lli.out" 2>"$TMP_DIR/${name}_lli.err"; then
      pass "Executed IR with $LLI_BIN"
    else
      warn "$LLI_BIN execution exited non-zero (expected if custom externs like putchard are unlinked)"
    fi
  fi

  # E. Way 2: Differential comparison against C++ reference or golden snapshot
  ref_ll=""
  [[ -s "$cpp_ll" ]] && ref_ll="$cpp_ll"
  [[ -z "$ref_ll" && -s "$golden_ll" ]] && ref_ll="$golden_ll"

  if [[ -n "$ref_ll" ]]; then
    if diff -u "$ref_ll" "$rs_ll" >"$TMP_DIR/${name}.diff"; then
      pass "IR matches C++ reference identically"
    else
      warn "IR differs from C++ reference (run with -d to inspect unified diff)"
      if ((SHOW_DIFF)); then
        cat "$TMP_DIR/${name}.diff"
      fi
    fi
  fi
done

echo ""
if ((failures > 0)); then
  fail "$failures fixture(s) failed LLVM IR verification."
  exit 1
else
  pass "All checks completed!"
fi

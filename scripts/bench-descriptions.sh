#!/usr/bin/env bash
# Measures KR-PERF-009: local session descriptions against the real weights.
#
# The division of labour is deliberate. This script knows how to fetch a file and how to pin a run
# to four processors; the product knows what a correct file is and what the budgets are. So the
# script downloads the selected profile's assets once and `kr-describe-bench` verifies every size
# and digest before anything is loaded. A file that does not match stops the run rather than
# producing a figure about weights nobody qualified.
#
# The benchmark runs the product's own description process (`kr-describe-inference`) the way the
# control daemon does, as a process of its own, and keeps the terminal workload in the benchmark's
# process. So the model is in the background class and the workload is not. Run this script outside
# the class: a process started under `taskpolicy -b` is in it, and so is everything it starts.
#
# Everything the run touches lives on local storage: the assets, the store the benchmark writes and
# both binaries. The workspace may be on a removable volume, and a measurement that waited on a
# volume is not a measurement of this product.
#
# Usage:
#   scripts/bench-descriptions.sh [log-file]
#
# Environment:
#   KR_DESCRIBE_PROFILE   the profile to measure (default: the catalogue's default)
#   KR_DESCRIBE_CACHE     where the assets live (default: this platform's cache directory)
#   KR_DESCRIBE_THREADS   how many processors to pin to (default: 4, section 22's own figure)
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

log="${1:-}"
if [ -n "$log" ]; then
  mkdir -p "$(dirname "$log")"
  exec > >(tee "$log") 2>&1
fi

# The default is named rather than implied, so the argument list is never empty: an empty array
# under `set -u` is an unbound variable on the bash macOS ships.
profile="${KR_DESCRIBE_PROFILE:-minicpm5-2b-q4-k-m}"
threads="${KR_DESCRIBE_THREADS:-4}"

# The cache is on local storage on every platform, and never inside the workspace.
if [ -n "${KR_DESCRIBE_CACHE:-}" ]; then
  cache="$KR_DESCRIBE_CACHE"
elif [ "$(uname -s)" = "Darwin" ]; then
  cache="$HOME/Library/Caches/kalareach-describe"
else
  cache="$HOME/.cache/kalareach-describe"
fi
case "$cache" in
  /Volumes/*)
    echo "refusing to cache model assets under $cache: the cache belongs on local storage" >&2
    exit 2
    ;;
esac
mkdir -p "$cache"

echo "=== host ==="
uname -a
if [ "$(uname -s)" = "Darwin" ]; then
  sysctl -n machdep.cpu.brand_string || true
  echo "logical processors: $(sysctl -n hw.logicalcpu)"
  echo "memory bytes: $(sysctl -n hw.memsize)"
  pmset -g ps | head -2 || true
else
  sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo | head -1 || true
  echo "logical processors: $(nproc)"
  echo "memory kB: $(sed -n 's/^MemTotal:[[:space:]]*//p' /proc/meminfo)"
fi
echo "load: $(uptime)"
echo "threads pinned to: $threads"

echo "=== build ==="
profile_args=(--profile "$profile")
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --release -p kr-describe-model \
  --bin kr-describe-bench --bin kr-describe-inference

# The built binaries are copied to local storage and run from there, with their working directory
# there too. A process started from a removable volume is a separate privacy identity on macOS, and
# the first path it opened would block on a dialog nobody is watching for.
run_dir="$cache/run"
mkdir -p "$run_dir"
binary="$run_dir/kr-describe-bench"
inference="$run_dir/kr-describe-inference"
cp "${CARGO_TARGET_DIR:-$root/target}/release/kr-describe-bench" "$binary"
cp "${CARGO_TARGET_DIR:-$root/target}/release/kr-describe-inference" "$inference"
chmod +x "$binary" "$inference"

echo "=== assets ==="
manifest="$run_dir/manifest.tsv"
# With KR_DESCRIBE_OFFLINE=1 a model file is only ever used as it stands: one that is missing, of the wrong size or
# of the wrong digest ends the run before anything is removed, fetched or moved, so a measured window never
# changes its own weights.
offline_refusal() {
  echo "$1: not held and verified, and this run is offline" >&2
  exit 2
}
"$binary" --manifest "${profile_args[@]}" > "$manifest"
while IFS=$'\t' read -r name url bytes digest; do
  [ -z "$name" ] && continue
  target="$cache/$name"
  if [ -f "$target" ] && [ "$(wc -c < "$target" | tr -d ' ')" = "$bytes" ]; then
    # The size matches, so the digest decides. A cached file that fails it is removed rather than
    # skipped for ever: a run that refused the same corrupt file every time would be a cache with
    # no way out of it.
    if shasum -a 256 "$target" 2>/dev/null | grep -qi "^$digest" ||
      sha256sum "$target" 2>/dev/null | grep -qi "^$digest"; then
      echo "$name: already held and verified ($bytes bytes)"
      continue
    fi
    [ "${KR_DESCRIBE_OFFLINE:-}" = 1 ] && offline_refusal "$name"
    echo "$name: cached copy does not match $digest, fetching again"
    rm -f "${target:?}"
  fi
  [ "${KR_DESCRIBE_OFFLINE:-}" = 1 ] && offline_refusal "$name"
  echo "$name: fetching $bytes bytes from $url"
  rm -f "${target:?}.partial"
  curl --fail --location --show-error --silent --retry 3 --output "$target.partial" "$url"
  mv "$target.partial" "$target"
done < "$manifest"
echo "recorded digests (verified by the product before it loads anything):"
cut -f1,4 "$manifest"

echo "=== KR-PERF-009 ==="
# Four processors, which is section 22's default, enforced by the operating system as well as by
# the profile. A run that used every core would measure a machine this product never promises.
# One command array, never an empty one: an empty array under `set -u` is an unbound variable on
# the bash macOS ships, whatever it is expanded beside.
run_command=("$binary" --run "${profile_args[@]}" --cache "$cache" --inference "$inference")
if command -v taskset >/dev/null 2>&1; then
  run_command=(taskset -c "0-$((threads - 1))" "${run_command[@]}")
  echo "pinned with: taskset -c 0-$((threads - 1))"
else
  echo "no taskset on this platform: the four-thread bound is the profile's own"
fi

cd "$run_dir"
set +e
"${run_command[@]}"
status=$?
set -e
cd "$root"

if [ "$status" -ne 0 ]; then
  echo "bench-descriptions: failed with status $status"
  exit "$status"
fi
echo "bench-descriptions: measured on $(uname -s) $(uname -m)"

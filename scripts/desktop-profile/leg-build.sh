#!/usr/bin/env bash
# Builds the programs of the leg from the checkout this script sits in and copies them to DP_BIN
# (an absolute path that does not exist yet). The daemon is the held testing build, which takes the
# detached supervisor and so loads no service-manager job; its command line client is the testing
# build too, which refuses a service-manager command that changes a job. No marker file and no
# stand-in program is made.
set -eu
DP_DIR=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$DP_DIR/../.." && pwd)
cd "$ROOT"
cargo build --locked -p kr-worker -p kr-hook -p kr-plugin-host
cargo build --locked -p kr-cli -p kr-controller --features testing --bins
mkdir "${DP_BIN:?}"
cp target/debug/kr-worker target/debug/kr-hook target/debug/kr-plugin-host target/debug/kr "$DP_BIN/"
cp target/debug/kr-controller-held "$DP_BIN/kr-controller"
ls -l "$DP_BIN"

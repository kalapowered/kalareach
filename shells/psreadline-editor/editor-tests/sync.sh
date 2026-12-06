#!/bin/bash
# Copy the cases, the fixture and the test project that stand beside this script into the build tree.
#   usage: bash sync.sh <build tree: the unpacked upstream tree, patched or red>
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
TREE=${1:?usage: bash sync.sh <build tree>}
mkdir -p "$TREE/kr-test"
cp "$HERE/Fixture.cs" "$HERE/ReaderTests.cs" "$HERE/KalaReach.Tests.csproj" "$HERE/nuget.config" "$TREE/kr-test/"

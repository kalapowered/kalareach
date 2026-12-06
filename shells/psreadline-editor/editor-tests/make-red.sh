#!/bin/bash
# Build the red tree (the upstream archive, the signature edits that the patch makes, and the reader's empty surface) and run the cases on it.
#   usage: bash make-red.sh <upstream archive> <work folder> [dotnet test arguments]
# The tree is made once, in <work folder>/red; a later call with the same work folder reuses it and copies the cases and the stub again.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
ARCHIVE=${1:?usage: bash make-red.sh <upstream archive> <work folder> [dotnet test arguments]}
WORKARG=${2:?work folder}
shift 2
. "$HERE/env.sh" "$WORKARG"
TREE=$KR_WORK/red
if [ ! -d "$TREE" ]; then
    kr_unpack "$ARCHIVE" "$TREE"
    python3 -I "$HERE/red-edits.py" "$TREE"
fi
cp "$HERE/KalaReachReader.stub.cs" "$TREE/PSReadLine/KalaReachReader.cs"
bash "$HERE/sync.sh" "$TREE"
cd "$TREE/kr-test" && dotnet test "$@" 2>&1

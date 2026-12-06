#!/bin/bash
# Build the patched tree (the upstream archive plus the reader patch) and run the cases on it.
#   usage: bash make-green.sh <upstream archive> <reader patch> <work folder> [dotnet test arguments]
# The tree is made once, in <work folder>/green; a later call with the same work folder reuses it and copies the cases again.
# Use a new work folder for a patch that changed.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
ARCHIVE=${1:?usage: bash make-green.sh <upstream archive> <reader patch> <work folder> [dotnet test arguments]}
PATCH=${2:?patch}
WORKARG=${3:?work folder}
shift 3
. "$HERE/env.sh" "$WORKARG"
PATCH=$(cd "$(dirname "$PATCH")" && pwd)/$(basename "$PATCH")
TREE=$KR_WORK/green
if [ ! -d "$TREE" ]; then
    kr_unpack "$ARCHIVE" "$TREE"
    # outside any repository: the tree's parent is a ceiling for the search of a repository
    (cd "$TREE" && GIT_CEILING_DIRECTORIES=$KR_WORK git apply --check -p1 "$PATCH" && GIT_CEILING_DIRECTORIES=$KR_WORK git apply -p1 "$PATCH")
fi
bash "$HERE/sync.sh" "$TREE"
cd "$TREE/kr-test" && dotnet test "$@" 2>&1

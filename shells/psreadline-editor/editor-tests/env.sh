# Environment for building and running the reader cases. Every state folder lives under the work folder that the caller names.
#   usage: source it from a shell, `. <path>/env.sh <work folder>`; `bash env.sh` would set nothing in the calling shell
# Sets KR_WORK (the absolute work folder), the private dotnet home, the package cache (NUGET_PACKAGES, kept when already set) and TMPDIR,
# and defines kr_unpack <archive> <new folder>: unpack the upstream archive (one top folder) into a folder that does not exist yet.
KR_WORK=${1:?usage: source this file, as in: . path/to/env.sh <work folder>}
mkdir -p "$KR_WORK" || return 1
KR_WORK=$(cd "$KR_WORK" && pwd)
export KR_WORK
export DOTNET_CLI_HOME=$KR_WORK/home
export NUGET_PACKAGES=${NUGET_PACKAGES:-$KR_WORK/nuget}
export DOTNET_NOLOGO=1 DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1
export DOTNET_gcServer=0
export TMPDIR=$KR_WORK/tmp
mkdir -p "$TMPDIR"

kr_unpack() {
    if [ -e "$2" ]; then
        echo "$2 exists" >&2
        return 1
    fi
    mkdir -p "$2" && tar xzf "$1" -C "$2" --strip-components=1
}

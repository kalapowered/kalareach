# shellcheck shell=bash disable=SC2034
# The one file that names a program. Every other script of this folder runs a program through one of
# these variables, and a scan fails on a script that holds an absolute tool path or a bare name of a
# substituted program.
#
# Two groups:
#   TARGETS     programs the leg acts on or reads. A check sets DP_STUBS to a folder that holds a
#               recording stub of each, and every variable then resolves inside that folder.
#   TRUSTED     the interpreters that run the folder's own helpers, and plain system tools. They are
#               never substituted: the check needs the real Python to run bounded.py.

DP_TARGETS="KR DAEMON PS KILL PEEKABOO PLAYWRIGHT_NODE SCREENCAPTURE PLUTIL LSOF"

if [ -n "${DP_STUBS:-}" ]; then
    KR=$DP_STUBS/kr
    DAEMON=$DP_STUBS/daemon
    PS=$DP_STUBS/ps
    KILL=$DP_STUBS/kill
    PEEKABOO=$DP_STUBS/peekaboo
    PLAYWRIGHT_NODE=$DP_STUBS/playwright_node
    SCREENCAPTURE=$DP_STUBS/screencapture
    PLUTIL=$DP_STUBS/plutil
    LSOF=$DP_STUBS/lsof
else
    KR=${DP_BIN:-}/kr
    DAEMON=${DP_BIN:-}/kr-controller
    PS=/bin/ps
    KILL=/bin/kill
    PEEKABOO=${DP_PEEKABOO:-}
    PLAYWRIGHT_NODE=${DP_NODE:-}
    SCREENCAPTURE=/usr/sbin/screencapture
    PLUTIL=/usr/bin/plutil
    LSOF=/usr/sbin/lsof
fi

WORKER=${DP_BIN:-}/kr-worker
PY=/usr/bin/python3
BASH_BIN=/bin/bash
GIT=/usr/bin/git
ENV=/usr/bin/env
CURL=/usr/bin/curl
SHASUM=/usr/bin/shasum
TAR=/usr/bin/tar

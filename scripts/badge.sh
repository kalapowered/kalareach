#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Fails unless the newest finished run of `check` and of `iphone` on main both passed. Needs
# $GH_TOKEN and $GITHUB_REPOSITORY.
set -euo pipefail
repo=${GITHUB_REPOSITORY:?}

red=0
for workflow in check iphone; do
    # From the newest. A cancelled run says nothing, and neither does one that GitHub dropped
    # before any step of it ran. Only runs of pushes and by hand are main's own: a pull request
    # brings its own workflow file, and its branch may be called main too.
    runs=$(gh api "repos/$repo/actions/workflows/$workflow.yml/runs?branch=main&status=completed&per_page=100" \
        --jq '[.workflow_runs[]
               | select((.event == "push" or .event == "workflow_dispatch") and .conclusion != "cancelled")]
              | sort_by(.updated_at) | reverse | .[] | "\(.id) \(.conclusion)"')
    ended="not yet run"
    while read -r id conclusion; do
        [ -n "$id" ] || break
        if [ "$conclusion" != success ]; then
            ran=$(gh api "repos/$repo/actions/runs/$id/jobs?per_page=50" --jq '[.jobs[].steps | length] | add')
            [ "$ran" != 0 ] || continue
        fi
        ended=$conclusion
        break
    done <<<"$runs"
    echo "The newest finished run of $workflow on main: $ended"
    [ "$ended" = success ] || red=1
done
exit $red

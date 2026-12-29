#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Starts the iPhone job again when GitHub dropped it for want of a Mac: for the newest commit of
# main only, and only while no check of main waits or runs, because this one would push a newer
# one out of the queue. Needs $GH_TOKEN and $GITHUB_REPOSITORY.
set -euo pipefail
repo=${GITHUB_REPOSITORY:?}

runs=$(gh api "repos/$repo/actions/workflows/check.yml/runs?branch=main&per_page=30")
[ "$(jq '[.workflow_runs[] | select(.status != "completed")] | length' <<<"$runs")" = 0 ] || exit 0
head=$(gh api "repos/$repo/commits/main" --jq .sha)
run=$(jq -r --arg head "$head" 'first(.workflow_runs[] | select(.head_sha == $head) | .id)' <<<"$runs")
[ -n "$run" ] || exit 0

job=$(gh api "repos/$repo/actions/runs/$run/jobs?per_page=50" \
    --jq '.jobs[] | select(.name == "iphone" and .conclusion == "cancelled") | .id')
[ -n "$job" ] || exit 0
# A person can cancel a job too. Only what GitHub dropped starts again.
notes=$(gh api "repos/$repo/check-runs/$job/annotations" --jq '.[].message')
grep -q "not acquired by Runner" <<<"$notes" || exit 0

echo "GitHub had no Mac for the iPhone job of ${head:0:10}. Starting it again."
gh api -X POST "repos/$repo/actions/jobs/$job/rerun"

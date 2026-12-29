#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Starts the `iphone` run again when GitHub dropped it for want of a Mac: for the newest commit of
# main only, and only while no such run waits or runs, because this one would push a newer one out
# of the queue. Needs $GH_TOKEN and $GITHUB_REPOSITORY.
set -euo pipefail
repo=${GITHUB_REPOSITORY:?}

busy=$(gh api "repos/$repo/actions/workflows/iphone.yml/runs?branch=main&per_page=30" \
    --jq '[.workflow_runs[] | select(.status != "completed")] | length')
[ "$busy" = 0 ] || exit 0
head=$(gh api "repos/$repo/commits/main" --jq .sha)
runs=$(gh api "repos/$repo/actions/workflows/iphone.yml/runs?head_sha=$head&per_page=30")
[ "$(jq '[.workflow_runs[] | select(.conclusion == "success")] | length' <<<"$runs")" = 0 ] || exit 0
run=$(jq -r '.workflow_runs | max_by(.updated_at) | .id // empty' <<<"$runs")
[ -n "$run" ] || exit 0

# A job that was dropped never ran a step.
job=$(gh api "repos/$repo/actions/runs/$run/jobs?per_page=50" \
    --jq '.jobs[] | select(.name == "iphone" and (.steps | length) == 0) | .id')
[ -n "$job" ] || exit 0
# A person can cancel a job too. Only what GitHub dropped starts again.
notes=$(gh api "repos/$repo/check-runs/$job/annotations" --jq '.[].message')
grep -q "not acquired by Runner" <<<"$notes" || exit 0

echo "GitHub had no Mac for the iPhone job of ${head:0:10}. Starting it again."
gh api -X POST "repos/$repo/actions/jobs/$job/rerun"

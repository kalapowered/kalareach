# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# shellcheck shell=bash
#
# What GitHub says of a commit, for the release scripts.

# The newest green run of check.yml for exactly this commit of main, or nothing. Only a push to main or
# a hand of ours starts one that counts: a pull request can call its branch main too.
checked_on_github() { # repository commit
    gh run list -R "$1" --commit "$2" --workflow check.yml --branch main --status success --json databaseId,event \
        --jq 'map(select(.event == "push" or .event == "workflow_dispatch"))[0].databaseId // empty'
}

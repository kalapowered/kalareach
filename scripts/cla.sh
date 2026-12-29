#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Who has signed CLA.md, kept in the file `signatures` on the branch `cla` of this repository.
#
#   scripts/cla.sh check <pull request>   fails and names who has yet to sign
#   scripts/cla.sh ask <pull request>     says once, in a comment, how to sign
#   scripts/cla.sh sign                   records the signature in the comment of the event
#
# Needs GH_TOKEN and GITHUB_REPOSITORY. Maintainers need not sign their own pull requests.

# A call to GitHub that fails must fail the whole check, also inside $(...).
set -euo pipefail
shopt -s inherit_errexit

repo=${GITHUB_REPOSITORY:?}
sentence='I have read the contributor licence agreement and I sign it.'
marker='<!-- cla -->'

signatures() { gh api "repos/$repo/contents/signatures?ref=cla" --jq "$1"; }

# Who opened the pull request, "<id> <login>", unless that is a maintainer or a bot.
outsider() {
    gh api "repos/$repo/pulls/$1" --jq '
        select(.author_association | IN("OWNER", "MEMBER", "COLLABORATOR") | not)
        | .user | select(.type != "Bot") | "\(.id) \(.login)"'
}

# In a pull request from outside, the commits whose address is nobody's on GitHub: they have no
# author who could sign.
unlinked() {
    local opener
    opener=$(outsider "$1")
    [ -n "$opener" ] || return 0
    gh api --paginate "repos/$repo/pulls/$1/commits" --jq '.[] | select(.author == null) | .sha[0:10]'
}

# The accounts that wrote the pull request, one "<id> <login>" a line.
writers() {
    local author count
    author=$(gh api "repos/$repo/pulls/$1" --jq .user.id)
    # GitHub lists no more than 250 commits of a pull request.
    count=$(gh api "repos/$repo/pulls/$1" --jq .commits)
    if [ "$count" -gt 250 ]; then
        echo "More than 250 commits are too many to check. Please split the pull request." >&2
        return 1
    fi
    outsider "$1"
    # Others whose commits are in it. A maintainer among them is in the file already.
    gh api --paginate "repos/$repo/pulls/$1/commits" --jq "
        .[].author | select(. != null and .type != \"Bot\" and .id != $author)
        | \"\\(.id) \\(.login)\""
}

# Those of them who have not signed.
unsigned() {
    local signed people
    signed=$(signatures .content | base64 -d)
    people=$(writers "$1")
    printf '%s\n' "$people" | sort -u | while read -r id login; do
        [ -n "$id" ] || continue
        grep -q "^$id " <<<"$signed" || echo "$id $login"
    done
}

say() { gh api "repos/$repo/issues/$1/comments" -f body="$2" >/dev/null; }

# What a comment says, without quote marks, bold, empty lines and the full stop, in small letters.
plain() {
    tr -d '\r' | tr '[:upper:]' '[:lower:]' |
        sed -e 's/^[>*_ ]*//' -e 's/[*_ .]*$//' -e 's/license/licence/g' | sed '/^$/d'
}

record() { # account id, login, pull request, comment
    local line agreement sha signed
    agreement=$(gh api "repos/$repo/contents/CLA.md" --jq .sha)
    line="$1 $2 $(date -u +%Y-%m-%d) #$3 comment:$4 agreement:$agreement"
    # Two people may sign at once; the one who loses reads the file again.
    for _ in 1 2 3 4 5; do
        sha=$(signatures .sha)
        signed=$(signatures .content | base64 -d)
        ! grep -q "^$1 " <<<"$signed" || return 0
        if printf '%s\n%s\n' "$signed" "$line" | base64 -w0 |
            jq -Rs --arg message "Record the signature of $2" --arg sha "$sha" \
                '{message: $message, sha: $sha, branch: "cla", content: .}' |
            gh api -X PUT "repos/$repo/contents/signatures" --input - >/dev/null; then
            return 0
        fi
        sleep 2
    done
    echo "Couldn't record the signature." >&2
    return 1
}

case ${1:-} in
    check)
        waiting=$(unsigned "$2")
        nobody=$(unlinked "$2")
        if [ -n "$nobody" ]; then
            echo "These commits have an email address that belongs to no GitHub account: $(tr '\n' ' ' <<<"$nobody")"
            echo "Add the address to your account, or commit again with one that is in it."
            exit 1
        fi
        [ -n "$waiting" ] || exit 0
        echo "Still to sign CLA.md: $(cut -d' ' -f2 <<<"$waiting" | tr '\n' ' ')"
        echo "Each posts this line as a comment on the pull request: $sentence"
        exit 1
        ;;
    ask)
        waiting=$(unsigned "$2")
        [ -n "$waiting" ] || exit 0
        asked=$(gh api --paginate "repos/$repo/issues/$2/comments" \
            --jq ".[] | select(.user.type == \"Bot\" and (.body | startswith(\"$marker\"))) | .id")
        [ -z "$asked" ] || exit 0
        say "$2" "$marker
Thank you for the pull request. To let us merge it, please read the [contributor licence agreement](https://github.com/$repo/blob/main/CLA.md) and, if you agree, comment:

> $sentence"
        ;;
    sign)
        # The comment as it was posted. Read again from GitHub, somebody could have edited it.
        event=${GITHUB_EVENT_PATH:?}
        pull=$(jq .issue.number "$event")
        comment=$(jq .comment.id "$event")
        id=$(jq .comment.user.id "$event")
        login=$(jq -r .comment.user.login "$event")
        said=$(jq -r .comment.body "$event" | plain)
        people=$(writers "$pull")
        wanted=''
        ! grep -q "^$id " <<<"$people" || wanted=yes
        if [ "$said" != "$(plain <<<"$sentence")" ]; then
            # Said nearly right: tell them, so that the check doesn't stay red without a word.
            waiting=$(unsigned "$pull")
            ! grep -q "^$id " <<<"$waiting" || say "$pull" "To sign, please post a new comment with only this line:

> $sentence"
            exit 0
        fi
        record "$id" "$login" "$pull" "$comment"
        # Only for somebody this pull request waited for is the check worth running again.
        [ -z "$wanted" ] || echo "signed=true" >>"${GITHUB_OUTPUT:-/dev/null}"
        ;;
    *)
        echo "usage: scripts/cla.sh check|ask <pull request>, or sign" >&2
        exit 2
        ;;
esac

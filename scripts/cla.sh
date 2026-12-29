#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Who has signed CLA.md, kept in the file `signatures` on the branch `cla` of this repository.
#
#   scripts/cla.sh check <pull request>   fails and names who has yet to sign
#   scripts/cla.sh ask <pull request>     says once, in a comment, how to sign
#   scripts/cla.sh sign <pull request> <comment>   records the signature in that comment
#
# Needs GH_TOKEN and GITHUB_REPOSITORY. Maintainers need not sign their own pull requests.

set -euo pipefail

repo=${GITHUB_REPOSITORY:?}
sentence='I have read the contributor licence agreement and I sign it.'
marker='<!-- cla -->'

signatures() { gh api "repos/$repo/contents/signatures?ref=cla" --jq "$1"; }

# The accounts that wrote the pull request and have not signed, one "<id> <login>" a line.
unsigned() {
    local signed people
    signed=$(signatures .content | base64 -d)
    people=$(
        gh api "repos/$repo/pulls/$1" --jq '
            select(.author_association | IN("OWNER", "MEMBER", "COLLABORATOR") | not)
            | .user | select(.type != "Bot") | "\(.id) \(.login)"'
        # Others whose commits are in it. A maintainer among them is in the file already.
        author=$(gh api "repos/$repo/pulls/$1" --jq .user.id)
        gh api --paginate "repos/$repo/pulls/$1/commits" --jq "
            .[].author | select(. != null and .type != \"Bot\" and .id != $author)
            | \"\\(.id) \\(.login)\""
    )
    printf '%s\n' "$people" | sort -u | while read -r id login; do
        [ -n "$id" ] || continue
        grep -q "^$id " <<<"$signed" || echo "$id $login"
    done
}

case ${1:-} in
    check)
        waiting=$(unsigned "$2")
        [ -z "$waiting" ] && exit 0
        echo "Still to sign CLA.md: $(cut -d' ' -f2 <<<"$waiting" | tr '\n' ' ')"
        echo "Each posts this line as a comment on the pull request: $sentence"
        exit 1
        ;;
    ask)
        [ -n "$(unsigned "$2")" ] || exit 0
        asked=$(gh api --paginate "repos/$repo/issues/$2/comments" \
            --jq ".[] | select(.user.type == \"Bot\" and (.body | startswith(\"$marker\"))) | .id")
        [ -z "$asked" ] || exit 0
        gh api "repos/$repo/issues/$2/comments" -f body="$marker
Thank you for the pull request. To let us merge it, please read the [contributor licence agreement](https://github.com/$repo/blob/main/CLA.md) and, if you agree, comment:

> $sentence" >/dev/null
        ;;
    sign)
        pull=$2 comment=$3
        # Read the comment again, so that only its own writer can be signed up by it.
        read -r id login < <(gh api "repos/$repo/issues/comments/$comment" --jq '"\(.user.id) \(.user.login)"')
        said=$(gh api "repos/$repo/issues/comments/$comment" --jq .body)
        said=$(tr -d '\r' <<<"$said" | sed -e 's/^[> ]*//' -e 's/[ ]*$//' | grep -v '^$' || true)
        [ "${said%.}" = "${sentence%.}" ] || { echo "Not the line that signs."; exit 0; }
        agreement=$(gh api "repos/$repo/contents/CLA.md" --jq .sha)
        record="$id $login $(date -u +%Y-%m-%d) #$pull comment:$comment agreement:$agreement"
        # Two people may sign at once; the one who loses reads the file again.
        for _ in 1 2 3 4 5; do
            sha=$(signatures .sha)
            signed=$(signatures .content | base64 -d)
            grep -q "^$id " <<<"$signed" && exit 0
            if printf '%s\n%s\n' "$signed" "$record" | base64 -w0 |
                jq -Rs --arg message "Record the signature of $login" --arg sha "$sha" \
                    '{message: $message, sha: $sha, branch: "cla", content: .}' |
                gh api -X PUT "repos/$repo/contents/signatures" --input - >/dev/null; then
                exit 0
            fi
            sleep 2
        done
        echo "Couldn't record the signature." >&2
        exit 1
        ;;
    *)
        echo "usage: scripts/cla.sh check|ask|sign <pull request> [<comment>]" >&2
        exit 2
        ;;
esac

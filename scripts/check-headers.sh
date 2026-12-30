#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Fails when a source file doesn't start with the licence line of its part.
#
#   scripts/check-headers.sh
#   scripts/check-headers.sh <repository> <licence>   # another one, where all files have the same
set -eu
other=${2:-}
cd "${1:-$(dirname "$0")/..}"

# Gradle's own wrapper is left as Gradle ships it.
git -c core.quotepath=off ls-files -- '*.rs' '*.swift' '*.kt' '*.kts' '*.py' '*.sh' '*.bash' '*.zsh' '*.fish' '*.ps1' \
    '*.js' '*.ts' '*.toml' '*.yml' '*.yaml' '*.xml' '*.svg' '*.pro' 'apps/*gradle.properties' \
    ':!:apps/android/gradlew*' |
    {
        bad=0
        while IFS= read -r file; do
            case $file in
                crates/kr-wire/* | crates/kr/plugins/* | plugins/*) licence='Apache-2.0' ;;
                *) licence='GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception' ;;
            esac
            licence=${other:-$licence}
            # Nothing may follow it, and its dots are dots.
            exact=$(printf '%s' "$licence" | sed 's/\./\\./g')
            head -n 3 "$file" | grep -qE "SPDX-License-Identifier: $exact( -->)?\$" && continue
            echo "$file: needs 'SPDX-License-Identifier: $licence' at the top"
            bad=1
        done
        exit $bad
    }

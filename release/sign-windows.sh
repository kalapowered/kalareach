#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Has a Windows program signed by the workflow sign-windows, and puts the signed one in its place
# only if it is still the same program and Kala Holdings Inc. signed it.
#
#   release/sign-windows.sh <program>
#
# The workflow runs on GitHub, where the certificate's keys are within reach, and each run waits
# for a yes: this script gives it for the run that it started, as whoever gh is signed in as, who
# has to be one of the environment's reviewers. The program gets there through the download
# storage, under a name that nobody can guess. The run is public, so what it signed is taken away
# from there as soon as it is here, and so is the program in the storage.
#
# From the environment:
#   WINDOWS_SIGN_REPO    owner/name of the repository on GitHub
#   BUCKET, WRANGLER     the storage behind the downloads address, as release.sh has them
#   DOWNLOADS            that address
#   WINDOWS_HOST         a Windows computer, which checks the signature (see windows-host.sh)

set -eu
program=$1
: "${WINDOWS_SIGN_REPO:?}" "${BUCKET:?}" "${WRANGLER:?}" "${DOWNLOADS:?}" "${WINDOWS_HOST:?}"
signer='Kala Holdings Inc.'
# The release's settings may move XDG_CONFIG_HOME for another tool. gh keeps its own where it is.
export GH_CONFIG_DIR="${GH_CONFIG_DIR:-$HOME/.config/gh}"
repo=$(cd "$(dirname "$0")/.." && pwd)
. "$repo/release/windows-ssh.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/kr-sign.XXXXXX")
key=signing/$(openssl rand -hex 24)/kr.exe
run=
artifacts() { gh api "repos/$WINDOWS_SIGN_REPO/actions/runs/$run/artifacts" --jq '.artifacts[].id'; }
take_away() {
    $WRANGLER r2 object delete "$BUCKET/$key" --remote >/dev/null 2>&1 || true
    [ -n "$run" ] || return 0
    for artifact in $(artifacts); do
        gh api -X DELETE "repos/$WINDOWS_SIGN_REPO/actions/artifacts/$artifact" >/dev/null || true
    done
}
# A run that is still going would leave something there later.
trap '[ -z "$run" ] || gh run cancel "$run" -R "$WINDOWS_SIGN_REPO" >/dev/null 2>&1 || true
    take_away; rm -rf "${work:?}"' EXIT

die() { printf 'sign-windows: %s\n' "$*" >&2; exit 1; }

$WRANGLER r2 object put "$BUCKET/$key" --file "$program" --content-type application/octet-stream --remote \
    >"$work/put.log" 2>&1 || { tail -20 "$work/put.log" >&2; die "couldn't upload the program"; }
sum=$(shasum -a 256 "$program" | cut -d' ' -f1)

since=$(date -u -v-1M +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -d '1 minute ago' +%Y-%m-%dT%H:%M:%SZ)
gh workflow run sign-windows.yml -R "$WINDOWS_SIGN_REPO" --ref main -f url="$DOWNLOADS/$key" -f sha256="$sum"
for _ in $(seq 30); do
    sleep 4
    run=$(gh run list -R "$WINDOWS_SIGN_REPO" --workflow sign-windows.yml --limit 10 \
        --json databaseId,displayTitle,createdAt \
        --jq ".[] | select(.displayTitle == \"sign $sum\" and .createdAt >= \"$since\") | .databaseId" | head -1)
    [ -z "$run" ] || break
done
[ -n "$run" ] || die "the signing run didn't start"
printf '  signing in https://github.com/%s/actions/runs/%s\n' "$WINDOWS_SIGN_REPO" "$run"
# The yes is asked for a moment after the run starts.
pending=repos/$WINDOWS_SIGN_REPO/actions/runs/$run/pending_deployments
environment=
for _ in $(seq 30); do
    environment=$(gh api "$pending" --jq '.[].environment.id') || environment=
    [ -z "$environment" ] || break
    sleep 4
done
[ -n "$environment" ] || die "the signing run asks for no approval"
gh api -X POST "$pending" -F "environment_ids[]=$environment" -f state=approved \
    -f comment="kr.exe $sum, built for this release" >/dev/null || die "couldn't approve the signing run"
gh run watch "$run" -R "$WINDOWS_SIGN_REPO" --exit-status --interval 20 >/dev/null || die "the signing run failed"
gh run download "$run" -R "$WINDOWS_SIGN_REPO" --name signed --dir "$work/signed"
take_away
left=$(artifacts)
[ -z "$left" ] || echo "  the run still has what it signed: artifact $left" >&2
code=$(curl -sS -o /dev/null -w '%{http_code}' "$DOWNLOADS/$key") || code=nothing
[ "$code" = 404 ] || echo "  $DOWNLOADS/$key should be gone, and answers $code" >&2

# Nothing but a signature may have been added.
python3 -I "$repo/release/check-signed.py" "$program" "$work/signed/kr.exe"
# Whether the signature is good, and whose it is, Windows says.
dir=${WINDOWS_DIR:-C:/kalareach-release}
pause
remote <<REMOTE
New-Item -ItemType Directory -Force '$dir' | Out-Null
REMOTE
pause
scp -q -o ConnectTimeout=30 "$work/signed/kr.exe" "$WINDOWS_HOST:$dir/signed.exe"
pause
said=$(remote <<REMOTE
\$signature = Get-AuthenticodeSignature '$dir/signed.exe'
\$name = if (\$signature.SignerCertificate) { \$signature.SignerCertificate.GetNameInfo('SimpleName', \$false) }
"status=\$(\$signature.Status); stamped=\$([bool]\$signature.TimeStamperCertificate); signer=\$name"
Remove-Item '$dir/signed.exe'
REMOTE
)
case $said in
    *"status=Valid; stamped=True; signer=$signer"*) ;;
    *) die "Windows doesn't accept the signature: $said" ;;
esac
cp "$work/signed/kr.exe" "$program"
echo "  signed by $signer, checked"

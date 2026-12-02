#!/usr/bin/env bash
# Crawls the help of a built `kr` and prints what a person can read there: one line for every
# command path, flag, value name and default.
#
#   scripts/cli-census.sh <kr binary> <full commit> <release|debug>
#
# The commit and the profile are what the binary was built from; the script cannot read them from
# the binary. The first line says so:
#
#   == crawl commit <commit> binary-sha256 <sha256> platform <triple> profile <profile> width none
#
# Every other line has three columns separated by a tab: `command`, `option` or `argument`; the
# command path, followed by the flag or the argument it names; and the detail. A command has the
# detail `-`. An option or an argument has three cells in its detail, again separated by a tab: its
# short form, its value name and its default, each `-` where it has none.
#
# The width is `none` because no build of `kr` enables clap's `wrap_help`: clap then reads no
# terminal width and prints the same help wherever it runs. With the feature, clap reads the width
# of a terminal and then the COLUMNS variable. The script runs the root page at COLUMNS 80 and 200
# and stops when the two differ, and a crate case fails while the workspace's Cargo.lock holds the
# package `terminal_size`, which that feature pulls in. The crawl proper leaves COLUMNS as it finds
# it. The crawl reads help only: it never runs a command, and it writes nothing but its standard
# output.
set -u
export LC_ALL=C
# `kr` prints help without escape codes today; a build that prints it through clap's own writer
# would put them before `Usage:`, and the crawl would read no page.
export NO_COLOR=1

fail() {
  echo "cli-census: $*" >&2
  exit 2
}

[ $# -eq 3 ] || fail "usage: cli-census.sh <kr binary> <full commit> <release|debug>"
binary=$1
commit=$2
profile=$3
[ -f "$binary" ] && [ -x "$binary" ] || fail "$binary is not an executable file"
case $commit in
  *[!0-9a-f]* | "") fail "the commit is not a full lower-case hash" ;;
esac
[ ${#commit} -eq 40 ] || fail "the commit is not a full lower-case hash"
case $profile in
  release | debug) ;;
  *) fail "the profile is release or debug" ;;
esac

platform=$(rustc -vV 2>/dev/null | awk '/^host: / { print $2 }')
[ -n "$platform" ] || fail "rustc does not name the platform"
if command -v sha256sum > /dev/null 2>&1; then
  binary_sha256=$(sha256sum "$binary" | cut -d ' ' -f 1)
else
  binary_sha256=$(shasum -a 256 "$binary" | cut -d ' ' -f 1)
fi
case $binary_sha256 in
  *[!0-9a-f]* | "") fail "the digest of $binary is not a sha256" ;;
esac
[ ${#binary_sha256} -eq 64 ] || fail "the digest of $binary is not a sha256"

# Reads one help text on its standard input. Prints a line for each flag and each argument of the
# command named `label`, and `SUB<TAB><name>` for each command below it.
# shellcheck disable=SC2016 # the awk program holds no shell variable
read_help='
function emit() {
  if (!have) return
  have = 0
  if (def == "") def = "\"\""
  if (substr(spec, 1, 1) == "-") {
    short = "-"
    rest = spec
    if (match(rest, /^-[^-], /)) {
      short = substr(rest, 1, 2)
      rest = substr(rest, 5)
    }
    name = rest
    value = "-"
    n = index(rest, " ")
    if (n > 0) {
      name = substr(rest, 1, n - 1)
      value = substr(rest, n + 1)
    }
    printf "option\t%s %s\t%s\t%s\t%s\n", label, name, short, value, def
  } else {
    printf "argument\t%s %s\t-\t-\t%s\n", label, spec, def
  }
}
function scan(text) {
  if (match(text, /\[default: [^]]*\]/)) def = substr(text, RSTART + 10, RLENGTH - 11)
}
/^Usage:/ { usage = 1; section = ""; next }
!usage { next }
/^[^ ].*:$/ { emit(); section = ($0 == "Commands:") ? "commands" : "items"; next }
/^[^ ]/ { emit(); section = ""; next }
section == "" || /^ *$/ { next }
{
  match($0, /^ */)
  indent = RLENGTH
  text = substr($0, indent + 1)
  if (section == "commands") {
    if (indent == 2) {
      n = index(text, " ")
      print "SUB\t" (n > 0 ? substr(text, 1, n - 1) : text)
    }
    next
  }
  first = substr(text, 1, 1)
  if (indent <= 6 && (first == "-" || first == "<" || first == "[")) {
    emit()
    have = 1
    def = "-"
    n = index(text, "  ")
    if (n > 0) {
      spec = substr(text, 1, n - 1)
      scan(substr(text, n + 2))
    } else {
      spec = text
    }
  } else if (have) {
    scan(text)
  }
}
END {
  emit()
  if (!usage) exit 1
}
'

# Prints the lines of the command whose words are the arguments, then those of every command below it.
crawl() {
  local label=$1 text parsed kind first rest name helped
  shift
  [ $# -le 8 ] || fail "$label is nested deeper than eight commands"
  text=$("$binary" ${@+"$@"} --help < /dev/null 2> /dev/null) || fail "'$label --help' did not exit 0"
  printf 'command\t%s\t-\n' "$label"
  parsed=$(printf '%s\n' "$text" | awk -v label="$label" "$read_help") || fail "the help of $label has no Usage line"
  helped=0
  while IFS=$'\t' read -r kind first rest; do
    [ -n "$kind" ] || continue
    [ "$kind" = SUB ] && continue
    [ "$kind $first" = "option $label --help" ] && helped=1
    printf '%s\t%s\t%s\n' "$kind" "$first" "$rest"
  done <<< "$parsed"
  [ $helped -eq 1 ] || fail "the help of $label lists no --help option"
  while IFS=$'\t' read -r kind name rest; do
    [ "$kind" = SUB ] || continue
    case $name in
      *[!A-Za-z0-9_-]* | "") fail "$label lists a command whose name is not a plain word" ;;
    esac
    crawl "$label $name" ${@+"$@"} "$name"
  done <<< "$parsed"
}

narrow=$(COLUMNS=80 "$binary" --help < /dev/null 2> /dev/null) || fail "'kr --help' did not exit 0"
wide=$(COLUMNS=200 "$binary" --help < /dev/null 2> /dev/null) || fail "'kr --help' did not exit 0"
[ "$narrow" = "$wide" ] || fail "the help of $binary depends on COLUMNS, and the header says width none"

echo "== crawl commit $commit binary-sha256 $binary_sha256 platform $platform profile $profile width none"
crawl kr

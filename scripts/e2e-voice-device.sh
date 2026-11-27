#!/usr/bin/env bash
#
# Drives the voice surface on the iOS Simulator, the Android emulator and the desktop window, and
# writes a qualification log made only of what this run actually checked.
#
# Two rules govern this script. It asserts rather than photographs: the screenshots are evidence
# beside the assertions, never instead of them. And it claims nothing it did not establish: every
# PROVED line in the log comes from an assertion that passed on this run, every clause the run could
# not reach is printed as NOT PROVED with the reason, and no figure is printed that nothing measured.
# A screenshot's PROVED line is built from the very words the platform reported on that screenshot,
# and from the words it reported absent, so it cannot say more than the check that allowed it.
#
# What a person can see is read from the screen: every claim that something is on screen, in the
# browser engines, the desktop window and the phones alike, is held to what the system's text
# recognition reads in an image of it, taken as the page draws itself while it stands still, every
# word whole and in order. A page's structure only says where to look. What must be absent is
# counted in the structure with hidden elements included, and in a picture or a page's accessible
# text wherever its letters appear in a row, so a near copy fails the claim. The picture checks are
# first held to pictures made to fail them. Without text recognition that passes them (macOS's
# Vision framework, compiled here with swiftc) nothing a person sees can be checked, and the run
# says so.
#
# The page is the harness: the real screen against the scripted host. Its starting state comes from
# the address (voice_terms, voice_capture, voice_broker), later changes from the host's controls,
# and a call screen is reached by pressing the start control, never by an address alone.
#
# Rows this run can speak to:
#   KR-REQ-15.09  managed content access disclosed in the provider choice
#   KR-REQ-15.19  the provider, the sessions, the context scope and the rate shown before voice starts
#   KR-REQ-15.17  local mute, playback stop and closure survive an unreachable voice service
#   KR-REQ-15.22  stopping the voice is not cancelling a turn
#   KR-REQ-15.35  the interruption states the surface draws
#   KR-REQ-15.36  muted or unavailable capture displayed, with the refusal beside it
#
# Rows a simulator and an emulator cannot close, and which this script therefore does not claim:
#   KR-REQ-15.34  audio after a hardware screen lock
#   KR-ACC-014    a screen-lock call on a handset
#   KR-PERF-010   first-audio and delegation latency, which need a connected media path
#
# Usage:
#   scripts/e2e-voice-device.sh           # every platform that is available here
#   scripts/e2e-voice-device.sh ios
#   scripts/e2e-voice-device.sh android
#   scripts/e2e-voice-device.sh desktop
#   scripts/e2e-voice-device.sh reader    # only the text reader on its known pictures; no platform is qualified
#
# Exit codes: 0 every requested platform ran, 2 bad usage or a failed assertion, 3 a requested
# platform is not available on this machine.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
companion="$here/apps/companion"
# shellcheck source=scripts/lib/artifacts-dir.sh
. "$here/scripts/lib/artifacts-dir.sh"
kr_artifacts_dir
artefacts="$kr_artifacts/voice-device"
kr_artifacts_shots KR_MOBILE_SCREENSHOT_DIR mobile
shots="$kr_shots"
port="${KR_VOICE_TEST_PORT:-4188}"
want="${1:-all}"

case "$want" in
    ios | android | desktop | reader | all) ;;
    *) printf 'unknown target: %s\n' "$want" >&2; exit 2 ;;
esac

# shellcheck source=scripts/lib/android-avd.sh
. "$here/scripts/lib/android-avd.sh"

mkdir -p "${artefacts:?}" "${shots:?}"
log="$artefacts/e2e-voice-device.log"
: >"${log:?}"

say() { printf '== [e2e-voice-device] %s\n' "$*" | tee -a "${log:?}"; }

# What this run established, and what it could not. Both are printed at the end, and neither is a
# fixed list: they are appended as the run reaches each check.
proved_lines=()
unproved_lines=()
missing_platforms=()
failures=0

proved() { proved_lines+=("$*"); }
unproved() { unproved_lines+=("$*"); }
fail() { failures=$((failures + 1)); say "FAILED: $*"; }

# The text reader's own folder, for this run, of the programs the system compiles for it. The system
# builds them at the reader's first run and keeps them in a folder named for the reader under the
# home folder. On one Mac (macOS 27.2.1, Apple M4 Pro, 27 November 2026) some builds came out wrong,
# and every later run of the reader read wrong from a wrong build: no text for a picture of one long
# line, rows left out of a page. The cause was not found. So the reader's home is a folder made here,
# KR_READER_HOME, which the reader's launch sets (see ocr_ready), and which this run can check and, if
# the reader reads wrong from it, throw away.
reader_home=""

make_reader_home() {
    reader_home="$(mktemp -d "${artefacts:?}/reader-home.XXXXXX")" || { reader_home=""; return 1; }
    export KR_READER_HOME="$reader_home"
}

# Removes the folder make_reader_home made, and nothing else: the recorded path must be a real
# folder, not a link, directly inside this run's artefacts folder and named as make_reader_home
# names it, or nothing is removed.
discard_reader_home() {
    local home=$reader_home
    reader_home=""
    unset KR_READER_HOME
    [ -n "$home" ] || return 0
    [ "$(dirname -- "$home")" = "${artefacts:?}" ] || return 1
    case "$(basename -- "$home")" in
        reader-home.??????) ;;
        *) return 1 ;;
    esac
    [ -d "$home" ] && [ ! -L "$home" ] || return 1
    rm -rf -- "$home"
}

# ---- The harness the surfaces are driven in ----------------------------------------------------

server=0
ios_booted_here=0
ios_udid=""
android_started_here=0
android_serial=""
android_pid=""
adb_path=""

# Ends a process this run started and every process it started in turn, by process id, the
# children first so none is left without a parent this run can still name.
end_tree() {
    local pid=$1 child
    for child in $(pgrep -P "$pid" 2>/dev/null); do
        end_tree "$child"
    done
    kill "$pid" 2>/dev/null || true
}

cleanup() {
    # Only what this run started, and only by the identity this run recorded. The harness server is
    # a subshell and the server process it runs; both go.
    if [ "${server:-0}" -ne 0 ]; then
        end_tree "${server:?}"
        wait "${server:?}" 2>/dev/null || true
    fi
    if [ "$ios_booted_here" = 1 ] && [ -n "$ios_udid" ]; then
        say "shutting down the simulator this run booted"
        xcrun simctl shutdown "$ios_udid" 2>/dev/null || true
    fi
    # The emulator this run launched, by the process this run launched, and nothing else. A serial
    # names whatever is listening on a port; the process is this run's own.
    if [ "$android_started_here" = 1 ] && [ -n "$android_pid" ]; then
        say "stopping the emulator this run started"
        kill "$android_pid" 2>/dev/null || true
        wait "$android_pid" 2>/dev/null || true
    fi
    discard_reader_home || true
}
trap cleanup EXIT

# The reader check needs no page, so it builds and serves none.
if [ "$want" != reader ]; then

say "building the harness bundle"
if ! ( cd "$companion" && pnpm build:harness ) >"$artefacts/build.log" 2>&1; then
    say "the harness bundle did not build; see $artefacts/build.log"
    exit 2
fi

# The section page: the harness in a frame the size of the screen, with the section named by `show`
# brought to the top of the frame's own scrolling. A phone test that can only take pictures asks for
# each section it photographs this way, because the simulator's browser cannot be scrolled from
# outside without taking focus. Written into the built bundle, which nothing tracks, on every run.
cat >"$companion/dist-harness/voice-section.html" <<'HTML'
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Voice section</title>
<style>html, body { margin: 0; height: 100%; overflow: hidden } iframe { position: fixed; inset: 0; width: 100%; height: 100%; border: 0 }</style>
</head>
<body>
<iframe id="page" title="Voice"></iframe>
<script>
  const params = new URLSearchParams(location.search)
  const show = params.get('show')
  params.delete('show')
  const frame = document.getElementById('page')
  frame.src = 'harness.html?' + params.toString()
  const began = Date.now()
  // Kept at the top while the host's answers arrive and move it, for a few seconds.
  const keep = setInterval(() => {
    const inner = frame.contentDocument
    const heading = inner && [...inner.querySelectorAll('h1, h2, h3')].find((element) => element.textContent.trim() === show)
    if (heading) heading.scrollIntoView({ block: 'start' })
    if (Date.now() - began > 8000) clearInterval(keep)
  }, 200)
</script>
</body>
</html>
HTML

# An empty page, which each phone shot opens first so the page before cannot pass for the next one.
printf '<!doctype html>\n<html lang="en"><head><meta charset="utf-8"><title>Blank</title></head><body></body></html>\n' \
    >"$companion/dist-harness/blank.html"

# Something already answering on the port is not this run's server, and the pages it serves could be
# another build's, so the run stops rather than take them for this one.
if curl -s -o /dev/null "http://localhost:$port/"; then
    say "something this run did not start is already serving on port $port, so this run stops"
    exit 2
fi
say "serving the harness on port $port"
# The server is told this script's process, so a run that is killed leaves no server serving.
( cd "$companion" && node scripts/preview-harness.mjs "$port" "$$" ) >"$artefacts/serve.log" 2>&1 &
server=$!

ready=0
for _ in $(seq 1 60); do
    # Ready only while the server this run started is still running.
    kill -0 "$server" 2>/dev/null || break
    if curl -fsS "http://localhost:$port/harness.html" >/dev/null 2>&1; then ready=1; break; fi
    sleep 0.5
done
if [ "$ready" != 1 ]; then
    say "the harness did not start; see $artefacts/serve.log"
    exit 2
fi

fi # [ "$want" != reader ]

# ---- What a screenshot shows --------------------------------------------------------------------
#
# A screenshot is evidence of what it shows, and a file that exists shows nothing by being there: a
# browser still starting draws an empty page and the capture of it is a valid, non-empty image. So
# no screenshot is claimed here until the image itself, read with the system's text recognition,
# shows the words the claim is about.

ocr=""
ocr_state=unknown
# Builds the text reader, holds it to the known pictures kept for it, then holds the picture checks to
# pictures made to fail them. True only when all hold: a reader that is missing or that does not read
# the known pictures, or checks that pass what they must refuse, are used for no claim at all. That
# the reader read twelve known pictures says nothing of its reading of any other picture, a phone's
# screenshot for one.
ocr_ready() {
    case "$ocr_state" in
        ready) return 0 ;;
        failed) return 1 ;;
    esac
    ocr_state=failed
    command -v swiftc >/dev/null 2>&1 || { say "there is no Swift compiler here to build the text reader"; return 1; }
    local source="$artefacts/read-text.swift"
    cat >"${source:?}" <<'SWIFT'
import AppKit
import Vision

// Prints the text the system recognises in one image: a line of the image per line, from the top
// down and, along a line, from the left.
guard CommandLine.arguments.count == 2,
      let image = NSImage(contentsOfFile: CommandLine.arguments[1]),
      let picture = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else { exit(2) }

// Text that runs to the edges of an image, as it does in a picture of one element, is not found, so
// the picture is first set on a margin of its own background, the colour of its corner.
let margin = 32
let space = CGColorSpaceCreateDeviceRGB()
let layout = CGImageAlphaInfo.premultipliedLast.rawValue
var corner = [UInt8](repeating: 255, count: 4)
if let pixel = picture.cropping(to: CGRect(x: 0, y: 0, width: 1, height: 1)) {
    corner.withUnsafeMutableBytes { bytes in
        CGContext(data: bytes.baseAddress, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4,
                  space: space, bitmapInfo: layout)?
            .draw(pixel, in: CGRect(x: 0, y: 0, width: 1, height: 1))
    }
}
guard let framed = CGContext(data: nil, width: picture.width + 2 * margin, height: picture.height + 2 * margin,
                             bitsPerComponent: 8, bytesPerRow: 0, space: space, bitmapInfo: layout) else { exit(2) }
framed.setFillColor(CGColor(red: CGFloat(corner[0]) / 255, green: CGFloat(corner[1]) / 255,
                            blue: CGFloat(corner[2]) / 255, alpha: 1))
framed.fill(CGRect(x: 0, y: 0, width: framed.width, height: framed.height))
framed.draw(picture, in: CGRect(x: margin, y: margin, width: picture.width, height: picture.height))
guard let page = framed.makeImage() else { exit(2) }

let request = VNRecognizeTextRequest()
request.recognitionLevel = .accurate
request.usesLanguageCorrection = false
try VNImageRequestHandler(cgImage: page, options: [:]).perform([request])

// Vision's own order is not the reading order, so the pieces it finds are put back into rows by
// where they sit.
struct Piece { let box: CGRect; let text: String }
let pieces = (request.results ?? [])
    .compactMap { line in line.topCandidates(1).first.map { Piece(box: line.boundingBox, text: $0.string) } }
    .sorted { $0.box.midY > $1.box.midY }
var rows: [[Piece]] = []
for piece in pieces {
    if let last = rows.last?.last, abs(last.box.midY - piece.box.midY) < min(last.box.height, piece.box.height) / 2 {
        rows[rows.count - 1].append(piece)
    } else {
        rows.append([piece])
    }
}
for row in rows {
    print(row.sorted { $0.box.minX < $1.box.minX }.map(\.text).joined(separator: " "))
}
SWIFT
    swiftc -O -o "$artefacts/read-text-bin" "$source" >"$artefacts/read-text-build.log" 2>&1 || {
        say "the text reader did not build; see $artefacts/read-text-build.log"
        return 1
    }
    # The only name the reader is held by, here and in the TypeScript that reads screenshots with it.
    # It sets the folder for the system's compiled programs in the reader's launch environment, before
    # the reader's process starts, and this script adds it to no other program's environment (a caller
    # may already have exported it). It refuses to start the reader without a folder; whether the
    # system then keeps its programs there is shown by the program record in the log, not by this
    # wrapper. The variable is exported, not given through env, which reads an operand with an equals
    # sign as an assignment, and a path may hold one; the reader replaces the wrapper, so that a
    # signal sent to the process that was started reaches the reader.
    cat >"$artefacts/read-text" <<'WRAPPER'
#!/bin/sh
: "${KR_READER_HOME:?the text reader has no folder for its recognition programs}"
CFFIXED_USER_HOME="$KR_READER_HOME"
export CFFIXED_USER_HOME
exec "${0%/*}/read-text-bin" "$@"
WRAPPER
    chmod +x "$artefacts/read-text"
    ocr="$artefacts/read-text"
    : >"$artefacts/reader-check.log"
    check_the_reader_fixtures || {
        say "the pictures kept for the text reader are not all there, or one cannot be read; see $artefacts/reader-check.log"
        return 1
    }
    # The reader is first held to pictures it must read as drawn. This is a check of the instrument,
    # not a retry of any assertion or wait. Text that does not match a known picture can come from the
    # recognition programs the system built for the reader, which is the one cause tried here: the
    # folder they were built into, which this run made, is thrown away and they are built again, at
    # most three more times. Only a mismatch is tried again. A reading that failed, or could not be
    # made, stops the run at once with its own words: this check does not decide whether a new build
    # would change it, and the log holds the reader's own exit status and error output for each
    # failed reading. No claim about the page is read, or taken again, in the meantime.
    local build verdict
    for build in 1 2 3 4; do
        make_reader_home || { say "no folder could be made for the text reader's recognition programs"; return 1; }
        check_the_reader_on_known_pictures
        verdict=$?
        record_reader_programs "$verdict"
        [ "$verdict" -ne 0 ] || break
        discard_reader_home || {
            say "the folder of the text reader's recognition programs could not be thrown away; see $artefacts/reader-check.log"
            return 1
        }
        if [ "$verdict" -ne 1 ]; then
            say "the text reader failed on a known picture; see $artefacts/reader-check.log"
            return 1
        fi
        if [ "$reader_listing_failed" -eq 1 ]; then
            say "the text reader's text did not match a known picture, and the files under the folder made for the reader could not be listed, so whether the system wrote programs there is not known; no new folder is tried; see $artefacts/reader-check.log"
            return 1
        fi
        if [ "$reader_programs" -eq 0 ]; then
            say "the text reader's text did not match a known picture, and no recognition program was found under the folder made for the reader; no new folder is tried; see $artefacts/reader-check.log"
            return 1
        fi
        if [ "$build" -eq 4 ]; then
            say "the text reader's text did not match a known picture in four checks, each with a new folder for its recognition programs; the cause is not decided here (the system's recognition, a picture, or its expected text, a stale file among them); see $artefacts/reader-check.log"
            return 1
        fi
        say "the text reader's text did not match a known picture; building its recognition programs again"
    done
    say "the text reader read the known pictures as drawn, and read none in a picture without text"
    check_the_readers || {
        say "the picture checks passed a picture made to fail them, or failed one made to pass; see $artefacts/reader-check.log"
        return 1
    }
    say "the picture checks refused each picture made to fail them and passed the one made to pass"
    ocr_state=ready
}

# The picture checks held to pictures made to fail them, before any claim is made with them: a
# longer word, a digit joined to a letter and a moved decimal point must not pass for the phrase,
# nothing asked must never pass, and a near copy of what must be absent must count as present. Each
# also passes the picture made to pass it. The pictures are drawn in headless Chromium and kept in
# the screenshot directory under names that mark them as checks, never as evidence.
check_the_readers() {
    local shows="$shots/kr-voice-check-shows.png" lacks="$shots/kr-voice-check-lacks.png"
    ( cd "$companion" && node --input-type=module -e "
      import { chromium } from '@playwright/test';
      const browser = await chromium.launch({ headless: true });
      const page = await browser.newPage({ viewport: { width: 800, height: 320 } });
      const draw = async (path, html) => {
        await page.setContent('<body style=\"font: 20px system-ui, sans-serif; margin: 24px\">' + html + '</body>');
        await page.screenshot({ path, caret: 'initial' });
      };
      await draw('$shows', '<p>Unmute microphone</p><p>Session 1b</p><p>\$00.1 a second</p>');
      await draw('$lacks', '<p>Start Voice Sessions</p>');
      await browser.close();
    " ) >>"$artefacts/reader-check.log" 2>&1 || return 1
    reader_verdict passed "every phrase drawn in it" image_shows "$shows" "Unmute microphone" "Session 1b" '$00.1 a second' &&
        reader_verdict refused '"Mute microphone" in a picture of "Unmute microphone"' image_shows "$shows" "Mute microphone" &&
        reader_verdict refused '"Session 1" in a picture of "Session 1b"' image_shows "$shows" "Session 1" &&
        reader_verdict refused '"$0.01 a second" in a picture of "$00.1 a second"' image_shows "$shows" '$0.01 a second' &&
        reader_verdict refused "nothing asked" image_shows "$shows" &&
        reader_verdict passed '"End session" absent from a picture without it' image_lacks "$lacks" "End session" &&
        reader_verdict refused '"Start voice session" absent from a picture of "Start Voice Sessions"' image_lacks "$lacks" "Start voice session"
}

# The pictures the reader is held to, by name: each is a .png beside a .txt of the text it shows.
reader_fixtures=(
    line-agent-not-running line-charged line-discarded line-own-channel line-provider-and-service
    line-selected-context line-statement-from-model line-tokens line-unlocked-screen
    no-text one-line whole-page
)

# Sets reader_rows to the rows of a fixture's text: each line that is not only spacing, the last line
# included when the file ends without a line feed. The check of the fixtures and the check of the
# known pictures both take their rows from here, so that a text the one accepts is the text the other
# asserts, line for line.
reader_rows=()
read_reader_rows() {
    local row
    reader_rows=()
    while IFS= read -r row || [ -n "$row" ]; do
        [ -z "$(printf '%s' "$row" | tr -d '[:space:]')" ] || reader_rows+=("$row")
    done <"$1"
}

# Whether all of those pictures are there before the reader reads any: each has a picture that is not
# empty and a text file that can be read, the text has at least one row, except that of no-text, which
# has none because its picture shows none, and no other file stands beside them (a file whose name
# starts with a dot, such as a folder viewer's own, is not looked at). A row is a line that is not
# only spacing; a row of only punctuation is one, and no phrase of it is ever read. Without this the
# check passes with whatever is left: a deleted pair is a picture less, and a missing text file is
# no words wanted, which a reader that gives nothing then meets. Each fault is written to the log.
check_the_reader_fixtures() {
    local dir="$here/apps/companion/test/voice/reader-fixtures" name known file listed ok=0
    local log_file="$artefacts/reader-check.log"
    if [ ! -d "$dir" ]; then
        printf 'the folder of known pictures is not there: %s\n' "$dir" >>"$log_file"
        return 1
    fi
    for name in "${reader_fixtures[@]}"; do
        if [ ! -f "$dir/$name.png" ] || [ ! -r "$dir/$name.png" ] || [ ! -s "$dir/$name.png" ]; then
            printf '%s.png is missing, empty or cannot be read\n' "$name" >>"$log_file"
            ok=1
        fi
        if [ ! -f "$dir/$name.txt" ] || [ ! -r "$dir/$name.txt" ]; then
            printf '%s.txt is missing or cannot be read\n' "$name" >>"$log_file"
            ok=1
        else
            read_reader_rows "$dir/$name.txt"
            if [ "$name" = no-text ] && [ "${#reader_rows[@]}" -ne 0 ]; then
                printf 'no-text.txt has words, and its picture shows none\n' >>"$log_file"
                ok=1
            elif [ "$name" != no-text ] && [ "${#reader_rows[@]}" -eq 0 ]; then
                printf '%s.txt has no words, so nothing would be required of the reader\n' "$name" >>"$log_file"
                ok=1
            fi
        fi
    done
    for file in "$dir"/*; do
        [ -e "$file" ] || continue
        name="${file##*/}"
        listed=0
        for known in "${reader_fixtures[@]}"; do
            if [ "$name" = "$known.png" ] || [ "$name" = "$known.txt" ]; then listed=1; fi
        done
        if [ "$listed" -eq 0 ]; then
            printf '%s is not one of the known pictures or their texts\n' "$name" >>"$log_file"
            ok=1
        fi
    done
    return "$ok"
}

# Writes to the log the files under the folder made for this build, one line each with its SHA-1, as
# the system left them after the reading, and sets two results. reader_programs is how many of them
# are recognition cache files, by the folder the system names them in on the Mac where the fault was
# measured (com.apple.e5rt.e5bundlecache); other files, a preferences file for one, are not counted.
# reader_listing_failed is 1 when the files could not be listed (the log then holds the exit status
# and the error output of the listing), which says nothing about whether any file is there. The
# verdict of the check is the first argument: a reading that passed with no recognition cache file
# under the folder says so, since where the system keeps its programs is then not established.
reader_programs=0
reader_listing_failed=0
record_reader_programs() {
    local verdict=$1 listing status total=0
    local errors="${artefacts:?}/reader-errors.log" log_file="$artefacts/reader-check.log"
    reader_programs=0
    reader_listing_failed=0
    listing="$(python3 -I -c '
import hashlib, os, sys
def fail(error):
    raise error
top = sys.argv[1]
for base, folders, names in os.walk(top, onerror=fail):
    folders.sort()
    for name in sorted(names):
        path = os.path.join(base, name)
        if os.path.islink(path):
            continue
        with open(path, "rb") as handle:
            print(hashlib.sha1(handle.read()).hexdigest(), os.path.relpath(path, top))
' "${reader_home:?}" 2>"$errors")"
    status=$?
    if [ "$status" -ne 0 ]; then
        reader_listing_failed=1
        {
            printf 'the files under %s could not be listed (exit status %s)\n' "$reader_home" "$status"
            if [ -s "$errors" ]; then
                printf '  its error output:\n'
                awk '{ print "    " $0 }' "$errors"
            else
                printf '  it wrote no error output\n'
            fi
        } >>"$log_file"
        return 0
    fi
    if [ -n "$listing" ]; then
        total="$(printf '%s\n' "$listing" | wc -l | tr -d ' ')"
        reader_programs="$(printf '%s\n' "$listing" | grep -cE '(^| |/)com\.apple\.e5rt\.e5bundlecache/')"
    fi
    printf 'programs under %s: %s recognition cache file(s) of %s file(s)\n' "$reader_home" "$reader_programs" "$total" >>"$log_file"
    [ -z "$listing" ] || printf '%s\n' "$listing" | awk '{ print "    " $0 }' >>"$log_file"
    if [ "$verdict" -eq 0 ] && [ "$reader_programs" -eq 0 ]; then
        printf 'the place of the recognition cache was not established: the reading passed, and no recognition cache file stands under %s\n' "$reader_home" >>"$log_file"
    fi
}

# The reader on the pictures kept for it in the companion's voice tests (reader-fixtures), each a
# picture of the product's own page with the text it shows beside it, one line of the text per line
# of the file: lines of one card's text cut tight to one line each, as the picture of one element is
# (on the Mac where the fault was measured, a bad build gave no text for these, the long ones above all); the
# whole page of the provider choice; and a picture without any text, whose file is empty, which must
# read as empty so that the reader can still refuse. Every picture is read whatever the others give,
# so the log shows each. The check is that each listed line is read, every word whole; the lists are
# not a complete transcription (the pictures show more than they name), and the order of separate
# lines is not checked. Answers 0 when every picture read as drawn, 1 when the text of one did not
# match (the log then shows the text of the read that did not match), and 2 when a reading failed or
# could not be made (the log then shows the reader's exit status and error output), which says
# nothing about the text and is never taken for a mismatch.
check_the_reader_on_known_pictures() {
    local dir="$here/apps/companion/test/voice/reader-fixtures" picture name verdict mismatch=0 error=0
    printf 'known pictures, read with the programs kept in %s\n' "${reader_home:?}" >>"$artefacts/reader-check.log"
    for name in "${reader_fixtures[@]}"; do
        picture="$dir/$name.png"
        read_reader_rows "$dir/$name.txt"
        if [ "$name" = no-text ]; then
            reader_verdict passed "$name: no text in a picture without any" image_reads_nothing "$picture"
        else
            reader_verdict passed "$name: every line of its text" image_shows "$picture" ${reader_rows[@]+"${reader_rows[@]}"}
        fi
        verdict=$?
        case "$verdict" in
            0) ;;
            1)
                mismatch=1
                printf 'what the reader gave for %s:\n' "$name" >>"$artefacts/reader-check.log"
                printf '%s\n' "$reader_text" | awk '{ print "    " $0 }' >>"$artefacts/reader-check.log"
                ;;
            *) error=1 ;;
        esac
    done
    [ "$error" -eq 0 ] || return 2
    return "$mismatch"
}

# Starts the reader on one picture: its text goes to reader_text, and the answer is the reader's own
# exit status. When it fails, the log gets that status and its error output (kept in a file of the
# run's folder that each read writes over), so that a failed reading shows its cause as the system
# gave it: a crash, a signal (128 and over) or the reader's own words.
reader_text=""
read_picture() {
    local status errors="${artefacts:?}/reader-errors.log"
    reader_text="$("$ocr" "$1" 2>"$errors")"
    status=$?
    if [ "$status" -ne 0 ]; then
        {
            printf 'the reader failed on %s: exit status %s\n' "${1##*/}" "$status"
            if [ -s "$errors" ]; then
                printf '  its error output:\n'
                awk '{ print "    " $0 }' "$errors"
            else
                printf '  it wrote no error output\n'
            fi
        } >>"$artefacts/reader-check.log"
    fi
    return "$status"
}

# Whether the reader finds nothing at all in an image: 0 when it gives no character but spacing, 1
# when it gives any, and 2 when the reader failed, which says nothing about the image.
image_reads_nothing() {
    read_picture "$1" || return 2
    [ -z "${reader_text//[[:space:]]/}" ]
}

# Runs one picture check, writes what it did beside what it had to do, and answers 0 when they agree
# and 1 when they do not. A reader or conversion that failed is neither a pass nor a refusal, so it
# agrees with nothing, and the answer is 2 so that it is never taken for a disagreement. The reader's
# own exit status and error output are in the log, written by the read.
reader_verdict() {
    local want=$1 what=$2 got rc
    shift 2
    "$@"
    rc=$?
    case "$rc" in
        0) got=passed ;;
        1) got=refused ;;
        *) got="a failed reading" ;;
    esac
    printf '%s: %s; it must be %s\n' "$what" "$got" "$want" >>"$artefacts/reader-check.log"
    [ "$got" != "$want" ] || return 0
    case "$rc" in
        0 | 1) return 1 ;;
        *) return 2 ;;
    esac
}

# The words of a text, in lower case, one space between them and one at each end. A word is a run
# of letters and digits, which keeps a "." or "," standing between two digits and a currency sign in
# front: "$0.01", "8,000" and "1b" are one word each. Spacing, line breaks and the rest of
# punctuation only separate words, so a phrase the screen wrapped reads the same, while every word
# is compared whole: "Unmute" is not "Mute", "Session 1b" is not "Session 1", and "$0.01" is not
# "$00.1". The same rule as the surface assertions use.
words_of() {
    python3 -c '
import re, sys, unicodedata
text = unicodedata.normalize("NFKC", sys.argv[1]).lower()
print(" " + " ".join(re.findall(r"[$€£]?(?:[^\W_]|(?<=\d)[.,](?=\d))+", text)) + " ")
' "$1"
}

# Whether each of the phrases after the image path is read in it, every word whole and in order:
# 0 when it is, 1 when it is not, and 2 when the reader or a conversion failed, which says nothing
# about the image and is never taken for either answer. Nothing asked, or a phrase with no words, is
# never read. Every variable here is local: a caller's own word lists must come back exactly as
# they went in.
image_shows() {
    local image=$1 text words phrase wanted
    shift
    [ "$#" -gt 0 ] || return 1
    read_picture "$image" || return 2
    text=$reader_text
    words="$(words_of "$text")" || return 2
    for phrase in "$@"; do
        wanted="$(words_of "$phrase")" || return 2
        [ -n "${wanted// /}" ] || return 1
        [[ "$words" == *"$wanted"* ]] || return 1
    done
    return 0
}

# The letters and digits of a text alone, in lower case, with nothing between them.
letters_of() {
    printf '%s' "$1" | LC_ALL=C tr -cd '[:alnum:]' | LC_ALL=C tr '[:upper:]' '[:lower:]'
}

# Whether none of the phrases after the image path is read in it: 0 when none is, 1 when one is, and
# 2 when the reader or a conversion failed. Absence errs the other way from presence: a phrase
# counts as there wherever its letters appear in a row, even inside a longer word, so a near copy of
# what must be absent fails the claim instead of passing it.
image_lacks() {
    local image=$1 text letters phrase wanted
    shift
    read_picture "$image" || return 2
    text=$reader_text
    letters="$(letters_of "$text")" || return 2
    for phrase in "$@"; do
        wanted="$(letters_of "$phrase")" || return 2
        [[ "$letters" == *"$wanted"* ]] && return 1
    done
    return 0
}

# The clause of a screenshot claim: the words the platform reported on it and, after `--without`,
# the words it reported absent, quoted as they were checked.
words_clause() {
    local seen="" missing="" into=seen word
    for word in "$@"; do
        if [ "$word" = "--without" ]; then
            into=missing
        elif [ "$into" = seen ]; then
            seen="${seen:+$seen, }\"$word\""
        else
            missing="${missing:+$missing, }\"$word\""
        fi
    done
    printf 'showed %s' "$seen"
    if [ -n "$missing" ]; then printf ', and no %s' "$missing"; fi
}

# The words before `--without`, and the words after it, one per line.
words_wanted() {
    local word
    for word in "$@"; do
        [ "$word" = "--without" ] && return 0
        printf '%s\n' "$word"
    done
}
words_unwanted() {
    local word after=0
    for word in "$@"; do
        if [ "$after" = 1 ]; then printf '%s\n' "$word"; fi
        [ "$word" = "--without" ] && after=1
    done
    return 0
}

urlencoded() { python3 -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1]))' "$1"; }

# The address of the voice screen on a surface, with a starting state, and when a heading is named,
# the section page that brings that section to the top.
voice_address() {
    local surface=$1 state=$2 heading=${3:-}
    if [ -n "$heading" ]; then
        printf 'http://localhost:%s/voice-section.html?surface=%s&tab=voice%s&show=%s' \
            "$port" "$surface" "$state" "$(urlencoded "$heading")"
    else
        printf 'http://localhost:%s/harness.html?surface=%s&tab=voice%s' "$port" "$surface" "$state"
    fi
}

# ---- The assertions, in the engine each platform draws the surface with -------------------------

run_assertions() {
    say "asserting the surface in WebKit and Chromium"
    ocr_ready || {
        fail "no text recognition that passed its own checks, so nothing a person sees can be asserted"
        return 0
    }
    if node --experimental-strip-types "$companion/test/voice/assert-voice-surface.ts" \
        "http://localhost:$port" "$ocr" "$shots" >"$artefacts/assertions.log" 2>&1; then
        while IFS= read -r line; do
            case "$line" in
                proved\ *) proved "${line#proved }" ;;
                unproved\ *) unproved "${line#unproved }" ;;
            esac
        done <"$artefacts/assertions.log"
        say "$(grep -c '^proved ' "$artefacts/assertions.log" || true) clauses asserted"
    else
        fail "the surface assertions did not pass; see $artefacts/assertions.log"
        sed -n '$p' "$artefacts/assertions.log" | tee -a "${log:?}"
    fi
}

# ---- iOS ---------------------------------------------------------------------------------------

ios_leg() {
    say "driving the iOS voice surface"
    if ! command -v xcrun >/dev/null 2>&1; then
        say "no Xcode command line tools on this machine"
        missing_platforms+=("ios: no xcrun")
        return 3
    fi
    local device="${KR_IOS_DEVICE:-iPhone 17 Pro}"
    ios_udid="$(xcrun simctl list devices available -j 2>/dev/null |
        python3 "$here/scripts/simulator-identity.py" udid "$device" 2>/dev/null)"
    if [ -z "$ios_udid" ]; then
        say "no iOS simulator named $device is available"
        missing_platforms+=("ios: no simulator named $device")
        return 3
    fi

    local state
    state="$(xcrun simctl list devices available -j |
        python3 "$here/scripts/simulator-identity.py" state "$ios_udid")"
    # One device at a time, and only a device this run started: a simulator that is already booted
    # is somebody else's, and driving it would change what they are looking at.
    if [ "$state" = "Booted" ]; then
        say "$device ($ios_udid) is already booted by something else, so this run leaves it alone"
        missing_platforms+=("ios: $device is already in use")
        return 3
    fi
    if [ "$state" != "Booted" ]; then
        say "booting $device ($ios_udid)"
        xcrun simctl boot "$ios_udid" || { missing_platforms+=("ios: $device would not boot"); return 3; }
        ios_booted_here=1
        local booted=0
        for _ in $(seq 1 60); do
            if xcrun simctl list devices available -j |
                python3 "$here/scripts/simulator-identity.py" state "$ios_udid" | grep -q Booted; then
                booted=1
                break
            fi
            sleep 1
        done
        [ "$booted" = 1 ] || { say "$device did not finish booting"; missing_platforms+=("ios: boot timed out"); return 3; }
    fi

    local desc
    desc="$(xcrun simctl list devices available -j |
        python3 "$here/scripts/simulator-identity.py" describe "$ios_udid")"
    printf 'iOS device: %s\n' "$desc" | tee "$artefacts/ios-device.txt" | tee -a "${log:?}"

    # Opens an address and keeps a screenshot only once the image shows every one of the words and
    # none of the words after `--without`. Only then is the claim made, of exactly those words.
    shoot_ios() {
        local row=$1 address=$2 name=$3
        shift 3
        local wanted=() unwanted=() word
        while IFS= read -r word; do wanted+=("$word"); done < <(words_wanted "$@")
        while IFS= read -r word; do unwanted+=("$word"); done < <(words_unwanted "$@")
        ocr_ready || { say "no text recognition that passed its own checks, so no iOS screenshot can be checked"; return 1; }
        # A simulator reports itself booted before it can open an address, so a refusal just after
        # boot is waited out, bounded.
        open_ios() {
            for _ in $(seq 1 20); do
                xcrun simctl openurl "$ios_udid" "$1" >/dev/null 2>&1 && return 0
                sleep 3
            done
            say "the simulator never opened $1"
            return 1
        }
        # Away first, to an empty page, until none of the words is on the screen: the page before
        # could otherwise pass for this one.
        open_ios "http://localhost:$port/blank.html" || return 1
        local cleared=0
        for _ in 1 2 3 4 5 6 7 8; do
            sleep 2
            xcrun simctl io "$ios_udid" screenshot --type=png "$shots/$name" >/dev/null 2>&1 || continue
            if image_lacks "$shots/$name" "${wanted[@]}"; then
                cleared=1
                break
            fi
        done
        [ "$cleared" = 1 ] || { say "the iOS screen never left the previous page"; return 1; }
        open_ios "$address" || return 1
        for _ in 1 2 3 4 5 6; do
            sleep "${KR_MOBILE_SETTLE:-4}"
            xcrun simctl io "$ios_udid" screenshot --type=png "$shots/$name" >/dev/null 2>&1 || continue
            if image_shows "$shots/$name" "${wanted[@]}" &&
                image_lacks "$shots/$name" ${unwanted[@]+"${unwanted[@]}"}; then
                say "iOS screenshot $shots/$name $(words_clause "$@")"
                proved "$row | the iOS Simulator screenshot $name $(words_clause "$@") | $desc"
                return 0
            fi
        done
        say "the iOS screen never $(words_clause "$@")"
        return 1
    }

    shoot_ios "KR-REQ-15.09, KR-REQ-15.19" "$(voice_address ios "")" "kr-voice-ios-15.09-disclosure.png" \
        "Start a voice session" "Voice model" "gpt-live-1" "What this gives access to" "Audio travels directly" ||
        fail "iOS provider choice screenshot"
    shoot_ios "KR-REQ-15.19" "$(voice_address ios "" "Sessions this call can reach")" \
        "kr-voice-ios-15.19-sessions.png" "Sessions this call can reach" "Session 1" ||
        fail "iOS sessions screenshot"
    shoot_ios "KR-REQ-15.19" "$(voice_address ios "" "What will be sent")" \
        "kr-voice-ios-15.19-context-scope.png" "What will be sent" "8,000 tokens" "Not sent" ||
        fail "iOS context scope screenshot"
    shoot_ios "KR-REQ-15.19" "$(voice_address ios "" "What it costs")" \
        "kr-voice-ios-15.19-rate.png" "What it costs" "a second" "Start voice session" ||
        fail "iOS rate screenshot"
    shoot_ios "KR-REQ-15.19" "$(voice_address ios "&voice_terms=unread")" \
        "kr-voice-ios-15.19-no-terms.png" "Start a voice session" "could not read the managed" ||
        fail "iOS no-terms screenshot"
    shoot_ios "KR-REQ-15.19" \
        "$(voice_address ios "&voice_terms=unread" "What speaking will be allowed to do")" \
        "kr-voice-ios-15.19-no-terms-end.png" "What speaking will be allowed to do" \
        --without "Start voice session" ||
        fail "iOS no-terms end-of-page screenshot"

    unproved "KR-REQ-15.36 | the call screen's capture states on the iOS Simulator | a call screen is reached by pressing start, and the simulator's browser cannot be pressed without taking focus; the states are asserted in WebKit above"
    unproved "KR-REQ-15.34 | duplex audio after a screen lock | the iOS Simulator has no microphone input and no lock screen"
    unproved "KR-ACC-014 | a screen-lock call | the same; the device leg is the operator gate"

    return 0
}

# Shuts down the simulator this run booted and waits, bounded, until it reports itself shut down.
# The run keeps it as its own until then, so the final cleanup still owns one that did not stop.
shut_down_ios() {
    [ "$ios_booted_here" = 1 ] || return 0
    say "shutting down the simulator this run booted"
    xcrun simctl shutdown "$ios_udid" >/dev/null 2>&1 || true
    local state
    for _ in $(seq 1 60); do
        state="$(xcrun simctl list devices available -j |
            python3 "$here/scripts/simulator-identity.py" state "$ios_udid" 2>/dev/null)"
        if [ "$state" = "Shutdown" ]; then
            ios_booted_here=0
            return 0
        fi
        sleep 1
    done
    say "the simulator this run booted still reports $state"
    return 1
}

run_ios() {
    local rc=0
    ios_leg || rc=$?
    # One device at a time on this machine: the simulator this run booted is shut down before any
    # other device is started, however the leg ended, and not left for the final cleanup.
    shut_down_ios || fail "the simulator this run booted did not shut down"
    return "$rc"
}

# ---- Android -----------------------------------------------------------------------------------

run_android() {
    say "driving the Android voice surface"
    local sdk="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
    adb_path="$sdk/platform-tools/adb"
    local emulator="$sdk/emulator/emulator"
    if [ ! -x "$adb_path" ]; then
        say "no Android platform tools"
        missing_platforms+=("android: no adb")
        adb_path=""
        return 3
    fi

    local running
    running="$("$adb_path" devices | awk '/^emulator-[0-9]+/ {print $1}' | tr '\n' ' ')"
    # One device at a time, and only a device this run started: an emulator that is already running
    # is somebody else's, and attaching to it would drive, and later stop, their device.
    if [ -n "$running" ]; then
        say "an emulator this run did not start is running ($running), so this run leaves it alone"
        missing_platforms+=("android: another emulator is running")
        return 3
    fi
    if [ -z "$android_serial" ]; then
        local avd
        if [ ! -x "$emulator" ]; then
            say "no Android emulator binary"
            missing_platforms+=("android: no emulator")
            return 3
        fi
        if ! avd="$(kr_android_avd "$emulator")"; then
            say "$avd"
            missing_platforms+=("android: KalaReach's virtual device is not available")
            return 3
        fi
        # A console port of this run's own choosing, so the emulator this run started is named
        # rather than guessed. Taking the first device `adb` lists would attach to, and later kill,
        # an emulator somebody else started.
        local console=""
        for candidate in 5554 5556 5558 5560 5562 5564 5566 5568 5570 5572; do
            if ! nc -z 127.0.0.1 "$candidate" >/dev/null 2>&1; then
                console="$candidate"
                break
            fi
        done
        if [ -z "$console" ]; then
            say "no free emulator console port"
            missing_platforms+=("android: no free console port")
            return 3
        fi

        say "starting the emulator $avd on console port $console"
        "$emulator" -avd "$avd" -port "$console" -crash-report-mode disabled -no-snapshot-save \
            -no-boot-anim -netdelay none -netspeed full >"$artefacts/emulator.log" 2>&1 &
        local emulator_pid=$!
        android_pid=$emulator_pid
        android_started_here=1
        # Bounded: `adb wait-for-device` on a virtual device that never appears waits for ever.
        local up=0 expected="emulator-$console"
        for _ in $(seq 1 180); do
            if ! kill -0 "$emulator_pid" 2>/dev/null; then
                say "the emulator process ended before it booted"
                break
            fi
            if "$adb_path" devices | grep -q "^$expected	device$" &&
                [ "$("$adb_path" -s "$expected" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = "1" ]; then
                android_serial="$expected"
                up=1
                break
            fi
            sleep 2
        done
        # And the device on the serial is KalaReach's virtual device: one that took the serial after the
        # console port was found free would have answered the boot wait too, and it is not driven.
        local reported=""
        if [ "$up" = 1 ]; then
            reported="$(kr_android_device_name "$adb_path" "$android_serial")"
            if [ "$reported" != "$avd" ]; then
                say "the device on $android_serial reports ${reported:-no name}, not $avd, so it is left alone: nothing is installed into it, changed in it or driven"
                kill "$emulator_pid" 2>/dev/null || true
                android_started_here=0
                android_pid=""
                android_serial=""
                missing_platforms+=("android: the device on the serial is not KalaReach's")
                return 3
            fi
        fi
        if [ "$up" != 1 ]; then
            say "the emulator did not come up within six minutes; see $artefacts/emulator.log"
            # Its own process, by the identity this run recorded, and nothing else.
            kill "$emulator_pid" 2>/dev/null || true
            android_started_here=0
            android_pid=""
            android_serial=""
            missing_platforms+=("android: emulator did not boot")
            return 3
        fi
        # A setting that an earlier run changed on the device and did not put back is put back first.
        local left
        if ! left="$(kr_android_restore_leftover "$adb_path" "$android_serial" "$avd")"; then
            fail "$left"
            return 1
        fi
        [ -z "$left" ] || say "$left"
    fi

    local model release sdkver
    model="$("$adb_path" -s "$android_serial" shell getprop ro.product.model | tr -d '\r')"
    release="$("$adb_path" -s "$android_serial" shell getprop ro.build.version.release | tr -d '\r')"
    sdkver="$("$adb_path" -s "$android_serial" shell getprop ro.build.version.sdk | tr -d '\r')"
    local desc="$android_serial, $model, Android $release, API $sdkver"
    printf 'Android device: %s\n' "$desc" | tee "$artefacts/android-device.txt" | tee -a "${log:?}"

    "$adb_path" -s "$android_serial" reverse "tcp:$port" "tcp:$port" >/dev/null 2>&1 || true

    # Opens an address in the browser. Just after a cold boot the system can report the boot
    # complete before it can resolve a browser for an address, so a refusal is waited out, bounded.
    open_android() {
        local answer
        for _ in $(seq 1 20); do
            answer="$("$adb_path" -s "$android_serial" shell \
                "am start -a android.intent.action.VIEW --es com.android.browser.application_id com.android.chrome -d '$1'" 2>&1)"
            case "$answer" in
                *Error*) sleep 3 ;;
                *) return 0 ;;
            esac
        done
        say "the browser never opened the address: $answer"
        return 1
    }
    # Presses a control by its text, the way a finger would: UI Automator reports where the browser
    # drew it, and a tap lands on its centre. The dump file is this run's own and is removed after.
    local dump="/sdcard/kr-voice-ui.xml"
    screen_has() {
        "$adb_path" -s "$android_serial" shell uiautomator dump "$dump" >/dev/null 2>&1 || return 2
        "$adb_path" -s "$android_serial" shell cat "$dump" 2>/dev/null |
            python3 -c 'import sys; page = sys.stdin.read(); sys.exit(0 if all(w in page for w in sys.argv[1:]) else 1)' "$@"
    }
    # Waits, bounded, until the screen shows every one of the words. A browser starting on a cold
    # emulator can take most of a minute to draw its first page.
    wait_for_android() {
        for _ in $(seq 1 30); do
            screen_has "$@" && return 0
            sleep 2
        done
        return 1
    }
    # True when the page's accessible text, as UI Automator reports it, holds none of the phrases.
    # Absence errs toward failing: letters and digits only, in any case, so a near copy counts, and
    # a dump that could not be read is never taken for an empty page. An element the page hides is
    # not in the dump; the surface assertions count those.
    screen_lacks() {
        "$adb_path" -s "$android_serial" shell uiautomator dump "$dump" >/dev/null 2>&1 || return 2
        "$adb_path" -s "$android_serial" shell cat "$dump" 2>/dev/null |
            python3 -c '
import re, sys
letters = lambda text: re.sub(r"[^0-9a-z]", "", text.lower())
page = letters(sys.stdin.read())
if not page:
    sys.exit(2)
sys.exit(1 if any(letters(phrase) in page for phrase in sys.argv[1:]) else 0)
' "$@"
    }
    wait_for_android_without() {
        for _ in $(seq 1 30); do
            screen_lacks "$@" && return 0
            sleep 2
        done
        return 1
    }
    # Keeps a screenshot of the screen as it is, once the image itself shows every one of the words
    # and none of the words after `--without` is in the image or anywhere in the page's accessible
    # text, near copies counted, and only then claims exactly those words. The image is read with
    # the same text recognition as the iOS screenshots, because UI Automator's positions for a page
    # scrolled inside a frame do not follow the scroll, so they cannot say what a screenshot shows.
    # It does say what a page holds, so it answers for what is absent beside the image. `how` says
    # what brought the screen there.
    capture_android() {
        local row=$1 name=$2 how=$3
        shift 3
        local wanted=() unwanted=() word
        while IFS= read -r word; do wanted+=("$word"); done < <(words_wanted "$@")
        while IFS= read -r word; do unwanted+=("$word"); done < <(words_unwanted "$@")
        ocr_ready || { say "no text recognition that passed its own checks, so no Android screenshot can be checked"; return 1; }
        local seen=0
        for _ in $(seq 1 20); do
            sleep 3
            "$adb_path" -s "$android_serial" exec-out screencap -p >"$shots/$name" 2>/dev/null || continue
            if [ -s "$shots/$name" ] && image_shows "$shots/$name" "${wanted[@]}"; then
                seen=1
                break
            fi
        done
        if [ "$seen" != 1 ]; then
            # Kept to show what was on the screen instead, and named so it is never taken for
            # evidence of the page.
            mv "$shots/$name" "$shots/kr-voice-android-not-evidence-$name" 2>/dev/null || true
            say "the Android screen never $(words_clause "${wanted[@]}") (what it showed: $shots/kr-voice-android-not-evidence-$name)"
            return 1
        fi
        if [ "${#unwanted[@]}" -gt 0 ] && ! { image_lacks "$shots/$name" "${unwanted[@]}" && screen_lacks "${unwanted[@]}"; }; then
            mv "$shots/$name" "$shots/kr-voice-android-not-evidence-$name" 2>/dev/null || true
            say "the Android page carried one of: ${unwanted[*]}"
            return 1
        fi
        say "Android screenshot $shots/$name $(words_clause "$@")"
        proved "$row | the Android emulator screenshot $name, $how, $(words_clause "$@") | $desc"
    }
    # Opens an address and captures it. The browser is first moved to an empty page and held there
    # until none of the words is on it, because the words of the page before, or of a tab an earlier
    # run left open, would otherwise pass for this page's.
    shoot_android() {
        local row=$1 address=$2 name=$3
        shift 3
        local wanted=() word
        while IFS= read -r word; do wanted+=("$word"); done < <(words_wanted "$@")
        open_android "http://localhost:$port/blank.html" || return 1
        wait_for_android_without "${wanted[@]}" || { say "the Android screen never left the previous page"; return 1; }
        open_android "$address" || return 1
        capture_android "$row" "$name" "of the page it opened" "$@"
    }
    press_android() {
        local label=$1 centre=""
        for _ in 1 2 3 4 5 6 7 8; do
            # A dump taken while the page is still moving is refused; the next one is taken after
            # the page has settled, so a refusal here is a reason to look again, not to give up.
            if ! "$adb_path" -s "$android_serial" shell uiautomator dump "$dump" >/dev/null 2>&1; then
                sleep 2
                continue
            fi
            centre="$(find_android "$label")"
            if [ -n "$centre" ]; then
                # Read again once the page has rested, and press where the control rests.
                sleep 2
                "$adb_path" -s "$android_serial" shell uiautomator dump "$dump" >/dev/null 2>&1 &&
                    centre="$(find_android "$label")"
                [ -n "$centre" ] && break
            fi
            # Below the fold: scroll the page up by most of a screen, slowly enough that it stops
            # where the thumb lifts, so the next report's positions are where the control rests.
            "$adb_path" -s "$android_serial" shell input swipe 540 1800 540 900 900 >/dev/null 2>&1 || return 1
            sleep 3
        done
        [ -n "$centre" ] || { say "the $label control never came on screen"; return 1; }
        say "pressing $label at $centre"
        # shellcheck disable=SC2086
        "$adb_path" -s "$android_serial" shell input tap $centre >/dev/null 2>&1 || return 1
        sleep 2
    }
    find_android() {
        "$adb_path" -s "$android_serial" shell cat "$dump" 2>/dev/null | python3 -c '
import re, sys
label = sys.argv[1]
for node in re.finditer(r"<node [^>]*>", sys.stdin.read()):
    text = node.group(0)
    if f"text=\"{label}\"" in text or f"content-desc=\"{label}\"" in text:
        x1, y1, x2, y2 = map(int, re.search(r"bounds=\"\[(\d+),(\d+)\]\[(\d+),(\d+)\]\"", text).groups())
        # The browser reports a control that is off screen with no size at all; only one it has
        # drawn somewhere a finger can reach counts.
        if x2 > x1 and y2 > y1:
            print((x1 + x2) // 2, (y1 + y2) // 2)
            break
' "$1"
    }

    # A browser's first page on a cold emulator can take minutes on a busy machine. The page is
    # opened once and waited for before any evidence is taken, so the checks below measure the
    # page and not the browser starting.
    say "warming the browser"
    open_android "$(voice_address android "")" || true
    wait_for_android "Start a voice session" || wait_for_android "Start a voice session" ||
        wait_for_android "Start a voice session" || true

    shoot_android "KR-REQ-15.09, KR-REQ-15.19" "$(voice_address android "")" \
        "kr-voice-android-15.09-disclosure.png" \
        "Start a voice session" "Voice model" "gpt-live-1" "What this gives access to" "Audio travels directly" ||
        fail "Android provider choice screenshot"
    shoot_android "KR-REQ-15.19" "$(voice_address android "" "Sessions this call can reach")" \
        "kr-voice-android-15.19-sessions.png" "Sessions this call can reach" "Session 1" ||
        fail "Android sessions screenshot"
    shoot_android "KR-REQ-15.19" "$(voice_address android "" "What will be sent")" \
        "kr-voice-android-15.19-context-scope.png" "What will be sent" "8,000 tokens" "Not sent" ||
        fail "Android context scope screenshot"
    shoot_android "KR-REQ-15.19" "$(voice_address android "" "What it costs")" \
        "kr-voice-android-15.19-rate.png" "What it costs" "a second" "Start voice session" ||
        fail "Android rate screenshot"
    shoot_android "KR-REQ-15.19" "$(voice_address android "&voice_terms=unread")" \
        "kr-voice-android-15.19-no-terms.png" "Start a voice session" "could not read the managed" \
        --without "Start voice session" ||
        fail "Android no-terms screenshot"

    # The call screen, reached by pressing start on a host whose call reports no microphone.
    # A press the browser did not take leaves the start control where it was, and only then is it
    # pressed again; a press that was taken opens the call screen, which has no start control.
    pressed_into_call() {
        for _ in 1 2 3; do
            press_android "Start voice session" || return 1
            for _ in 1 2 3 4 5 6; do
                screen_has "No microphone available" && return 0
                sleep 2
            done
            screen_has "Start voice session" || return 1
        done
        return 1
    }
    local on_call=0
    if open_android "http://localhost:$port/blank.html" &&
        wait_for_android_without "Start a voice session" &&
        open_android "$(voice_address android "&voice_capture=unavailable")" &&
        wait_for_android "Start a voice session" && pressed_into_call; then
        capture_android "KR-REQ-15.36" "kr-voice-android-15.36-capture-unavailable.png" \
            "taken after the start control was pressed" \
            "No microphone available" "Nothing spoken while the microphone was not carrying" \
            --without "Start voice session" && on_call=1
    fi
    if [ "$on_call" != 1 ]; then
        unproved "KR-REQ-15.36 | the call screen on the Android emulator | UI Automator did not report the start control or the call screen, so no press could be checked"
    fi

    # The emulator's simulated call is a telephony state change, not a call on a handset. It is
    # recorded as what it is, and it is raised with the call screen open where a press reached it.
    say "raising the emulator's simulated incoming call"
    if "$adb_path" -s "$android_serial" emu gsm call 15555215554 >/dev/null 2>&1; then
        sleep 3
        "$adb_path" -s "$android_serial" exec-out screencap -p \
            >"$shots/kr-voice-android-15.35-incoming-call.png" || fail "Android incoming call screenshot"
        if "$adb_path" -s "$android_serial" emu gsm cancel 15555215554 >/dev/null 2>&1; then
            sleep 2
            proved "KR-REQ-15.35 | the emulator's simulated incoming call was raised and cancelled with the surface open | $desc"
        else
            fail "the simulated call would not cancel, and this emulator is left with it raised"
        fi
        unproved "KR-REQ-15.35 | audio focus loss to a real call | the emulator's telephony state change is not a call on a handset, and no call is connected to lose focus from"
    else
        unproved "KR-REQ-15.35 | the simulated incoming call | this emulator refused the telephony command"
    fi

    "$adb_path" -s "$android_serial" shell rm -f /sdcard/kr-voice-ui.xml >/dev/null 2>&1 || true

    unproved "KR-REQ-15.34 | audio from the foreground service after a screen lock | an emulator does not qualify a foreground microphone service; the device leg is the operator gate"
    return 0
}

# ---- Desktop -----------------------------------------------------------------------------------

run_desktop() {
    say "capturing the desktop voice screens"
    ocr_ready || {
        fail "no text recognition that passed its own checks, so no desktop screenshot can be checked"
        return 0
    }
    # The surface assertions take the screenshots, each once the page carries every one of its words
    # and none of the words after `--without`, hidden elements included, and only while the page
    # stands still, by the one rule every picture follows. Each is then read here with the same text
    # recognition as the phones' screenshots: its PROVED line is made only of the words read in the
    # image, and of the words neither the page nor the image carried. The screenshots are of the
    # whole page.
    local where='desktop window, headless Chromium, 1280x800'
    node --experimental-strip-types "$companion/test/voice/assert-voice-surface.ts" --desktop-shots \
        "http://localhost:$port" "$shots" >"$artefacts/desktop.log" 2>&1 ||
        { fail "desktop screenshots; see $artefacts/desktop.log"; return 0; }
    local kind row name how seen unseen wanted unwanted words
    while IFS=$'\t' read -r kind row name how seen unseen; do
        [ "$kind" = shot ] || continue
        wanted=()
        unwanted=()
        IFS='|' read -r -a wanted <<<"$seen"
        if [ -n "$unseen" ]; then IFS='|' read -r -a unwanted <<<"$unseen"; fi
        words=("${wanted[@]}")
        if [ "${#unwanted[@]}" -gt 0 ]; then words+=(--without "${unwanted[@]}"); fi
        if image_shows "$shots/$name" "${wanted[@]}" &&
            image_lacks "$shots/$name" ${unwanted[@]+"${unwanted[@]}"}; then
            proved "$row | the $name screenshot, $how, $(words_clause "${words[@]}") | $where"
        else
            fail "the desktop screenshot $shots/$name never $(words_clause "${words[@]}")"
        fi
    done <"$artefacts/desktop.log"
    say "desktop screenshots under $shots"
    return 0
}

# ---- Execution ---------------------------------------------------------------------------------

if [ "$want" = reader ]; then
    say "checking the text reader on the pictures kept for it"
    ocr_ready || fail "the text reader did not pass its own checks"
else
    run_assertions
fi

platform_missing=0
case "$want" in
    ios) run_ios || platform_missing=1 ;;
    android) run_android || platform_missing=1 ;;
    desktop) run_desktop || platform_missing=1 ;;
    all)
        run_desktop || platform_missing=1
        run_ios || platform_missing=1
        # Never a second device while the first is still up.
        if [ "$ios_booted_here" = 1 ]; then
            say "the simulator is still running, so no emulator is started"
            missing_platforms+=("android: not started while this run's simulator was still running")
            platform_missing=1
        else
            run_android || platform_missing=1
        fi
        ;;
esac

if [ "$want" = reader ]; then
    say "text reader check only: no platform was qualified and no row was tried"
else
{
    printf '\n'
    printf '================================================================================\n'
    printf 'Voice client qualification, %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    printf '================================================================================\n'
    printf '\nPROVED by this run (row | clause | where):\n'
    if [ "${#proved_lines[@]}" -eq 0 ]; then
        printf '  nothing\n'
    else
        printf '  %s\n' "${proved_lines[@]}"
    fi
    printf '\nNOT PROVED by this run (row | clause | why):\n'
    if [ "${#unproved_lines[@]}" -eq 0 ]; then
        printf '  nothing outstanding\n'
    else
        printf '  %s\n' "${unproved_lines[@]}"
    fi
    if [ "${#missing_platforms[@]}" -ne 0 ]; then
        printf '\nPlatforms not available here:\n'
        printf '  %s\n' "${missing_platforms[@]}"
    fi
    printf '\nScreenshots: %s\nArtefacts:   %s\n' "$shots" "$artefacts"
    printf '================================================================================\n'
} | tee -a "${log:?}"
fi # [ "$want" = reader ]

if [ "$failures" -ne 0 ]; then
    say "$failures check(s) failed"
    exit 2
fi
if [ "$platform_missing" -ne 0 ]; then
    say "a requested platform was not available"
    exit 3
fi
say "run complete"

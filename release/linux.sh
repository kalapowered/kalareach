#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# How the static programs for Linux are linked, for release.sh and for the tests that build as it does.

# The C library is the one that comes with rustc, linked by rust-lld. Zig compiles the C in the
# program, but the library it would link brings a malloc of its own from 0.16 on, which never gave
# memory back while a program printed. release/test/memory.sh checks that it stays that way.
# shellcheck disable=SC2034
LINUX_RUSTFLAGS='-C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes'

# The tests of updates build a dozen versions, and how small the program is doesn't matter there. So
# they leave out what makes one build take minutes.
# shellcheck disable=SC2034
QUICK_BUILD='CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16'

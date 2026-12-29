#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# How the static programs for Linux are linked, for release.sh and for the tests that build as it does.

# The C library is the one that comes with rustc, linked by rust-lld. Zig compiles the C in the
# program, but the library it would link brings a malloc of its own from 0.16 on, which never gave
# memory back while a program printed. release/test/memory.sh checks that it stays that way.
# shellcheck disable=SC2034
LINUX_RUSTFLAGS='-C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes'

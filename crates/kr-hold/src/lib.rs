// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The holder: one small process per session that owns the terminal. See `docs/architecture.md`.
//!
//! A holder can never be updated while it runs, so every later `kr` has to work with it. That is why
//! this is a crate of its own with few dependencies, threads instead of an async runtime, and
//! messages that only ever get additions.

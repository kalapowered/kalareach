// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Everything that makes a build KalaReach's own. See `TRADEMARKS.md`.

pub const NAME: &str = "KalaReach";

pub const SITE: &str = "https://reach.kala.to";

/// Paired phones and machines keep this name for good, so it can never change.
pub const RELAY: &str = "https://relay.reach.kala.to";

/// Introduces phones to machines and passes pushes on.
pub const API: &str = "https://reach.kala.to/api/v1";

/// Signed updates.
pub const DOWNLOADS: &str = "https://reach.kala.to/dl";

/// What a pairing QR code holds, with the code after it. Only our app opens it. A web address would
/// show the code to our web server when somebody scans it without the app.
pub const PAIR_LINK: &str = "kalareach:";

pub const INSTALL: &str = "curl -fsSL https://reach.kala.to/install | sh";

// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Everything that makes a build KalaReach's own. See `TRADEMARKS.md`.

pub const NAME: &str = "KalaReach";

/// Who makes it, as the program files say.
pub const COMPANY: &str = "Kala Holdings Inc.";

pub const SITE: &str = "https://reach.kala.to";

/// Where all plugins are, with the guide for whoever writes one.
pub const PLUGINS: &str = "https://github.com/kalapowered/kalareach-plugins";

/// What connects a phone to a computer that it can't reach directly. A computer is on the first one
/// that answers. Installed apps and computers keep these names, so a name is never taken back.
pub const RELAYS: [&str; 2] = ["https://relay.reach.kala.to", "https://relay2.reach.kala.to"];

/// Introduces phones to machines and passes pushes on.
pub const API: &str = "https://reach.kala.to/api/v1";

/// Signed updates.
pub const DOWNLOADS: &str = "https://reach.kala.to/dl";

/// An update is taken only when one of these keys signed it. The second is a spare. Ed25519, as
/// hex.
pub const RELEASE_KEYS: [&str; 2] = [
    "2f3759c1f8d2845005e4ce0bdfc8f4b0db5cf5f9b6f3dfdd956c0aad573e20ea",
    "0a2da7590f96eb2e19ed53ed1e40871780ba162e8a665fcc458acf92072a6434",
];

/// What a pairing QR code holds, with the code after it. Only our app opens it. A web address would
/// show the code to our web server when somebody scans it without the app.
pub const PAIR_LINK: &str = "kalareach:";

/// The name that launchd and systemd know the background part by.
pub const SERVICE: &str = "to.kala.reach";

pub const INSTALL: &str = "curl -fsSL https://reach.kala.to/install | sh";

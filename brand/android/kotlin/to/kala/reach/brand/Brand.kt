// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The name and the addresses that make a build KalaReach's own, as in `brand/src/lib.rs`.
// The mark, the icon and the wordmark font are in `res/` beside this file. See `TRADEMARKS.md`.

package to.kala.reach.brand

object Brand {
    /** The wordmark is drawn in two colours, split here. */
    const val WORD_START = "Kala"
    const val WORD_END = "Reach"

    const val INSTALL_UNIX = "curl -fsSL https://reach.kala.to/install | sh"
    const val INSTALL_WGET = "wget -qO- https://reach.kala.to/install | sh"
    const val INSTALL_WINDOWS = "irm https://reach.kala.to/install.ps1 | iex"
    const val PAIR_SCHEME = "kalareach"

    const val PRIVACY = "https://reach.kala.to/privacy"
    const val SUPPORT = "https://reach.kala.to/support"
    const val SOURCE = "https://github.com/kalapowered/kalareach"
}

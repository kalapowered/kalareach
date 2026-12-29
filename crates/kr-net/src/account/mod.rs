// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Accounts, as `kr` and the apps' core both use them: our server, what phones sign, and two
//! devices comparing digits. `docs/accounts.md` has the rules.

mod api;
mod join;
mod signed;
mod when;

pub use api::{AccountError, Accounts, Answer, CanGetIn, Listed, Listing, SignedIn};
pub use join::{Comparison, JoinError, Me, Stream, answer, ask_to_look, dial, show_grant};
pub use signed::{
    CLOCKS, GRANT_LIFE, grant_is_signed, grant_is_sound, removal_is_signed, sign_grant,
    sign_removal,
};

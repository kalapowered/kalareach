//! The pictures a host lists for a session, as the page is told.

use kr_protocol::transfer::SessionImagesResult;
use serde::Serialize;

/// What a read of a session's picture list came to, as the page is told.
///
/// The answer holds thumbnails of the person's pictures, so it has no `Debug` that shows them.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionImagesAnswer {
    /// The host listed one page.
    Served {
        /// The page, as the host listed it.
        list: SessionImagesResult,
    },
    /// The host is of a release that does not list a session's pictures.
    NotServed,
}

impl std::fmt::Debug for SessionImagesAnswer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Served { .. } => formatter.write_str("Served(..)"),
            Self::NotServed => formatter.write_str("NotServed"),
        }
    }
}

impl From<kr_client::SessionImagesRead> for SessionImagesAnswer {
    fn from(read: kr_client::SessionImagesRead) -> Self {
        match read {
            kr_client::SessionImagesRead::Served(list) => Self::Served { list },
            kr_client::SessionImagesRead::NotServed => Self::NotServed,
        }
    }
}

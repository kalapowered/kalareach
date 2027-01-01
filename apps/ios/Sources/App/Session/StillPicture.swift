// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import UniformTypeIdentifiers

/// The picture among the kinds that the library offers for a photo. A Live Photo offers its bundle
/// first, with a film and the place in it, and only then the picture that is meant.
func stillPicture(in types: [UTType]) -> UTType? {
    types.first { $0.conforms(to: .image) }
}

/// A screenshot and a GIF. Any other kind, known or not, can name a place, and be one that no agent reads.
func goesAsItIs(_ type: UTType?) -> Bool {
    type == .png || type == .gif
}

// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import SwiftUI

/// Two things on one line while both fit at their full width. When they don't, as with large text or
/// a long name, the second goes below the first, and the first has the whole width.
struct Beside<First: View, Second: View>: View {
    var alignment = VerticalAlignment.firstTextBaseline
    var spacing = Space.xs
    @ViewBuilder var first: First
    @ViewBuilder var second: Second

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: alignment, spacing: 0) {
                // The first takes what is left, the second stays whole.
                first.layoutPriority(1)
                Spacer(minLength: spacing)
                second.fixedSize()
            }
            VStack(alignment: .leading, spacing: Space.xxs) {
                first
                second
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

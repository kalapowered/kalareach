// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where something goes on past an edge, it fades out there instead of being cut.

import SwiftUI

extension View {
    /// What stands at the bottom of a page gets a band of its own, down to the screen's edge: a row
    /// fades out above it and never shows through or beside it, and the end of the list scrolls clear.
    func bottomBand() -> some View {
        padding(.top, 24)
            .background {
                VStack(spacing: 0) {
                    LinearGradient(colors: [Color.ground.opacity(0), Color.ground], startPoint: .top, endPoint: .bottom)
                        .frame(height: 24)
                    Color.ground
                }
                .ignoresSafeArea()
            }
    }

    /// For a row that scrolls sideways: its far end fades while there is more of it.
    func fadingEnd() -> some View { modifier(FadingEnd()) }
}

private struct FadingEnd: ViewModifier {
    @State private var more = false

    func body(content: Content) -> some View {
        content
            .onScrollGeometryChange(for: Bool.self) { row in
                row.visibleRect.maxX < row.contentSize.width + row.contentInsets.trailing - 1
            } action: { _, goesOn in
                more = goesOn
            }
            .mask {
                HStack(spacing: 0) {
                    Color.black
                    LinearGradient(colors: [.black, more ? .clear : .black], startPoint: .leading, endPoint: .trailing)
                        .frame(width: 24)
                }
                .ignoresSafeArea()
            }
    }
}

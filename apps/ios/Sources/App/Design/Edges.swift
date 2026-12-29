// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where something goes on past an edge, it fades out there instead of being cut.

import SwiftUI

extension View {
    /// What stands at the bottom of a page gets a band of its own, down to the screen's edge: a row
    /// fades out above it and never shows through or beside it, and the end of the list scrolls clear.
    func bottomBand(_ ground: Color = .ground) -> some View {
        padding(.top, 24)
            .background {
                VStack(spacing: 0) {
                    LinearGradient(colors: [ground.opacity(0), ground], startPoint: .top, endPoint: .bottom)
                        .frame(height: 24)
                    ground
                }
                .ignoresSafeArea()
            }
    }

    /// For what scrolls: an edge fades while there is more past it.
    func fadingEdges() -> some View { modifier(FadingEdges()) }
}

private struct FadingEdges: ViewModifier {
    @State private var more: Edge.Set = []

    func body(content: Content) -> some View {
        content
            .onScrollGeometryChange(for: Edge.Set.self) { scroll in
                var more: Edge.Set = []
                let tall = scroll.contentSize.height > scroll.containerSize.height + 1
                if tall, scroll.visibleRect.minY > 1 { more.insert(.top) }
                if tall, scroll.visibleRect.maxY < scroll.contentSize.height - 1 { more.insert(.bottom) }
                if scroll.visibleRect.maxX < scroll.contentSize.width + scroll.contentInsets.trailing - 1 {
                    more.insert(.trailing)
                }
                return more
            } action: { _, now in
                more = now
            }
            .mask {
                VStack(spacing: 0) {
                    fade(.top, from: .bottom, to: .top)
                    Color.black
                    fade(.bottom, from: .top, to: .bottom)
                }
                .ignoresSafeArea()
            }
            .mask {
                HStack(spacing: 0) {
                    Color.black
                    fade(.trailing, from: .leading, to: .trailing)
                        .frame(width: 24)
                }
                .ignoresSafeArea()
            }
    }

    /// Nothing to fade where nothing is past the edge.
    private func fade(_ edge: Edge.Set, from: UnitPoint, to: UnitPoint) -> some View {
        LinearGradient(colors: [.black, more.contains(edge) ? .clear : .black], startPoint: from, endPoint: to)
            .frame(height: edge == .trailing ? nil : more.contains(edge) ? 24 : 0)
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where something goes on past an edge, it fades out there instead of being cut. And the corner that an
// iPad's window takes for itself.

import SwiftUI

/// An iPad shows the app in a window, and that window's own buttons stand in its top left corner, over
/// whatever the app has there. An iPhone has none, and nothing may move for them there. The idiom says
/// "phone" on both.
@MainActor enum WindowButtons {
    static let there = UIDevice.current.model == "iPad"
}

extension View {
    /// For a row at the top of a page: it begins beside the window's buttons.
    @ViewBuilder func besideWindowButtons() -> some View {
        if WindowButtons.there { containerCornerOffset(.leading, sizeToFit: true) } else { self }
    }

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

    /// For the buttons inside a row that fades at its ends: where the fade hides one, it takes no tap. A
    /// finger that misses what stands beside the row would press it. The cover is part of what scrolls, so
    /// that a swipe which begins on it still scrolls.
    func hiddenEndsTakeNoTap() -> some View {
        overlay {
            GeometryReader { @Sendable row in
                if let seen = row.bounds(of: .scrollView(axis: .horizontal)) {
                    if seen.minX > 1 { EndCover().offset(x: seen.minX) }
                    if seen.maxX < row.size.width - 1 { EndCover().offset(x: seen.maxX - EndCover.width) }
                }
            }
        }
    }
}

private struct EndCover: View {
    /// The outer half of the fade.
    nonisolated static let width: CGFloat = 22

    nonisolated init() {}

    var body: some View {
        Color.clear
            .frame(width: Self.width)
            .contentShape(Rectangle())
            .onTapGesture {}
            .accessibilityHidden(true)
    }
}

private struct FadingEdges: ViewModifier {
    @State private var more: Edge.Set = []

    func body(content: Content) -> some View {
        content
            .onScrollGeometryChange(for: Edge.Set.self) { @Sendable scroll in
                var more: Edge.Set = []
                let tall = scroll.contentSize.height > scroll.containerSize.height + 1
                if tall, scroll.visibleRect.minY > 1 { more.insert(.top) }
                if tall, scroll.visibleRect.maxY < scroll.contentSize.height - 1 { more.insert(.bottom) }
                if scroll.visibleRect.minX > 1 - scroll.contentInsets.leading { more.insert(.leading) }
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
                    fade(.leading, from: .trailing, to: .leading)
                    Color.black
                    fade(.trailing, from: .leading, to: .trailing)
                }
                .ignoresSafeArea()
            }
    }

    /// Nothing to fade where nothing is past the edge. Sideways it is long, so that half a button or
    /// half a word dissolves and is not left as a sliver.
    private func fade(_ edge: Edge.Set, from: UnitPoint, to: UnitPoint) -> some View {
        let room: CGFloat = more.contains(edge) ? edge == .top || edge == .bottom ? 24 : 44 : 0
        return LinearGradient(colors: [.black, .clear], startPoint: from, endPoint: to)
            .frame(width: edge == .top || edge == .bottom ? nil : room,
                   height: edge == .top || edge == .bottom ? room : nil)
    }
}

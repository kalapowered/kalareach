// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The door: one amber leaf means "needs you", with the light that falls from it. And the one state
// signal that every session row carries.

import SwiftUI

/// A door leaf seen slightly open.
struct Leaf: Shape {
    func path(in r: CGRect) -> Path {
        var p = Path()
        p.move(to: CGPoint(x: r.minX, y: r.minY))
        p.addLine(to: CGPoint(x: r.maxX, y: r.minY + r.height * 0.14))
        p.addLine(to: CGPoint(x: r.maxX, y: r.minY + r.height * 0.86))
        p.addLine(to: CGPoint(x: r.minX, y: r.maxY))
        p.closeSubpath()
        return p
    }
}

/// Light on the floor below the leaf. It stays in the gutter and never crosses text.
struct Beam: View {
    private struct Spill: Shape {
        func path(in r: CGRect) -> Path {
            var p = Path()
            p.move(to: CGPoint(x: r.midX - r.width * 0.09, y: r.minY + 2))
            p.addLine(to: CGPoint(x: r.midX + r.width * 0.09, y: r.minY))
            p.addLine(to: CGPoint(x: r.maxX, y: r.maxY))
            p.addLine(to: CGPoint(x: r.minX, y: r.maxY))
            p.closeSubpath()
            return p
        }
    }
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        Spill()
            .fill(LinearGradient(
                colors: [Color.amber.opacity(scheme == .dark ? 0.30 : 0.52), Color.amber.opacity(0)],
                startPoint: .top, endPoint: .bottom))
            .frame(width: 32)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
    }
}

/// The faint amber wash behind a row or a card that waits for an answer.
struct NeedsWash: View {
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let strong = scheme == .dark ? 0.06 : 0.15
        LinearGradient(
            colors: [Color.amber.opacity(strong), Color.amber.opacity(strong * 0.35)],
            startPoint: .leading, endPoint: .trailing)
    }
}

enum Signal: Equatable {
    case needsYou, working, finished, failed, idle, offline

    var spoken: String {
        switch self {
        case .needsYou: "Needs you"
        case .working: "Working"
        case .finished: "Finished"
        case .failed: "Failed"
        case .idle: "Idle"
        case .offline: "Offline"
        }
    }
}

struct SignalView: View {
    let signal: Signal
    @ScaledMetric(relativeTo: .body) private var scale: CGFloat = 1

    var body: some View {
        let k = min(scale, 1.6)
        Group {
            switch signal {
            case .needsYou:
                Leaf().fill(Color.amberLeaf).frame(width: 6 * k, height: 19 * k)
            case .working:
                Ring().frame(width: 12 * k, height: 12 * k)
            case .finished:
                Image(systemName: "checkmark").font(.system(size: 12 * k, weight: .bold))
                    .foregroundStyle(Color.sage)
            case .failed:
                Image(systemName: "xmark").font(.system(size: 12 * k, weight: .bold))
                    .foregroundStyle(Color.danger)
            case .idle:
                Circle().strokeBorder(Color.inkThird, lineWidth: 1.5).frame(width: 9 * k, height: 9 * k)
            case .offline:
                Image(systemName: "moon").font(.system(size: 11 * k)).foregroundStyle(Color.inkThird)
            }
        }
        .frame(width: 20 * k, height: 22 * k)
        .accessibilityElement()
        .accessibilityLabel(signal.spoken)
    }
}

/// An open ring that turns while something works. Still for people who asked for less motion.
struct Ring: View {
    @Environment(\.accessibilityReduceMotion) private var reduce
    @State private var turned = false

    var body: some View {
        Circle()
            .trim(from: 0, to: 0.72)
            .stroke(Color.sage, style: StrokeStyle(lineWidth: 1.8, lineCap: .round))
            .rotationEffect(.degrees(turned ? 360 : 0))
            .onAppear {
                guard !reduce else { return }
                withAnimation(.linear(duration: 0.9).repeatForever(autoreverses: false)) { turned = true }
            }
    }
}

/// The wordmark: the door mark and "KalaReach" in the brand font.
struct Wordmark: View {
    var size: CGFloat = 21

    var body: some View {
        HStack(spacing: size * 0.38) {
            DoorMark().frame(width: size * 0.95, height: size * 1.05)
            Text("\(Text(Brand.wordStart).foregroundStyle(Color.ink))\(Text(Brand.wordEnd).foregroundStyle(Color.sage))")
                .font(.custom(Brand.wordmarkFont, size: size, relativeTo: .title3))
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Brand.name)
    }
}

struct DoorMark: View {
    var body: some View {
        ZStack {
            Image("MarkFrame").resizable().scaledToFit().foregroundStyle(Color.ink)
            Image("MarkLeaf").resizable().scaledToFit()
            Image("MarkChevron").resizable().scaledToFit()
        }
        .accessibilityHidden(true)
    }
}

/// The open door with its light on the floor. It opens once, when the app is new.
struct DoorScene: View {
    var animated = true
    @Environment(\.accessibilityReduceMotion) private var reduce
    @Environment(\.colorScheme) private var scheme
    @State private var open = false

    // The mark sits in a wider scene so that its light has room to fall.
    private let mark = CGSize(width: 1688, height: 1862)
    private let scene = CGRect(x: -1358, y: -170, width: 4404, height: 2979)

    var body: some View {
        GeometryReader { geo in
            let k = min(geo.size.width / scene.width, geo.size.height / scene.height)
            let origin = CGPoint(
                x: (geo.size.width - scene.width * k) / 2 - scene.minX * k,
                y: (geo.size.height - scene.height * k) / 2 - scene.minY * k)
            let moves = animated && !reduce
            ZStack(alignment: .topLeading) {
                Light(origin: origin, k: k)
                    .fill(LinearGradient(
                        stops: [
                            .init(color: Color.amber.opacity(scheme == .dark ? 0.34 : 0.46), location: 0),
                            .init(color: Color.amber.opacity(0.14), location: 0.55),
                            .init(color: Color.amber.opacity(0), location: 1),
                        ],
                        startPoint: UnitPoint(x: 0.5, y: (origin.y + 1462 * k) / max(geo.size.height, 1)),
                        endPoint: UnitPoint(x: 0.5, y: (origin.y + 2800 * k) / max(geo.size.height, 1))))
                    .opacity(open ? 1 : 0)
                    .animation(moves ? .easeOut(duration: 1.2).delay(0.42) : Motion.reduced, value: open)
                part("MarkFrame", origin: origin, k: k)
                    .foregroundStyle(Color.ink)
                    .opacity(open ? 1 : 0)
                    .animation(moves ? .easeOut(duration: 0.36) : Motion.reduced, value: open)
                part("MarkLeaf", origin: origin, k: k)
                    .scaleEffect(x: open || !moves ? 1 : 0.001, anchor: UnitPoint(
                        x: (origin.x + 818 * k) / max(geo.size.width, 1), y: 0.5))
                    .opacity(open ? 1 : 0)
                    .animation(moves ? .timingCurve(0.23, 1, 0.32, 1, duration: 0.9).delay(0.22) : Motion.reduced, value: open)
                part("MarkChevron", origin: origin, k: k)
                    .offset(x: open || !moves ? 0 : 220 * k)
                    .opacity(open ? 1 : 0)
                    .animation(moves ? .timingCurve(0.23, 1, 0.32, 1, duration: 0.7).delay(0.52) : Motion.reduced, value: open)
            }
        }
        .aspectRatio(scene.width / scene.height, contentMode: .fit)
        .onAppear { open = true }
        .accessibilityElement()
        .accessibilityLabel("An open door that forms a K")
    }

    private func part(_ name: String, origin: CGPoint, k: CGFloat) -> some View {
        Image(name)
            .resizable()
            .frame(width: mark.width * k, height: mark.height * k)
            .offset(x: origin.x, y: origin.y)
    }

    private struct Light: Shape {
        let origin: CGPoint
        let k: CGFloat
        func path(in _: CGRect) -> Path {
            var p = Path()
            let points = [(250.0, 1570.0), (818, 1462), (2480, 2800), (-350, 2800)]
            for (i, point) in points.enumerated() {
                let at = CGPoint(x: origin.x + point.0 * k, y: origin.y + point.1 * k)
                if i == 0 { p.move(to: at) } else { p.addLine(to: at) }
            }
            p.closeSubpath()
            return p
        }
    }
}

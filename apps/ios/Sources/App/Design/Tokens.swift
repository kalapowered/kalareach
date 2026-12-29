// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every colour, size and motion of the app. Screens use these names and nothing else, so the look
// changes here.

import SwiftUI

extension Color {
    fileprivate init(_ light: UInt32, _ dark: UInt32, lightAlpha: Double = 1, darkAlpha: Double = 1) {
        self.init(uiColor: UIColor { traits in
            let isDark = traits.userInterfaceStyle == .dark
            let hex = isDark ? dark : light
            return UIColor(
                red: CGFloat((hex >> 16) & 0xFF) / 255, green: CGFloat((hex >> 8) & 0xFF) / 255,
                blue: CGFloat(hex & 0xFF) / 255, alpha: isDark ? darkAlpha : lightAlpha)
        })
    }

    // Surfaces
    static let ground = Color(0xFAFAF8, 0x09141A)
    static let fill = Color(0xF0EFEB, 0x132229)
    static let fillStrong = Color(0xE6E4DF, 0x1C2E37)
    static let surface = Color(0xFFFFFF, 0x14242C)
    static let sheet = Color(0xFAFAF8, 0x101E25)
    static let line = Color(0xD8D5CF, 0x2A3D46)
    static let lineSoft = Color(0xE4E2DC, 0x1C2C34)
    static let segmentOn = Color(0xFFFFFF, 0x2C424C)
    // The system keyboard's own, for the row of digits that sits on it.
    static let keyTray = Color(0xE1E3E8, 0x1F2224)
    static let keyCap = Color(0xFFFFFF, 0x434647)

    // Text
    static let ink = Color(0x071217, 0xF2F1EE)
    static let inkSecond = Color(0x48515C, 0xB4BEC1)
    static let inkThird = Color(0x626874, 0x8F9CA1)

    // Sage is action and life.
    static let sage = Color(0x5E8A7A, 0x8FB4A8)
    static let sageText = Color(0x3B6656, 0x9DC4B7)
    static let sageFill = Color(0x44705F, 0x8FB4A8)
    static let onSage = Color(0xFFFFFF, 0x071217)
    static let sageTint = Color(0xE3EDE8, 0x17302C)

    // Amber only ever means "needs you". The leaf is brighter in the dark, where the wash is fainter.
    static let amber = Color(0xFDB333, 0xFDB333)
    static let amberLeaf = Color(0xFDB333, 0xFFC152)
    static let amberText = Color(0x875300, 0xFDC056)

    static let danger = Color(0xB03A2E, 0xF59186)
    static let ok = Color(0x2C6E4F, 0x80CBA4)

    // The dark block that holds a command, and the terminal itself.
    static let block = Color(0x0E1B22, 0x040B0E)
    static let blockText = Color(0xF2F1EE, 0xEDEFEC)
    static let blockDim = Color(0xA3B3B8, 0x8FA2A8)
    static let tty = Color(0xFDFDFC, 0x050D11)
    static let ttyText = Color(0x0E1B22, 0xE6EAE7)

    static let scrim = Color(0x071217, 0x000406, lightAlpha: 0.34, darkAlpha: 0.62)
}

extension ShapeStyle where Self == Color {
    static var ground: Color { Color.ground }
    static var fill: Color { Color.fill }
    static var fillStrong: Color { Color.fillStrong }
    static var ink: Color { Color.ink }
    static var inkSecond: Color { Color.inkSecond }
    static var inkThird: Color { Color.inkThird }
    static var sageText: Color { Color.sageText }
    static var amberText: Color { Color.amberText }
    static var danger: Color { Color.danger }
    static var ok: Color { Color.ok }
}

enum Space {
    static let xxs: CGFloat = 4
    static let xs: CGFloat = 8
    static let s: CGFloat = 12
    static let m: CGFloat = 16
    /// The margin of every page.
    static let page: CGFloat = 20
    static let l: CGFloat = 24
    static let xl: CGFloat = 32
    /// The gutter of a session row, where its one state signal sits.
    static let gutter: CGFloat = 48
}

enum Radius {
    static let small: CGFloat = 12
    static let block: CGFloat = 16
    static let card: CGFloat = 18
    static let bubble: CGFloat = 20
    static let sheet: CGFloat = 36
}

/// Text styles, so that Dynamic Type works everywhere.
enum Type {
    static let pageTitle = Font.largeTitle.weight(.bold)
    static let askTitle = Font.title.weight(.bold)
    static let machineName = Font.title2.weight(.bold)
    static let body = Font.body
    static let name = Font.body.weight(.semibold)
    static let button = Font.body.weight(.semibold)
    static let second = Font.subheadline
    static let secondStrong = Font.subheadline.weight(.semibold)
    static let note = Font.footnote
    static let noteStrong = Font.footnote.weight(.semibold)
    static let small = Font.caption

    static let mono = Font.system(.subheadline, design: .monospaced)
    static let monoNote = Font.system(.footnote, design: .monospaced)
    static let monoSmall = Font.system(.caption, design: .monospaced)
}

/// Motion starts at once, settles without bounce, and can be interrupted.
enum Motion {
    static let press = Animation.timingCurve(0.23, 1, 0.32, 1, duration: 0.14)
    static let quick = Animation.timingCurve(0.23, 1, 0.32, 1, duration: 0.22)
    static let sheetOpen = Animation.spring(response: 0.42, dampingFraction: 0.92)
    static let sheetClose = Animation.spring(response: 0.32, dampingFraction: 1)
    static let fade = Animation.easeOut(duration: 0.14)
    static let reduced = Animation.easeInOut(duration: 0.2)

    /// Movement becomes a cross-fade for people who asked for less motion.
    static func either(_ animation: Animation, reduce: Bool) -> Animation { reduce ? reduced : animation }
}

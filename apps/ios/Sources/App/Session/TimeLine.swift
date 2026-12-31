// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The quiet line above a row of the conversation: when what follows began, or where the person stopped.

import SwiftUI

struct TimeLine: View {
    enum Says: Equatable {
        case time(UInt64)
        case new(since: Date)
    }

    let says: Says
    /// The day that the page was last opened on: "23:50" is "Yesterday 23:50" the next morning.
    let today: Date

    var body: some View {
        Text(words)
            .font(Type.note)
            .foregroundStyle(isNew ? .sageText : .inkThird)
            .multilineTextAlignment(.center)
            .frame(maxWidth: .infinity)
            // It belongs to what follows.
            .padding(.top, 10)
            .padding(.bottom, -Space.xxs)
            .accessibilityAddTraits(isNew ? .isHeader : [])
    }

    private var isNew: Bool { if case .new = says { true } else { false } }

    private var words: String {
        switch says {
        case .time(let began): Words.moment(began.date, today: today)
        case .new(let seen): "New since \(Words.moment(seen, today: today, inside: true))"
        }
    }
}

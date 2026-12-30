// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Long words, broken into the lines of the screen. Only the lines in sight are drawn: what a picture of all
// of them takes grows with the size of the text, and iOS gives a card little memory.

import CoreText
import SwiftUI

struct LongText: View {
    /// One line of the screen.
    struct Row {
        let text: String
        var mark = ""
        var ink = Color.ink
        var paint = Color.clear
    }

    let rows: [Row]
    let font: UIFont
    /// The room in front of each line, for a plus or a minus.
    var edge: CGFloat = 0
    /// All of it at once, for somebody who listens.
    let spoken: String

    var body: some View {
        LazyVStack(alignment: .leading, spacing: 0) {
            ForEach(rows.indices, id: \.self) { index in
                let row = rows[index]
                HStack(spacing: 0) {
                    Text(row.mark)
                        .foregroundStyle(row.mark == "+" ? Color.ok : Color.danger)
                        .padding(.leading, edge > 0 ? Space.xs : 0)
                        .frame(width: edge, alignment: .leading)
                    // Broken already, so it never breaks or ends in dots here.
                    Text(row.text).foregroundStyle(row.ink).lineLimit(1).fixedSize()
                }
                .frame(maxWidth: .infinity, minHeight: Self.height(font), maxHeight: Self.height(font), alignment: .leading)
                .background(row.paint, in: Rectangle())
            }
        }
        .font(Font(font))
        // Exact before a line is drawn: where the end is decides about Allow.
        .frame(height: CGFloat(rows.count) * Self.height(font), alignment: .top)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(spoken)
    }

    static func height(_ font: UIFont) -> CGFloat { (font.lineHeight * 1.1).rounded(.up) }

    static func edge(_ font: UIFont) -> CGFloat {
        Space.xs + ("+" as NSString).size(withAttributes: [.font: font]).width + 6
    }

    static func mono(_ style: UIFont.TextStyle) -> UIFont {
        let plain = UIFontDescriptor.preferredFontDescriptor(withTextStyle: style)
        return UIFont(descriptor: plain.withDesign(.monospaced) ?? plain, size: 0)
    }

    /// Where the system breaks these words at this width.
    static func broken(_ text: String, font: UIFont, width: CGFloat) -> [String] {
        let string = text as NSString
        let setter = CTTypesetterCreateWithAttributedString(NSAttributedString(string: text, attributes: [.font: font]))
        var lines: [String] = []
        var start = 0
        while start < string.length {
            let count = max(1, CTTypesetterSuggestLineBreak(setter, start, Double(max(width, 1))))
            // The spaces at a break hang over the edge there, however many they are. Drawn, they would
            // push the words out of sight.
            var line = Substring(string.substring(with: NSRange(location: start, length: count)))
            while line.last?.isWhitespace == true { line.removeLast() }
            lines.append(String(line))
            start += count
        }
        return lines
    }
}

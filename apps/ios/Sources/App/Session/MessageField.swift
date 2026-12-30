// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The text field of the bar. It grows with what is written and takes pasted pictures and files,
// which SwiftUI's own field can't.

import SwiftUI
import UniformTypeIdentifiers

struct MessageField: UIViewRepresentable {
    @Binding var text: String
    /// Where the cursor is, in UTF-16 units.
    @Binding var cursor: Int
    @Binding var focused: Bool
    let placeholder: String
    let mono: Bool
    let pasted: ([NSItemProvider]) -> Void

    private static let lines: CGFloat = 6

    func makeUIView(context: Context) -> PasteTextView {
        let view = PasteTextView()
        view.delegate = context.coordinator
        view.backgroundColor = .clear
        view.textContainerInset = UIEdgeInsets(top: 11, left: 0, bottom: 11, right: 0)
        view.textContainer.lineFragmentPadding = 0
        view.adjustsFontForContentSizeCategory = true
        view.accessibilityIdentifier = "message-field"
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        // A draft that comes back is typed on at its end.
        view.text = text
        view.selectedRange = NSRange(location: (text as NSString).length, length: 0)
        return view
    }

    func updateUIView(_ view: PasteTextView, context: Context) {
        context.coordinator.field = self
        view.pasted = pasted
        let base = UIFont.preferredFont(forTextStyle: mono ? .subheadline : .body)
        let font = mono
            ? UIFontMetrics(forTextStyle: .subheadline).scaledFont(
                for: .monospacedSystemFont(ofSize: 15, weight: .regular))
            : base
        if view.font != font { view.font = font }
        view.textColor = UIColor(Color.ink)
        view.tintColor = UIColor(Color.sage)
        let capitals: UITextAutocapitalizationType = mono ? .none : .sentences
        if view.autocapitalizationType != capitals {
            view.autocorrectionType = mono ? .no : .default
            view.autocapitalizationType = capitals
            view.smartQuotesType = mono ? .no : .default
            view.smartDashesType = mono ? .no : .default
            // An open keyboard keeps its old ways until it is told.
            if view.isFirstResponder { view.reloadInputViews() }
        }
        if view.placeholder.text != placeholder || view.placeholder.font != font {
            view.placeholder.text = placeholder
            view.placeholder.font = font
            // Its frame is measured in layout: without one, longer words keep the old width.
            view.setNeedsLayout()
        }
        view.accessibilityLabel = placeholder
        if view.text != text {
            view.text = text
            view.selectedRange = NSRange(location: min(cursor, (text as NSString).length), length: 0)
        }
        view.placeholder.isHidden = !text.isEmpty
        if focused, !view.isFirstResponder, view.window != nil {
            DispatchQueue.main.async { view.becomeFirstResponder() }
        } else if !focused, view.isFirstResponder {
            DispatchQueue.main.async { view.resignFirstResponder() }
        }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView view: PasteTextView, context: Context) -> CGSize? {
        let width = proposal.width ?? 200
        let fit = view.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude)).height
        let line = view.font?.lineHeight ?? 22
        let most = line * Self.lines + view.textContainerInset.top + view.textContainerInset.bottom
        view.isScrollEnabled = fit > most
        return CGSize(width: width, height: min(fit, most))
    }

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    final class Coordinator: NSObject, UITextViewDelegate {
        var field: MessageField
        init(_ field: MessageField) { self.field = field }

        func textViewDidChange(_ view: UITextView) {
            field.text = view.text
            field.cursor = view.selectedRange.location
        }
        func textViewDidChangeSelection(_ view: UITextView) {
            let location = view.selectedRange.location
            if field.cursor != location { DispatchQueue.main.async { self.field.cursor = location } }
        }
        func textViewDidBeginEditing(_ view: UITextView) {
            field.focused = true
            // The tap that brings up the keyboard leaves the cursor at the start of text that was
            // there before the field: a draft that came back is typed on at its end.
            DispatchQueue.main.async {
                guard view.selectedRange == NSRange() else { return }
                view.selectedRange = NSRange(location: (view.text as NSString).length, length: 0)
            }
        }
        func textViewDidEndEditing(_ view: UITextView) { field.focused = false }
    }
}

final class PasteTextView: UITextView {
    var pasted: ([NSItemProvider]) -> Void = { _ in }
    let placeholder = UILabel()

    override init(frame: CGRect, textContainer: NSTextContainer?) {
        super.init(frame: frame, textContainer: textContainer)
        placeholder.textColor = UIColor(Color.inkThird)
        placeholder.numberOfLines = 1
        placeholder.isAccessibilityElement = false
        addSubview(placeholder)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    override func layoutSubviews() {
        super.layoutSubviews()
        let size = placeholder.sizeThatFits(bounds.size)
        placeholder.frame = CGRect(x: 0, y: textContainerInset.top, width: min(size.width, bounds.width), height: size.height)
    }

    /// Pictures and files become attachments; text is pasted as usual. What a web page or a rich
    /// text app copies is text, though more comes with it, and so is a copied address.
    private var attachable: [NSItemProvider] {
        UIPasteboard.general.itemProviders.filter { provider in
            let has = { (type: UTType) in provider.hasItemConformingToTypeIdentifier(type.identifier) }
            return has(.image) || has(.fileURL)
                || !has(.plainText) && !has(.url)
                    && provider.registeredContentTypes.contains { !$0.conforms(to: .text) && $0.conforms(to: .data) }
        }
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        // What isn't text attaches. Counted only: a look at what it is may bring up iOS's question.
        if action == #selector(paste(_:)), UIPasteboard.general.numberOfItems > 0 { return true }
        return super.canPerformAction(action, withSender: sender)
    }

    override func paste(_ sender: Any?) {
        let files = attachable
        if files.isEmpty { super.paste(sender) } else { pasted(files) }
    }
}

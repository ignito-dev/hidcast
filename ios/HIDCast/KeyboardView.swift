import HIDCastCore
import SwiftUI
import UIKit

/// Keyboard page usages of the keys the key bar sends.
enum KeyUsage {
    static let enter: UInt8 = 0x28
    static let escape: UInt8 = 0x29
    static let backspace: UInt8 = 0x2A
    static let tab: UInt8 = 0x2B
    static let f1: UInt8 = 0x3A
    static let home: UInt8 = 0x4A
    static let pageUp: UInt8 = 0x4B
    static let delete: UInt8 = 0x4C
    static let end: UInt8 = 0x4D
    static let pageDown: UInt8 = 0x4E
    static let right: UInt8 = 0x4F
    static let left: UInt8 = 0x50
    static let down: UInt8 = 0x51
    static let up: UInt8 = 0x52
    static let leftCtrl: UInt8 = 0xE0
    static let leftShift: UInt8 = 0xE1
    static let leftAlt: UInt8 = 0xE2
    static let leftGui: UInt8 = 0xE3
}

/// The phone's own keyboard, typing on the target: an invisible text input
/// that passes on what the keyboard produces and keeps nothing. Everything
/// that would change the text on the way (autocorrect, smart quotes) is off.
struct KeyboardCatcher: UIViewRepresentable {
    /// The keyboard is up. Also set to `false` from here when iOS takes it away.
    @Binding var isOn: Bool
    let onText: (String) -> Void
    let onBackspace: () -> Void

    func makeUIView(context: Context) -> KeyInput {
        let v = KeyInput()
        update(v)
        return v
    }

    func updateUIView(_ v: KeyInput, context: Context) {
        update(v)
        let want = isOn
        // Not during the view update: becoming first responder changes the layout.
        DispatchQueue.main.async {
            if want, !v.isFirstResponder {
                _ = v.becomeFirstResponder()
            } else if !want, v.isFirstResponder {
                _ = v.resignFirstResponder()
            }
        }
    }

    static func dismantleUIView(_ v: KeyInput, coordinator: ()) {
        v.onResign = nil
        _ = v.resignFirstResponder()
    }

    private func update(_ v: KeyInput) {
        v.onText = onText
        v.onBackspace = onBackspace
        let isOn = $isOn
        v.onResign = {
            DispatchQueue.main.async {
                if isOn.wrappedValue {
                    isOn.wrappedValue = false
                }
            }
        }
    }

    final class KeyInput: UIView, UIKeyInput {
        var onText: ((String) -> Void)?
        var onBackspace: (() -> Void)?
        var onResign: (() -> Void)?

        override var canBecomeFirstResponder: Bool { true }

        override func resignFirstResponder() -> Bool {
            let done = super.resignFirstResponder()
            if done {
                onResign?()
            }
            return done
        }

        // Always "has text", so Backspace is reported every time.
        var hasText: Bool { true }
        func insertText(_ text: String) { onText?(text) }
        func deleteBackward() { onBackspace?() }

        var autocorrectionType: UITextAutocorrectionType = .no
        var autocapitalizationType: UITextAutocapitalizationType = .none
        var spellCheckingType: UITextSpellCheckingType = .no
        var smartQuotesType: UITextSmartQuotesType = .no
        var smartDashesType: UITextSmartDashesType = .no
        var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
        var inlinePredictionType: UITextInlinePredictionType = .no
    }
}

/// The keys the phone's keyboard doesn't have: Esc, Tab, the modifiers,
/// arrows, navigation and function keys. A modifier stays down on the
/// target until the next key (or click), so Ctrl then C is Ctrl+C.
struct KeyBar: View {
    /// The phone's keyboard is up.
    @Binding var keyboard: Bool
    @Environment(LinkModel.self) private var link

    var body: some View {
        HStack(spacing: 8) {
            Button {
                keyboard.toggle()
            } label: {
                Image(systemName: keyboard ? "keyboard.chevron.compact.down" : "keyboard").frame(width: 28, height: 20)
            }
            .accessibilityLabel(keyboard ? "Hide the keyboard" : "Keyboard")
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    key("Esc", KeyUsage.escape)
                    key("Tab", KeyUsage.tab)
                    ForEach(modifiers, id: \.1) { name, usage in
                        modifier(name, usage)
                    }
                    arrow("arrow.left", "Left", KeyUsage.left)
                    arrow("arrow.down", "Down", KeyUsage.down)
                    arrow("arrow.up", "Up", KeyUsage.up)
                    arrow("arrow.right", "Right", KeyUsage.right)
                    key("Del", KeyUsage.delete)
                    key("Home", KeyUsage.home)
                    key("End", KeyUsage.end)
                    key("PgUp", KeyUsage.pageUp)
                    key("PgDn", KeyUsage.pageDown)
                    ForEach(0..<12, id: \.self) { i in
                        key("F\(i + 1)", KeyUsage.f1 + UInt8(i))
                    }
                }
            }
        }
        .buttonStyle(.bordered)
        .buttonBorderShape(.capsule)
        .tint(.primary)
    }

    /// The modifier keys as the target's keyboard names them.
    private var modifiers: [(String, UInt8)] {
        switch link.os {
        case .macOs, .ios:
            [("Ctrl", KeyUsage.leftCtrl), ("Option", KeyUsage.leftAlt), ("Cmd", KeyUsage.leftGui), ("Shift", KeyUsage.leftShift)]
        case .linux:
            [("Ctrl", KeyUsage.leftCtrl), ("Alt", KeyUsage.leftAlt), ("Super", KeyUsage.leftGui), ("Shift", KeyUsage.leftShift)]
        default:
            [("Ctrl", KeyUsage.leftCtrl), ("Alt", KeyUsage.leftAlt), ("Win", KeyUsage.leftGui), ("Shift", KeyUsage.leftShift)]
        }
    }

    private func key(_ label: String, _ usage: UInt8) -> some View {
        Button(label) { link.tapKey(usage) }
    }

    private func arrow(_ symbol: String, _ label: String, _ usage: UInt8) -> some View {
        Button {
            link.tapKey(usage)
        } label: {
            Image(systemName: symbol).frame(width: 20, height: 20)
        }
        .accessibilityLabel(label)
    }

    /// Filled blue while it is held down on the target.
    @ViewBuilder
    private func modifier(_ label: String, _ usage: UInt8) -> some View {
        if link.heldModifiers.contains(usage) {
            Button(label) { link.toggleModifier(usage) }
                .buttonStyle(.borderedProminent)
                .tint(Theme.control)
                .accessibilityAddTraits(.isSelected)
        } else {
            Button(label) { link.toggleModifier(usage) }
        }
    }
}

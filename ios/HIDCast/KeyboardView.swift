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
        HStack(spacing: 0) {
            Button {
                keyboard.toggle()
            } label: {
                // Both symbols are always drawn and cross-fade. One that
                // appears anew (swapped in, or back from fully clear) is
                // put at its place of rest at once, and so leaves its key
                // while the key still moves with the keyboard.
                ZStack {
                    Image(systemName: "keyboard").opacity(keyboard ? 0.01 : 1)
                    Image(systemName: "keyboard.chevron.compact.down").opacity(keyboard ? 1 : 0.01)
                }
            }
            .accessibilityLabel(keyboard ? "Hide the keyboard" : "Keyboard")
            KeyScroller(pinned: .leading) {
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
        .buttonStyle(KeycapStyle())
    }

    /// The modifier keys as the target's keyboard names them.
    private var modifiers: [(String, UInt8)] {
        switch link.os {
        case .macOs, .ios:
            [("Shift", KeyUsage.leftShift), ("Ctrl", KeyUsage.leftCtrl), ("Option", KeyUsage.leftAlt), ("Cmd", KeyUsage.leftGui)]
        case .linux:
            [("Shift", KeyUsage.leftShift), ("Ctrl", KeyUsage.leftCtrl), ("Alt", KeyUsage.leftAlt), ("Super", KeyUsage.leftGui)]
        default:
            [("Shift", KeyUsage.leftShift), ("Ctrl", KeyUsage.leftCtrl), ("Alt", KeyUsage.leftAlt), ("Win", KeyUsage.leftGui)]
        }
    }

    private func key(_ label: String, _ usage: UInt8) -> some View {
        Button(label) { link.tapKey(usage) }
    }

    private func arrow(_ symbol: String, _ label: String, _ usage: UInt8) -> some View {
        Button {
            link.tapKey(usage)
        } label: {
            Image(systemName: symbol)
        }
        .accessibilityLabel(label)
    }

    /// Filled blue while it is held down on the target.
    private func modifier(_ label: String, _ usage: UInt8) -> some View {
        let held = link.heldModifiers.contains(usage)
        return Button(label) { link.toggleModifier(usage) }
            .buttonStyle(KeycapStyle(held: held))
            .accessibilityAddTraits(held ? .isSelected : [])
    }
}

/// A key as a key: a cap with a lower edge, that goes down under a finger
/// with a tick. All the keys on the control screen look like this.
struct KeycapStyle: ButtonStyle {
    /// Held down on the target: filled blue.
    var held = false

    func makeBody(configuration: Configuration) -> some View {
        Keycap(configuration: configuration, held: held)
    }

    private struct Keycap: View {
        let configuration: Configuration
        let held: Bool
        @Environment(\.isEnabled) private var isEnabled
        @Environment(\.colorScheme) private var scheme

        private static let face = Color(uiColor: UIColor { $0.userInterfaceStyle == .dark ? UIColor(white: 0.19, alpha: 1) : .white })
        private static let pressed = Color(uiColor: UIColor { $0.userInterfaceStyle == .dark ? UIColor(white: 0.30, alpha: 1) : UIColor(white: 0.80, alpha: 1) })

        var body: some View {
            let shape = RoundedRectangle(cornerRadius: 11, style: .continuous)
            let down = configuration.isPressed
            configuration.label
                .font(.subheadline.weight(.medium))
                .lineLimit(1)
                .padding(.horizontal, 12)
                .frame(minWidth: 46, minHeight: 42)
                .foregroundStyle(held ? Color.white : Color.primary)
                .background(held ? Theme.controlFill.opacity(down ? 0.8 : 1) : down ? Self.pressed : Self.face, in: shape)
                // The cap's lower edge, as on the phone's own keyboard.
                .background(shape.fill(Color.black.opacity(scheme == .dark ? 0.5 : 0.22)).offset(y: 1))
                .opacity(isEnabled ? 1 : 0.4)
                .contentShape(shape)
                .sensoryFeedback(.impact(weight: .light), trigger: down) { _, now in now }
        }
    }
}

/// A row of keys that scrolls sideways. It fades out at its ends, so a key
/// the edge cuts reads as "more this way".
struct KeyScroller<Content: View>: View {
    /// The side a fixed key stands on: the row keeps a key's gap from it.
    let pinned: HorizontalEdge
    @ViewBuilder var content: Content

    private var fade: CGFloat { 14 }

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                content
            }
            // Room for the fade at rest, and for the caps' lower edge.
            .padding(.horizontal, fade)
            .padding(.vertical, 2)
        }
        .mask {
            HStack(spacing: 0) {
                LinearGradient(colors: [.clear, .black], startPoint: .leading, endPoint: .trailing).frame(width: fade)
                Color.black
                LinearGradient(colors: [.black, .clear], startPoint: .leading, endPoint: .trailing).frame(width: fade)
            }
        }
        // The row's free end lines up with the page's margin.
        .padding(pinned == .leading ? .trailing : .leading, -fade)
    }
}

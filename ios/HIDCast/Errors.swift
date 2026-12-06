import Foundation
import HIDCastCore

extension HidcastError {
    /// The error as a sentence for the screen.
    var message: String {
        switch self {
        case .InvalidKey: "A receiver key is 64 letters and digits."
        case .NotActive: "The receiver isn't connected."
        case .NotAnInvite: "This QR code isn't a HIDCast pairing code."
        case .UnsupportedInvite: "This pairing code needs a newer version of HIDCast on this phone."
        case .BadCode: "The code is 8 letters and digits, like K7QM-3XRA."
        case .WrongCode: "The code doesn't match the QR code. Check it and try again."
        case .DamagedInvite: "The QR code is damaged. Show a new one on the computer."
        case let .Layout(message), let .Macro(message), let .Internal(message): Self.sentence(message)
        }
    }

    /// The core words its errors as fragments ("the code doesn't match").
    private static func sentence(_ s: String) -> String {
        guard let first = s.first else { return s }
        let text = first.uppercased() + s.dropFirst()
        return text.hasSuffix(".") ? text : text + "."
    }
}

/// An error as a sentence for the screen.
func errorText(_ error: Error) -> String {
    (error as? HidcastError)?.message ?? error.localizedDescription
}

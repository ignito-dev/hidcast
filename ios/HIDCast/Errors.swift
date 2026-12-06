import Foundation
import HIDCastCore

extension HidcastError {
    /// The error as a sentence for the screen.
    var message: String {
        switch self {
        case .InvalidKey: "A receiver key is 64 letters and digits."
        case .NotActive: "The receiver isn't connected."
        case .NotAnInvite: "This QR code isn't a HIDCast pairing code."
        case .UnsupportedInvite: "This pairing QR code is for another version of HIDCast. Update HIDCast on the phone and on the computer."
        case .DamagedInvite: "The QR code couldn't be read whole. Show it again on the computer."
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

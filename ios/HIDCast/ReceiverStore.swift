import Foundation
import HIDCastCore
import Observation
import Security

/// A receiver this phone holds the key for. The key itself is only in the
/// Keychain (`ReceiverStore.key(for:)`).
struct Receiver: Identifiable, Codable, Hashable {
    var devId: UInt64
    var name: String
    /// The keyboard layout the target computer is set to, by its short
    /// name ("en-GB"). `nil`: US English.
    var layoutName: String?

    var id: UInt64 { devId }
    var layout: KeyboardLayout {
        Self.layouts.first { HIDCastCore.layoutName(layout: $0) == layoutName } ?? .enUs
    }

    static let layouts: [KeyboardLayout] = [.enUs, .enGb, .enGbMac]

    static func title(_ layout: KeyboardLayout) -> String {
        switch layout {
        case .enUs: "US English"
        case .enGb: "UK English"
        case .enGbMac: "UK English (Mac)"
        }
    }
    var devIdHex: String { String(format: "%016llx", devId) }
}

/// A receiver's identity and key as typed or pasted by hand.
struct ReceiverKey: Equatable {
    var devId: UInt64
    var psk: Data

    enum ParseError: LocalizedError, Equatable {
        case devId
        case key(digits: Int)

        var errorDescription: String? {
            switch self {
            case .devId: "The receiver ID is 16 letters and digits (0–9, a–f)."
            case .key(let digits): "The key is 64 letters and digits (0–9, a–f); this has \(digits)."
            }
        }
    }

    /// `devId`: 16 hex digits. `key`: 64 hex digits. Spaces, colons and
    /// dashes are ignored, so a pasted `id:key` line in the ID field works
    /// too (leave the key field empty).
    static func parse(devId: String, key: String) throws -> ReceiverKey {
        var id = hexDigits(devId)
        var k = hexDigits(key)
        if k.isEmpty, id.count == 16 + 64 {
            k = String(id.dropFirst(16))
            id = String(id.prefix(16))
        }
        guard id.count == 16, let value = UInt64(id, radix: 16) else { throw ParseError.devId }
        guard k.count == 64, let psk = Data(hex: k) else { throw ParseError.key(digits: k.count) }
        return ReceiverKey(devId: value, psk: psk)
    }

    private static func hexDigits(_ s: String) -> String {
        s.lowercased().filter { $0.isHexDigit }
    }
}

extension Data {
    init?(hex: String) {
        guard hex.count % 2 == 0 else { return nil }
        var out = Data(capacity: hex.count / 2)
        var i = hex.startIndex
        while i < hex.endIndex {
            let j = hex.index(i, offsetBy: 2)
            guard let b = UInt8(hex[i..<j], radix: 16) else { return nil }
            out.append(b)
            i = j
        }
        self = out
    }
}

/// Known receivers. Names are in Application Support (not secret); keys are
/// in the Keychain, on this device only: never synced, never in a backup
/// that restores to another device.
@MainActor
@Observable
final class ReceiverStore {
    private(set) var receivers: [Receiver] = []
    /// Counts the saves: a receiver in use may just have got another key.
    private(set) var saves = 0

    private static let service = "hidcast.psk"
    private let fileURL: URL

    init() {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        fileURL = dir.appendingPathComponent("receivers.json")
        if let data = try? Data(contentsOf: fileURL), let list = try? JSONDecoder().decode([Receiver].self, from: data) {
            receivers = list
        }
        #if DEBUG
        addFromLaunchEnvironment()
        #endif
    }

    #if DEBUG
    /// Debug builds only: add a receiver handed over at launch from the Mac,
    /// to save typing 80 characters on the phone:
    ///
    ///   xcrun devicectl device process launch --device <phone> \
    ///     -e '{"HIDCAST_ADD_RECEIVER": "<id>:<key>", "HIDCAST_ADD_NAME": "Bench"}' dev.ignito.hidcast
    private func addFromLaunchEnvironment() {
        let env = ProcessInfo.processInfo.environment
        guard let text = env["HIDCAST_ADD_RECEIVER"], let key = try? ReceiverKey.parse(devId: text, key: "") else { return }
        try? save(key, name: env["HIDCAST_ADD_NAME"] ?? "Receiver")
    }
    #endif

    /// Add a receiver, or replace the key and name of one already known.
    func save(_ key: ReceiverKey, name: String) throws {
        try Self.storeKey(key.psk, account: Receiver(devId: key.devId, name: name).devIdHex)
        var r = Receiver(devId: key.devId, name: name)
        if let i = receivers.firstIndex(where: { $0.devId == key.devId }) {
            // A new key for a receiver already known: its settings stay.
            r.layoutName = receivers[i].layoutName
            receivers[i] = r
        } else {
            receivers.append(r)
        }
        saves += 1
        persist()
    }

    /// The receiver as it is saved now (a screen may hold an older copy).
    func current(_ r: Receiver) -> Receiver {
        receivers.first { $0.devId == r.devId } ?? r
    }

    /// The keyboard layout the receiver's target computer is set to.
    func setLayout(_ layout: KeyboardLayout, for r: Receiver) {
        guard let i = receivers.firstIndex(where: { $0.devId == r.devId }) else { return }
        receivers[i].layoutName = HIDCastCore.layoutName(layout: layout)
        persist()
    }

    func forget(_ r: Receiver) {
        SecItemDelete(Self.query(account: r.devIdHex) as CFDictionary)
        receivers.removeAll { $0.devId == r.devId }
        persist()
    }

    func key(for r: Receiver) -> Data? {
        var q = Self.query(account: r.devIdHex)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess else { return nil }
        return out as? Data
    }

    private func persist() {
        if let data = try? JSONEncoder().encode(receivers) {
            try? data.write(to: fileURL, options: .atomic)
        }
    }

    private static func query(account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecAttrSynchronizable as String: false,
        ]
    }

    private static func storeKey(_ psk: Data, account: String) throws {
        SecItemDelete(query(account: account) as CFDictionary)
        var q = query(account: account)
        q[kSecValueData as String] = psk
        q[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(q as CFDictionary, nil)
        guard status == errSecSuccess else { throw KeychainError(status: status) }
    }
}

struct KeychainError: LocalizedError {
    let status: OSStatus
    var errorDescription: String? {
        let text = SecCopyErrorMessageString(status, nil) as String? ?? "error \(status)"
        return "The key couldn't be saved to the Keychain: \(text)."
    }
}

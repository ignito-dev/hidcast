import AVFoundation
import HIDCastCore
import SwiftUI
import VisionKit

/// Add a receiver: scan the QR code the computer shows (its Settings, Pair
/// a phone…), type the code that follows it, name it. Typing the ID and key
/// by hand stays as a second way in.
struct AddReceiverView: View {
    @Environment(\.dismiss) private var dismiss
    @State private var path: [Step] = []

    enum Step: Hashable {
        /// The scanned QR text.
        case code(String)
        case manual
    }

    var body: some View {
        NavigationStack(path: $path) {
            ScanStep(scanning: path.isEmpty) { text in
                if path.isEmpty {
                    path = [.code(text)]
                }
            } manual: {
                path = [.manual]
            }
            .navigationTitle("Add a receiver")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
            .navigationDestination(for: Step.self) { step in
                switch step {
                case let .code(text): InviteCodeView(qrText: text) { dismiss() }
                case .manual: ManualKeyView { dismiss() }
                }
            }
        }
    }
}

/// The camera, looking for a pairing QR code.
private struct ScanStep: View {
    /// This step is the one on screen: the camera runs only then.
    let scanning: Bool
    let onInvite: (String) -> Void
    let manual: () -> Void

    private enum Camera { case asking, allowed, denied, none }
    @State private var camera = Camera.asking
    @State private var notAnInvite = false

    var body: some View {
        VStack(spacing: 16) {
            Group {
                switch camera {
                case .allowed where scanning:
                    QRScanner(onText: scanned)
                        .overlay(alignment: .bottom) {
                            if notAnInvite {
                                Text(HidcastError.NotAnInvite.message)
                                    .font(.subheadline)
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 8)
                                    .background(.regularMaterial, in: Capsule())
                                    .padding(12)
                            }
                        }
                case .allowed, .asking:
                    Color(.secondarySystemGroupedBackground)
                case .denied:
                    ContentUnavailableView {
                        Label("HIDCast can't use the camera", systemImage: "camera")
                    } description: {
                        Text("Allow the camera for HIDCast in Settings to scan a pairing QR code.")
                    } actions: {
                        Button("Open Settings") {
                            if let url = URL(string: UIApplication.openSettingsURLString) {
                                UIApplication.shared.open(url)
                            }
                        }
                    }
                case .none:
                    ContentUnavailableView("This device can't scan QR codes", systemImage: "qrcode.viewfinder")
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))

            Text("On the computer, open HIDCast's Settings and choose Pair a phone… to show the QR code.")
                .multilineTextAlignment(.center)
            Button("Type an ID and key instead", action: manual)
                .font(.subheadline)
        }
        .padding()
        .background(Color(.systemGroupedBackground))
        .task { await askForCamera() }
    }

    private func askForCamera() async {
        #if DEBUG
        // No camera in the simulator: a scan handed over at launch.
        if let text = ProcessInfo.processInfo.environment["HIDCAST_SCAN"] {
            camera = .none
            scanned(text)
            return
        }
        #endif
        guard DataScannerViewController.isSupported else {
            camera = .none
            return
        }
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized: camera = .allowed
        case .notDetermined: camera = await AVCaptureDevice.requestAccess(for: .video) ? .allowed : .denied
        default: camera = .denied
        }
    }

    private func scanned(_ text: String) {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if isInvite(qrText: text) {
            notAnInvite = false
            onInvite(text)
        } else {
            // Some other QR code in view: say so and keep looking.
            notAnInvite = true
        }
    }
}

/// VisionKit's scanner, reporting the text of each QR code it finds.
private struct QRScanner: UIViewControllerRepresentable {
    let onText: (String) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(onText: onText) }

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            qualityLevel: .balanced,
            recognizesMultipleItems: false,
            isHighFrameRateTrackingEnabled: false,
            isPinchToZoomEnabled: true,
            isGuidanceEnabled: false,
            isHighlightingEnabled: true
        )
        scanner.delegate = context.coordinator
        try? scanner.startScanning()
        return scanner
    }

    func updateUIViewController(_ scanner: DataScannerViewController, context: Context) {
        context.coordinator.onText = onText
    }

    static func dismantleUIViewController(_ scanner: DataScannerViewController, coordinator: Coordinator) {
        scanner.stopScanning()
    }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        var onText: (String) -> Void

        init(onText: @escaping (String) -> Void) {
            self.onText = onText
        }

        func dataScanner(_ scanner: DataScannerViewController, didAdd added: [RecognizedItem], allItems: [RecognizedItem]) {
            for item in added {
                if case let .barcode(code) = item, let text = code.payloadStringValue {
                    onText(text)
                }
            }
        }
    }
}

/// The code that follows the QR code, then the receiver's name.
private struct InviteCodeView: View {
    let qrText: String
    let done: () -> Void

    @Environment(ReceiverStore.self) private var store
    @State private var code = ""
    @State private var checking = false
    @State private var problem: String?
    /// The invite, opened with the code.
    @State private var opened: ReceiverKey?
    @State private var name = ""
    @FocusState private var codeFocused: Bool

    private var codeValid: Bool { (try? normaliseCode(code: code)) != nil }
    /// This receiver as this phone has it already.
    private var known: Receiver? {
        guard let opened else { return nil }
        return store.receivers.first { $0.devId == opened.devId }
    }
    private var keyChanges: Bool {
        guard let opened, let known else { return false }
        return store.key(for: known) != opened.psk
    }

    var body: some View {
        Form {
            if opened == nil {
                Section {
                    TextField("XXXX-XXXX", text: $code)
                        .font(.title2.monospaced())
                        .textInputAutocapitalization(.characters)
                        .autocorrectionDisabled()
                        .keyboardType(.asciiCapable)
                        .submitLabel(.continue)
                        .focused($codeFocused)
                        .onSubmit(check)
                        .disabled(checking)
                        .accessibilityIdentifier("pairing-code")
                } footer: {
                    Text("On the computer, choose Next: the QR code goes and the code shows.")
                }
            } else {
                Section("Name") {
                    TextField("Office PC", text: $name)
                }
                if let known {
                    Section {
                        Text(keyChanges
                            ? "This phone has “\(known.name)” with another key. Saving replaces that key."
                            : "This phone already has this receiver, as “\(known.name)”.")
                    }
                }
            }
            if let problem {
                Section {
                    Label(problem, systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.red)
                }
            }
        }
        .navigationTitle(opened == nil ? "Enter the code" : "Name the receiver")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                if checking {
                    ProgressView()
                } else if opened == nil {
                    Button("Continue", action: check)
                        .disabled(!codeValid)
                } else {
                    Button(keyChanges ? "Replace key" : "Save", action: save)
                }
            }
        }
        .onAppear { codeFocused = true }
    }

    /// Opening an invite takes a moment (Argon2id): off the main thread.
    private func check() {
        guard codeValid, !checking else { return }
        checking = true
        problem = nil
        let (text, typed) = (qrText, code)
        Task {
            let result = await Task.detached(priority: .userInitiated) {
                Result { try openInvite(qrText: text, code: typed) }
            }.value
            checking = false
            switch result {
            case let .success(shared):
                let key = ReceiverKey(devId: shared.devId, psk: shared.psk)
                name = store.receivers.first { $0.devId == key.devId }?.name ?? shared.name
                opened = key
            case let .failure(error):
                problem = errorText(error)
                codeFocused = true
            }
        }
    }

    private func save() {
        guard let opened else { return }
        do {
            let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
            try store.save(opened, name: trimmed.isEmpty ? "Receiver" : trimmed)
            done()
        } catch {
            problem = errorText(error)
        }
    }
}

/// Type or paste a receiver's ID and key: for a computer that can't show a
/// pairing QR code.
private struct ManualKeyView: View {
    let done: () -> Void

    @Environment(ReceiverStore.self) private var store
    @State private var name = ""
    @State private var devId = ""
    @State private var key = ""
    @State private var problem: String?

    var body: some View {
        Form {
            Section("Name") {
                TextField("Office PC", text: $name)
            }
            Section {
                TextField("Receiver ID (16 characters)", text: $devId)
                    .font(.body.monospaced())
                // Not a SecureField: iOS takes that for a password and
                // offers to save it to iCloud Keychain, where a receiver
                // key must never go.
                TextField("Key (64 characters)", text: $key, axis: .vertical)
                    .font(.body.monospaced())
                    .privacySensitive()
                    .accessibilityIdentifier("receiver-key")
                Button("Paste ID and key", systemImage: "doc.on.clipboard") { paste() }
            } header: {
                Text("Key")
            } footer: {
                Text("Both are in HIDCast's key file (keys.json) on the computer that set the receiver up: the ID is the name of an entry and the key is its value. \"Paste ID and key\" takes them copied together as ID:key.")
            }
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()

            if let problem {
                Section {
                    Label(problem, systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.red)
                }
            }
        }
        .navigationTitle("ID and key")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Save") { save() }
                    .disabled(devId.isEmpty)
            }
        }
    }

    /// Reads the clipboard only on this tap (iOS shows its paste notice).
    private func paste() {
        guard let text = UIPasteboard.general.string else {
            problem = "There is no text on the clipboard."
            return
        }
        do {
            let parsed = try ReceiverKey.parse(devId: text, key: "")
            devId = String(format: "%016llx", parsed.devId)
            key = parsed.psk.map { String(format: "%02x", $0) }.joined()
            problem = nil
        } catch {
            problem = "The clipboard doesn't hold an ID and key (expected 16 characters, a colon, then 64 characters)."
        }
    }

    private func save() {
        do {
            let parsed = try ReceiverKey.parse(devId: devId, key: key)
            let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
            try store.save(parsed, name: trimmed.isEmpty ? "Receiver" : trimmed)
            done()
        } catch {
            problem = errorText(error)
        }
    }
}

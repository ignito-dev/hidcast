import HIDCastCore
import XCTest

@testable import HIDCast

final class ReceiverKeyTests: XCTestCase {
    private let id = "79fa6aa164de1264"
    private let key = String(repeating: "0f", count: 32)

    func testSeparateFields() throws {
        let k = try ReceiverKey.parse(devId: id, key: key)
        XCTAssertEqual(k.devId, 0x79fa_6aa1_64de_1264)
        XCTAssertEqual(k.psk, Data(repeating: 0x0f, count: 32))
    }

    func testPastedTogetherAndUntidy() throws {
        let expected = try ReceiverKey.parse(devId: id, key: key)
        XCTAssertEqual(try ReceiverKey.parse(devId: "\(id):\(key)", key: ""), expected)
        XCTAssertEqual(try ReceiverKey.parse(devId: " \(id.uppercased()) \n", key: "  \(key.uppercased())"), expected)
        XCTAssertEqual(try ReceiverKey.parse(devId: "\"\(id)\": \"\(key)\",", key: ""), expected)
    }

    func testMistakesAreExplained() {
        XCTAssertThrowsError(try ReceiverKey.parse(devId: "79fa", key: key)) {
            XCTAssertEqual($0 as? ReceiverKey.ParseError, .devId)
        }
        XCTAssertThrowsError(try ReceiverKey.parse(devId: id, key: String(key.dropLast(2)))) {
            XCTAssertEqual($0 as? ReceiverKey.ParseError, .key(digits: 62))
        }
        XCTAssertThrowsError(try ReceiverKey.parse(devId: "", key: ""))
    }
}

/// The Rust core is linked and its Swift bindings match it.
final class CoreTests: XCTestCase {
    func testIdentifiers() {
        XCTAssertEqual(serviceUuid(), "5ea37ca7-42f4-463a-b4bd-61ea41930cce")
        XCTAssertGreaterThan(minWriteLength(), 20)
    }

    func testDriverStartsAHandshake() throws {
        let driver = try HidcastDriver(devId: 1, psk: Data(repeating: 7, count: 32))
        XCTAssertNil(driver.nextFrame(nowMs: 0), "nothing to send before a connection")
        driver.onConnected(nowMs: 0)
        XCTAssertNotNil(driver.nextFrame(nowMs: 0), "the Hello")
        XCTAssertFalse(driver.isActive())
        // No answer: the driver gives up and asks for the connection to close.
        driver.tick(nowMs: 60_000)
        XCTAssertEqual(driver.pollEvent(), .closeConnection)
    }

    /// The core's fixed pairing vector opens here as it does on the desktop.
    func testAnInviteOpens() throws {
        let qr = "HIDCAST2:103GC1840C10248H248H248H248H248H248H248H248H248H248H248H248H248H1966JVK540SJ0M2C8DQQGA75"
        XCTAssertTrue(isInvite(qrText: qr))
        let r = try openInvite(qrText: qr)
        XCTAssertEqual(r.devId, 0x0102_0304_0506_0708)
        XCTAssertEqual(r.psk, Data(repeating: 0x11, count: 32))
        XCTAssertEqual(r.name, "Line 3 PLC")
        XCTAssertThrowsError(try openInvite(qrText: String(qr.dropLast(3)))) {
            XCTAssertEqual(errorText($0), "The QR code couldn't be read whole. Show it again on the computer.")
        }
        XCTAssertThrowsError(try openInvite(qrText: "https://example.com")) {
            XCTAssertEqual(errorText($0), "This QR code isn't a HIDCast pairing code.")
        }
        XCTAssertThrowsError(try openInvite(qrText: "HIDCAST1:04H248")) {
            XCTAssertEqual($0 as? HidcastError, .UnsupportedInvite(version: 1))
        }
        XCTAssertEqual(errorText(HidcastError.Layout(message: "“é” can't be typed")), "“é” can't be typed.")
    }

    func testShortKeysAreRefused() {
        XCTAssertThrowsError(try HidcastDriver(devId: 1, psk: Data(repeating: 7, count: 31)))
        XCTAssertFalse(advertMatches(manufacturerData: Data([0xff, 0xff, 1]), psk: Data(repeating: 7, count: 32)))
    }
}

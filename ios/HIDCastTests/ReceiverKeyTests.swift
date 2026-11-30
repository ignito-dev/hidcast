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

    func testShortKeysAreRefused() {
        XCTAssertThrowsError(try HidcastDriver(devId: 1, psk: Data(repeating: 7, count: 31)))
        XCTAssertFalse(advertMatches(manufacturerData: Data([0xff, 0xff, 1]), psk: Data(repeating: 7, count: 32)))
    }
}

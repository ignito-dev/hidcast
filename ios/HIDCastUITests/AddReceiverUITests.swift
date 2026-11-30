import XCTest

/// Add a receiver by hand, open it, and check the screen says what the link
/// is doing. In the simulator there is no Bluetooth, so that is what the
/// banner must say; on a phone it searches.
final class AddReceiverUITests: XCTestCase {
    func testAddOpenAndForget() {
        let app = XCUIApplication()
        app.launch()
        let name = "UI test receiver"

        app.navigationBars.buttons["Add a receiver"].firstMatch.tap()
        let nameField = app.textFields["Office PC"]
        XCTAssertTrue(nameField.waitForExistence(timeout: 5))
        nameField.tap()
        nameField.typeText(name)
        let idField = app.textFields["Receiver ID (16 characters)"]
        idField.tap()
        idField.typeText("00000000000000aa")

        // A key that is too short is explained, not saved.
        let keyField = app.descendants(matching: .any)["receiver-key"].firstMatch
        keyField.tap()
        keyField.typeText("abcd")
        app.navigationBars.buttons["Save"].tap()
        XCTAssertTrue(app.staticTexts["The key is 64 letters and digits (0–9, a–f); this has 4."].waitForExistence(timeout: 3))

        keyField.tap()
        keyField.typeText(String(repeating: "ab", count: 30))
        app.navigationBars.buttons["Save"].tap()
        // The key must never be offered to the password manager.
        XCTAssertFalse(app.staticTexts["Save Password?"].waitForExistence(timeout: 2))

        let row = app.staticTexts[name]
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.tap()
        let unavailable = app.staticTexts["Bluetooth isn't available"]
        let searching = app.staticTexts["Searching for \(name)…"]
        XCTAssertTrue(unavailable.waitForExistence(timeout: 10) || searching.exists)
        XCTAssertTrue(app.buttons["Disconnect"].exists)
        XCTAssertFalse(app.buttons["Blink the receiver's light"].isEnabled, "tests need a connection")

        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "test-screen"
        shot.lifetime = .keepAlways
        add(shot)

        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.swipeLeft()
        app.buttons["Delete"].tap()
        XCTAssertTrue(app.staticTexts["No receivers yet"].waitForExistence(timeout: 5) || !row.exists)
    }
}

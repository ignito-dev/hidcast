import XCTest

/// Add a receiver by hand, open it, and check the screens say what the link
/// is doing. In the simulator there is no Bluetooth, so that is what the
/// status must say; on a phone it searches.
final class AddReceiverUITests: XCTestCase {
    func testAddOpenAndForget() {
        let app = XCUIApplication()
        app.launch()
        let name = "UI test receiver"

        app.navigationBars.buttons["Add a receiver"].firstMatch.tap()
        // The simulator has no camera to scan with: by hand.
        XCTAssertTrue(app.staticTexts["This device can't scan QR codes"].waitForExistence(timeout: 5))
        app.buttons["Type an ID and key instead"].tap()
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
        // Nothing to send keys to yet.
        XCTAssertFalse(app.buttons["More keys"].exists)

        // The link tests are behind the menu, and need a connection.
        app.navigationBars.buttons["More"].tap()
        app.buttons["Diagnostics"].tap()
        XCTAssertTrue(app.buttons["Disconnect"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["Blink the receiver's light"].isEnabled, "tests need a connection")

        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "diagnostics"
        shot.lifetime = .keepAlways
        add(shot)

        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.navigationBars[name].waitForExistence(timeout: 5))
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.swipeLeft()
        app.buttons["Delete"].tap()
        XCTAssertTrue(app.staticTexts["No receivers yet"].waitForExistence(timeout: 5) || !row.exists)
    }

    /// Pairing with an invite: the scanned QR text (handed over at launch,
    /// the simulator has no camera), the code, the name. The invite is the
    /// core's fixed test vector.
    func testPairWithAnInvite() {
        let app = XCUIApplication()
        app.launchEnvironment["HIDCAST_SCAN"] =
            "HIDCAST1:04H248H248H248H248H248H248H3Q5Z9034GQJGJ4V4MC7M7JNM26WPBGPVW57ND7B4GK249FNNFQZCQA6MFPVGZANWB16PFGHDPS227C3W8M1QJ4HT13T78JB87J8GHV995GMR"
        app.launch()

        app.navigationBars.buttons["Add a receiver"].firstMatch.tap()
        XCTAssertTrue(app.navigationBars["Enter the code"].waitForExistence(timeout: 5))
        let code = app.textFields["pairing-code"]
        XCTAssertFalse(app.navigationBars.buttons["Continue"].isEnabled, "no code yet")

        // A code that doesn't open the invite is said to be wrong.
        code.typeText("AAAA-AAAA")
        app.navigationBars.buttons["Continue"].tap()
        XCTAssertTrue(app.staticTexts["The code doesn't match the QR code. Check it and try again."].waitForExistence(timeout: 20))

        code.tap()
        code.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 12))
        code.typeText("k7qm3xra")
        app.navigationBars.buttons["Continue"].tap()
        XCTAssertTrue(app.navigationBars["Name the receiver"].waitForExistence(timeout: 20))
        XCTAssertEqual(app.textFields["Office PC"].value as? String, "Line 3 PLC", "the name the computer gave it")
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "name-the-receiver"
        shot.lifetime = .keepAlways
        add(shot)
        app.navigationBars.buttons["Save"].tap()

        let row = app.staticTexts["Line 3 PLC"]
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        XCTAssertTrue(app.staticTexts["0102030405060708"].exists)
        row.swipeLeft()
        app.buttons["Delete"].tap()
        XCTAssertFalse(row.waitForExistence(timeout: 2))
    }

    /// The control screen with a canned link (the simulator has no
    /// Bluetooth): it says the phone is controlling, shows the target's
    /// lock lights, and offers the keys for the target's system.
    func testControlScreen() {
        let app = XCUIApplication()
        app.launchEnvironment["HIDCAST_DEMO"] = "active"
        app.launchEnvironment["HIDCAST_OPEN"] = "control"
        app.launchEnvironment["HIDCAST_ADD_RECEIVER"] = "00000000000000ab:" + String(repeating: "cd", count: 32)
        app.launchEnvironment["HIDCAST_ADD_NAME"] = "Demo PC"
        app.launch()

        XCTAssertTrue(app.staticTexts["Controlling Demo PC"].waitForExistence(timeout: 10))
        XCTAssertTrue(app.descendants(matching: .any)["Trackpad"].firstMatch.exists)
        XCTAssertTrue(app.descendants(matching: .any)["Caps Lock on"].firstMatch.exists)
        XCTAssertTrue(app.buttons["Ctrl+Alt+Del"].isEnabled)

        // A swipe to the right moves the pointer: from the screen's edge or
        // from the middle, it must not go back to the list.
        for from in [0.0, 0.3] {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: from, dy: 0.5))
            start.press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.5)))
            sleep(1)
            XCTAssertTrue(app.staticTexts["Controlling Demo PC"].exists, "a swipe from \(from) went back")
            XCTAssertFalse(app.buttons["Add a receiver"].exists)
        }

        app.buttons["More keys"].tap()
        XCTAssertTrue(app.navigationBars["Send keys"].waitForExistence(timeout: 5))
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "more-keys"
        shot.lifetime = .keepAlways
        add(shot)
        app.navigationBars["Send keys"].buttons["Cancel"].tap()

        // A modifier stays armed until the next key.
        let ctrl = app.buttons["Ctrl"]
        ctrl.tap()
        XCTAssertTrue(ctrl.isSelected)
        app.buttons["Esc"].tap()
        XCTAssertFalse(ctrl.isSelected)

        // The phone's keyboard types on the target. A character the
        // target's layout doesn't have is refused in words.
        app.buttons["Keyboard"].tap()
        XCTAssertTrue(app.buttons["Hide the keyboard"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["Ctrl+Alt+Del"].exists, "the room goes to the trackpad while typing")
        app.typeText("é")
        XCTAssertTrue(app.staticTexts["Nothing was sent. “é” can't be typed with the US English layout."].waitForExistence(timeout: 5))
        let typing = XCTAttachment(screenshot: app.screenshot())
        typing.name = "keyboard"
        typing.lifetime = .keepAlways
        add(typing)
        app.buttons["Hide the keyboard"].tap()
        XCTAssertTrue(app.buttons["Ctrl+Alt+Del"].waitForExistence(timeout: 5))

        // Back at the list, forget the demo receiver.
        app.navigationBars.buttons.element(boundBy: 0).tap()
        let row = app.staticTexts["Demo PC"]
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.swipeLeft()
        app.buttons["Delete"].tap()
    }
}

import XCTest

/// Add a receiver by hand, and check the control screen it lands on says
/// what the link is doing. In the simulator there is no Bluetooth, so that
/// is what the status must say; on a phone it searches.
final class AddReceiverUITests: XCTestCase {
    /// Open Add a receiver: from the first screen while there is no
    /// receiver, else from the menu in the control screen's title.
    private func openAdd(_ app: XCUIApplication) {
        let first = app.buttons["Add a receiver"]
        if first.waitForExistence(timeout: 5) {
            first.tap()
        } else {
            app.navigationBars.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Receiver: '")).firstMatch.tap()
            app.buttons["Add a receiver…"].tap()
        }
    }

    /// Forget the receiver in use, from the control screen's More menu.
    private func forget(_ app: XCUIApplication, _ name: String) {
        app.navigationBars.buttons["More"].tap()
        app.buttons["Forget this receiver…"].tap()
        XCTAssertTrue(app.staticTexts["Forget “\(name)”?"].waitForExistence(timeout: 5))
        app.buttons["Forget"].tap()
        XCTAssertFalse(app.navigationBars.buttons["Receiver: \(name)"].waitForExistence(timeout: 2))
    }

    func testAddOpenAndForget() {
        let app = XCUIApplication()
        app.launch()
        let name = "UI test receiver"

        openAdd(app)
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

        // Straight to its control screen, named in the title's menu.
        XCTAssertTrue(app.navigationBars.buttons["Receiver: \(name)"].waitForExistence(timeout: 5))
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
        XCTAssertTrue(app.navigationBars.buttons["Receiver: \(name)"].waitForExistence(timeout: 5))
        forget(app, name)
    }

    /// Pairing with an invite: the scanned QR text (handed over at launch,
    /// the simulator has no camera), then the name. The invite is the
    /// core's fixed test vector.
    func testPairWithAnInvite() {
        let app = XCUIApplication()
        app.launchEnvironment["HIDCAST_SCAN"] =
            "HIDCAST2:103GC1840C10248H248H248H248H248H248H248H248H248H248H248H248H248H1966JVK540SJ0M2C8DQQGA75"
        app.launch()

        openAdd(app)
        XCTAssertTrue(app.navigationBars["Name the receiver"].waitForExistence(timeout: 10))
        XCTAssertEqual(app.textFields["Office PC"].value as? String, "Line 3 PLC", "the name the computer gave it")
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "name-the-receiver"
        shot.lifetime = .keepAlways
        add(shot)
        app.navigationBars.buttons["Save"].tap()

        // The new receiver is the one in use.
        XCTAssertTrue(app.navigationBars.buttons["Receiver: Line 3 PLC"].waitForExistence(timeout: 5))
        forget(app, "Line 3 PLC")
    }

    /// The control screen with a canned link (the simulator has no
    /// Bluetooth): the app opens on it, it says the phone is controlling,
    /// shows the target's lock lights, and offers the keys for the target's
    /// system.
    func testControlScreen() {
        let app = XCUIApplication()
        app.launchEnvironment["HIDCAST_DEMO"] = "active"
        app.launchEnvironment["HIDCAST_ADD_RECEIVER"] = "00000000000000ab:" + String(repeating: "cd", count: 32)
        app.launchEnvironment["HIDCAST_ADD_NAME"] = "Demo PC"
        app.launch()

        XCTAssertTrue(app.staticTexts["Controlling Demo PC"].waitForExistence(timeout: 10))
        XCTAssertTrue(app.descendants(matching: .any)["Trackpad"].firstMatch.exists)
        XCTAssertTrue(app.descendants(matching: .any)["Caps Lock on"].firstMatch.exists)
        XCTAssertTrue(app.buttons["Ctrl+Alt+Del"].isEnabled)

        // The title's menu names the receivers and offers to add one.
        app.navigationBars.buttons["Receiver: Demo PC"].tap()
        XCTAssertTrue(app.buttons["Add a receiver…"].waitForExistence(timeout: 5))
        let menu = XCTAttachment(screenshot: app.screenshot())
        menu.name = "receiver-menu"
        menu.lifetime = .keepAlways
        add(menu)
        app.buttons["Demo PC"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["Controlling Demo PC"].waitForExistence(timeout: 5))

        // A swipe to the right moves the pointer: from the screen's edge or
        // from the middle, it must not leave this screen.
        for from in [0.0, 0.3] {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: from, dy: 0.5))
            start.press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.5)))
            sleep(1)
            XCTAssertTrue(app.staticTexts["Controlling Demo PC"].exists, "a swipe from \(from) left the screen")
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

        forget(app, "Demo PC")
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Programs that fill the screen or wait for keys, against a real `kr`. Give the runner the code in
// KR_CODE and, in KR_FOLDER, a folder on the machine with `long.txt`: many lines, some longer than
// a phone is wide. Without them the tests are skipped.

import XCTest

extension Real {
    /// nano from the screen view: the arrows under it, and the cursor kept in view.
    func testNanoArrowsAndCursor() throws {
        let folder = try desk()
        say("nano \(folder)/long.txt")
        XCTAssertTrue(element("screen-text").waitForExistence(timeout: 20), "no screen of nano")
        shot("s01-nano")
        // Far along a line that is wider than the phone, and back.
        for _ in 0..<6 { app.buttons["arrow-down"].tap() }
        app.buttons["arrow-right"].press(forDuration: 5)
        shot("s01-across")
        app.buttons["arrow-left"].press(forDuration: 7)
        shot("s01-back")
        // Ten lines down, as fast as the taps come.
        for _ in 0..<10 { app.buttons["arrow-down"].tap() }
        shot("s02-ten-down")
        app.buttons["arrow-down"].press(forDuration: 2.5)
        shot("s03-held-down")
        app.buttons["arrow-right"].press(forDuration: 3)
        shot("s04-held-right")
        // The keyboard takes half the room, and the cursor's line stays in sight.
        tap("message-field")
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 6))
        shot("s05-keyboard")
        app.typeText("MARK")
        tap("send")
        shot("s06-typed")
        app.buttons["arrow-left"].press(forDuration: 3)
        shot("s07-back-left")
        app.buttons["arrow-up"].press(forDuration: 2.5)
        shot("s08-back-up")
    }

    /// What is typed while the screen is awaited belongs to the program it was typed over. Once that
    /// one has left, sending it says so, and the shell runs nothing.
    func testWordsTypedBlindStayWithTheirProgram() throws {
        _ = try desk()
        say("printf '\\033[?1049h\\033[?25l'; sleep 8; printf '\\033[?25h\\033[?1049l'")
        let waiting = app.textViews.matching(NSPredicate(format: "label == 'Waiting for the screen'")).firstMatch
        XCTAssertTrue(waiting.waitForExistence(timeout: 8), "the bar doesn't say that it waits")
        tap("message-field")
        app.typeText("y")
        XCTAssertFalse(element("send").isEnabled)
        XCTAssertTrue(element("command-shell/clear").waitForExistence(timeout: 20), "no prompt")
        XCTAssertTrue(element("send").isEnabled)
        tap("send")
        XCTAssertTrue(text(beginning: "The program changed").waitForExistence(timeout: 10))
        shot("s26-kept-back")
    }

    /// A line of the program's own is a picture: an empty file in nano that asks where to write it
    /// has nothing else to show, and takes the name at once.
    func testAQuestionInTheStatusLineIsAPicture() throws {
        _ = try desk()
        say("nano")
        XCTAssertTrue(element("command-nano/save").waitForExistence(timeout: 20), "no nano")
        tap("command-nano/save")
        Thread.sleep(forTimeInterval: 2)
        let waiting = app.textViews.matching(NSPredicate(format: "label == 'Waiting for the screen'")).firstMatch
        XCTAssertFalse(waiting.exists, "the bar waits although the question shows")
        tap("message-field")
        app.typeText("asked.txt")
        XCTAssertTrue(element("send").isEnabled)
        shot("s27-asked")
    }

    /// What didn't get through says so, a photo stays where nothing would take it and goes to an
    /// agent as its path, and a menu is answered with its keys. The folder also holds `menu.py`, an
    /// arrow-key menu, and `echoagent`, which a plugin file calls an agent.
    func testUnsentPhotoAndMenu() throws {
        let folder = try desk()
        say("cd \(folder) && nano long.txt")
        XCTAssertTrue(element("screen-text").waitForExistence(timeout: 20), "no screen of nano")
        tap("command-nano/help")
        XCTAssertTrue(element("command-nano/close").waitForExistence(timeout: 10), "no help")
        say("typed while the help was open")
        XCTAssertTrue(text(beginning: "Close the help first").waitForExistence(timeout: 10))
        shot("s10-refused")
        tap("command-nano/close")
        XCTAssertTrue(element("command-nano/save").waitForExistence(timeout: 10))
        app.buttons["Send again"].firstMatch.tap()
        XCTAssertTrue(text(beginning: "Close the help first").waitForNonExistence(timeout: 10))
        shot("s11-sent-again")
        tap("command-nano/exit")
        tap("command-nano/no")

        // At the shell a photo that the line doesn't name stays in the bar.
        XCTAssertTrue(element("command-shell/clear").waitForExistence(timeout: 20), "no prompt")
        attachPhoto()
        say("echo without it")
        XCTAssertTrue(text(beginning: "echo without it").waitForExistence(timeout: 10))
        shot("s12-photo-stays")

        // An agent that shows as its screen gets the path.
        say("./echoagent")
        XCTAssertTrue(element("screen-text").waitForExistence(timeout: 20), "no screen of the agent")
        say("what is in this?")
        Thread.sleep(forTimeInterval: 3)
        shot("s13-photo-to-agent")
        tap("command-screen/stop")

        // A menu that a command shows.
        say("python3 menu.py")
        XCTAssertTrue(element("command-shell/down").waitForExistence(timeout: 20), "no keys")
        Thread.sleep(forTimeInterval: 1)
        shot("s14-menu")
        tap("command-shell/down")
        tap("command-shell/down")
        tap("command-shell/up")
        tap("command-shell/enter")
        // Its output is one text, with the menu's line above the answer.
        let picked = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'picked two'")).firstMatch
        XCTAssertTrue(picked.waitForExistence(timeout: 10))
        shot("s15-picked")
    }

    /// A web address on a full-screen program's screen opens with a tap, also one that runs on into
    /// the next row. A page is served on the machine at port 8765.
    func testAddressOnScreenOpens() throws {
        let folder = try desk()
        say("printf http://localhost:8765/%0100d/end 0 > \(folder)/far.txt && less \(folder)/far.txt")
        let second = app.staticTexts.matching(NSPredicate(format: "label CONTAINS '000/end'")).firstMatch
        XCTAssertTrue(second.waitForExistence(timeout: 20), "no address on the screen")
        shot("s20-address")
        second.coordinate(withNormalizedOffset: CGVector(dx: 0, dy: 0.5))
            .withOffset(CGVector(dx: 40, dy: 0)).tap()
        XCTAssertTrue(app.webViews.firstMatch.waitForExistence(timeout: 20), "the page didn't open")
        let whole = NSPredicate(format: "label CONTAINS 'localhost:8765/000' AND label CONTAINS '000/end'")
        XCTAssertTrue(app.descendants(matching: .any).matching(whole).firstMatch.waitForExistence(timeout: 5))
        Thread.sleep(forTimeInterval: 3)
        shot("s21-page")
    }

    /// A menu that takes over from a screen whose cursor stood far off at the bottom right, and that
    /// hides its own, is in sight: the view doesn't stay where the cursor was.
    func testMenuShowsAfterACursorAtTheBottom() throws {
        _ = try desk()
        say("printf '\\033[?1049h'; seq 1 30; printf '> %080d' 0; sleep 6; "
            + "printf '\\033[?25l\\033[2J\\033[HUpdate now?\\r\\n1. Yes\\r\\n2. No\\033[32;1H'; sleep 30; "
            + "printf '\\033[?25h\\033[?1049l'")
        XCTAssertTrue(text(beginning: "30").waitForExistence(timeout: 20), "no first screen")
        Thread.sleep(forTimeInterval: 1)
        shot("s22-bottom")
        XCTAssertLessThan(text(beginning: "> 000").frame.minX, 0, "the view didn't follow the cursor")
        let menu = text(beginning: "Update now?")
        XCTAssertTrue(menu.waitForExistence(timeout: 20), "no menu")
        Thread.sleep(forTimeInterval: 1)
        shot("s23-menu")
        XCTAssertTrue(menu.isHittable, "the menu is out of sight")
        XCTAssertGreaterThanOrEqual(menu.frame.minX, 0, "the menu starts off the left")
    }

    /// While a program has drawn nothing there is nothing to confirm, and the bar says that it waits.
    /// A screen that stays empty is what the program shows, so the bar opens by itself.
    func testNothingIsConfirmedBlind() throws {
        _ = try desk()
        say("printf '\\033[?1049h\\033[?25l'; sleep 60; printf '\\033[?25h\\033[?1049l'")
        let waiting = app.textViews.matching(NSPredicate(format: "label == 'Waiting for the screen'")).firstMatch
        XCTAssertTrue(waiting.waitForExistence(timeout: 8), "the bar doesn't say that it waits")
        tap("message-field")
        app.typeText("y")
        XCTAssertFalse(element("send").isEnabled)
        XCTAssertFalse(element("command-screen/enter").exists)
        shot("s24-blind")
        XCTAssertTrue(waiting.waitForNonExistence(timeout: 20), "the bar stays shut")
        XCTAssertTrue(element("command-screen/enter").waitForExistence(timeout: 5))
        XCTAssertTrue(element("send").isEnabled)
        shot("s25-open")
    }

    private func attachPhoto() {
        tap("attach")
        app.buttons["Photo Library"].firstMatch.tap()
        let photo = app.images.matching(NSPredicate(format: "label BEGINSWITH 'Photo'")).firstMatch
        XCTAssertTrue(photo.waitForExistence(timeout: 20), "no photos")
        photo.tap()
        app.buttons["Add"].firstMatch.tap()
        Thread.sleep(forTimeInterval: 4)
    }

    /// Pairs, opens a shell on the machine and gives the folder that the test works in.
    private func desk() throws -> String {
        let environment = ProcessInfo.processInfo.environment
        guard let code = environment["KR_CODE"], let folder = environment["KR_FOLDER"] else {
            throw XCTSkip("no desk to try against")
        }
        continueAfterFailure = false
        app.launch()
        pair(code)
        tap("new-session-here")
        tap("app-terminal")
        tap("start")
        XCTAssertTrue(element("message-field").waitForExistence(timeout: 30), "no session came up")
        return folder
    }
}

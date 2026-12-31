// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Every screen and state, with the fake core, with a picture of each. Set the simulator to light or
// dark first and give the runner the same word in KR_LOOK, so that the pictures carry it.

import Network
import UniformTypeIdentifiers
import XCTest

@MainActor
class Screens: XCTestCase {
    var app = XCUIApplication()
    private let look = ProcessInfo.processInfo.environment["KR_LOOK"] ?? "light"

    override func setUp() async throws {
        continueAfterFailure = true
        // A test that ended with the phone on its side leaves it so.
        XCUIDevice.shared.orientation = .portrait
    }

    func open(_ scenario: String, extra: [String] = []) {
        app.terminate()
        app = XCUIApplication()
        app.launchArguments = ["-fake", scenario] + extra
        app.launch()
    }

    func shot(_ name: String) {
        // Let springs settle before the picture.
        Thread.sleep(forTimeInterval: 1)
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = "\(name)-\(look)"
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    @discardableResult
    func tap(_ id: String, file: StaticString = #filePath, line: UInt = #line) -> Bool {
        let element = app.descendants(matching: .any).matching(identifier: id).firstMatch
        guard element.waitForExistence(timeout: 6) else {
            XCTFail("no \(id)", file: file, line: line)
            return false
        }
        // A card takes no taps for a moment after it appears.
        if ["allow", "deny", "more-answers", "show-whole", "not-now"].contains(id) || id.hasPrefix("key-") {
            Thread.sleep(forTimeInterval: 1.4)
        }
        element.tap()
        return true
    }

    /// Large text pushes rows off the screen, and a list doesn't have what isn't on it.
    func reach(_ id: String) {
        for _ in 0..<6 {
            if exists(id, timeout: 1.5) { return }
            app.swipeUp()
        }
    }

    func button(_ label: String) {
        let button = app.buttons[label].firstMatch
        XCTAssertTrue(button.waitForExistence(timeout: 6), "no button \(label)")
        button.tap()
    }

    func exists(_ id: String, timeout: Double = 6) -> Bool {
        app.descendants(matching: .any).matching(identifier: id).firstMatch.waitForExistence(timeout: timeout)
    }

    /// The sheet that rises by itself, put aside.
    func notNow() {
        if exists("not-now") { tap("not-now") }
    }

    // MARK: The tour

    /// The keyboard stays after a code that failed, so that the wrong letters can be changed.
    func testWrongCodeIsCorrected() {
        open("empty")
        tap("scan")
        tap("code-field")
        app.typeText("abcdZZZZ")
        XCTAssertTrue(exists("pair-error", timeout: 10))
        app.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 4) + "efgh")
        XCTAssertTrue(exists("allow-notifications", timeout: 10), "the corrected code was not tried")
    }

    func testNewCodeAfterAFailedOne() {
        open("empty")
        tap("scan")
        tap("code-field")
        app.typeText("abcdZZZZ")
        XCTAssertTrue(exists("pair-error", timeout: 10))
        // The first one from the row of digits, the rest from the keyboard, and nothing deleted.
        tap("digit-2")
        app.typeText("bcdefgh")
        XCTAssertTrue(exists("allow-notifications", timeout: 10), "the new code was not tried")
    }

    func testFirstOpenAndPairing() {
        open("empty")
        XCTAssertTrue(exists("scan"))
        shot("01-welcome")
        tap("scan")
        shot("02-pair")
        tap("code-field")
        app.typeText("abc")
        tap("digit-2")
        shot("03-code")
        app.typeText("defg")
        shot("04-pairing")
        XCTAssertTrue(exists("allow-notifications", timeout: 10))
        shot("05-notifications")
        tap("not-now")
        XCTAssertTrue(app.staticTexts["Riley's Mac mini"].waitForExistence(timeout: 6))
        shot("06-paired")
    }

    /// Where iOS has never asked, the offer of notifications is the last page of pairing, and a
    /// question that waits rises once it is answered.
    func testOfferThenQuestion() {
        open("first-ask")
        tap("scan")
        tap("code-field")
        app.typeText("abcdefgh")
        // "Paired with" stands there for a second only, which a test can miss.
        if exists("allow-notifications", timeout: 15) {
            XCTAssertFalse(exists("ask-card", timeout: 2), "a question over the offer")
            tap("not-now")
        }
        XCTAssertTrue(exists("ask-card", timeout: 6), "the question never rose")
        shot("07-question-after-pairing")
    }

    /// The computer kept the phone though the last word of the pairing got lost, so notifications are
    /// offered once the screen that said so is closed.
    func testOfferAfterABrokenPairing() {
        open("broken")
        tap("scan")
        tap("code-field")
        app.typeText("abcdefgh")
        XCTAssertTrue(exists("pair-error", timeout: 10))
        tap("close-pairing")
        XCTAssertTrue(exists("machine-Riley's Mac mini", timeout: 6))
        // A phone that was asked before isn't asked again.
        if exists("allow-notifications", timeout: 5) { tap("not-now") }
        XCTAssertTrue(app.buttons["machine-Riley's Mac mini"].wait(for: \.isHittable, toEqual: true, timeout: 6))
    }

    /// A link brings the same code each time, so after one that is over a new code is asked for.
    func testLinkWithADeadCode() {
        open("empty")
        XCUIDevice.shared.system.open(URL(string: "kalareach:abcdZZZZ")!)
        tap("pair-link")
        XCTAssertTrue(exists("pair-error", timeout: 10))
        XCTAssertTrue(exists("pair-link"), "the code went before the person read what is wrong")
        button("Try again")
        XCTAssertTrue(exists("code-field"))
        XCTAssertFalse(app.buttons["pair-link"].exists, "the dead code is offered again")
    }

    func testNeedsYouAndMachines() {
        open("demo")
        XCTAssertTrue(exists("ask-card"))
        shot("10-needs-you")
        tap("more-answers")
        shot("11-needs-you-more")
        app.tap()
        notNow()
        shot("12-machines")
        tap("machine-Studio Mac")
        shot("13-machine")
        app.navigationBars.buttons.firstMatch.tap()
        app.swipeUp()
        shot("14-machines-below")
        tap("machine-MacBook Air")
        shot("15-machine-asleep")
        app.navigationBars.buttons.firstMatch.tap()
        tap("tab-settings")
        shot("16-settings")
        tap("tab-machines")
        tap("new-session")
        XCTAssertTrue(exists("start"))
        shot("17-new-session")
    }

    /// Signing in on a new phone, being let in by another one, then adding a computer by its number.
    func testAccount() {
        open("empty")
        tap("open-account")
        tap("account-email")
        app.typeText("riley@example.com")
        shot("40-account-sign-in")
        tap("send-code")
        tap("account-code")
        app.typeText("123456")
        tap("sign-in")
        XCTAssertTrue(exists("shown-number", timeout: 10))
        shot("41-account-number-to-tap")
        XCTAssertTrue(app.staticTexts["You let this phone in on Riley's iPad."].waitForExistence(timeout: 10))
        shot("41-account-let-in-done")
        tap("done")
        XCTAssertTrue(app.staticTexts["This phone can get in now"].waitForExistence(timeout: 6))
        shot("42-account-let-in")
        XCTAssertTrue(app.staticTexts["This phone can get in now"].waitForNonExistence(timeout: 6))
        shot("43-account")
        tap("add-Riley's Mac mini")
        XCTAssertTrue(exists("number", timeout: 10))
        shot("44-account-computer-number")
        button("408 113")
        XCTAssertTrue(exists("digits"))
        shot("45-account-computer-digits")
        XCTAssertTrue(app.staticTexts["Riley's Mac mini is added"].waitForExistence(timeout: 6))
        shot("45-account-computer-added")
        XCTAssertTrue(app.staticTexts["Riley's Mac mini is added"].waitForNonExistence(timeout: 6))
        // Without them no question of that computer would reach the lock screen.
        tap("account-done")
        XCTAssertTrue(exists("allow-notifications", timeout: 10))
        shot("45-account-notifications")
        tap("not-now")
        XCTAssertTrue(exists("machine-Riley's Mac mini"))
        shot("45-account-machines")
    }

    /// A new phone asks to be let in, on a phone that is in already.
    func testNewPhone() {
        open("new-phone")
        XCTAssertTrue(app.staticTexts["Riley's iPhone wants to join your account"].waitForExistence(timeout: 10))
        XCTAssertTrue(exists("number", timeout: 10))
        shot("46-account-new-phone")
        button("408 113")
        XCTAssertTrue(app.staticTexts["Now tap Done on it."].waitForExistence(timeout: 6))
        shot("47-account-new-phone-let-in")
    }

    /// A new computer on the account says so by itself; signing out and deleting are in Settings.
    func testAccountInSettings() {
        open("account")
        // What waits for an answer comes first.
        XCTAssertTrue(exists("ask-card", timeout: 10))
        notNow()
        XCTAssertTrue(exists("offer-add", timeout: 10))
        shot("46-account-offer")
        tap("not-now")
        tap("tab-settings")
        shot("47-account-settings")
        tap("settings-account")
        // After a phone is removed, the app says which computers still let it in.
        app.staticTexts["Riley's iPad"].swipeLeft()
        button("Remove")
        shot("48-account-remove")
        button("Remove")
        let left = "Riley's iPad can still get into Riley's Mac mini. That stops when Riley's Mac mini is online."
        XCTAssertTrue(app.staticTexts[left].waitForExistence(timeout: 6))
        shot("49-account-not-cut-off")
        app.swipeUp()
        XCTAssertTrue(app.staticTexts["The computers you added stay on this phone. To take one off, remove it above."]
            .waitForExistence(timeout: 6))
        shot("50-account-sign-out")
        tap("delete-account")
        shot("50-account-delete")
    }

    /// The offer of a computer goes away once the computer turns out to have this phone.
    func testOfferOfAnAddedComputerGoes() {
        open("added-late")
        XCTAssertTrue(exists("offer-add", timeout: 20))
        XCTAssertTrue(app.buttons["offer-add"].waitForNonExistence(timeout: 40))
    }

    /// An account with no room left, then saying on the new phone that somebody else let it in.
    func testAccountFull() {
        open("empty")
        tap("open-account")
        tap("account-email")
        app.typeText("full@example.com")
        tap("send-code")
        tap("account-code")
        app.typeText("654321")
        tap("sign-in")
        XCTAssertTrue(app.staticTexts["That isn't the code. Try again."].waitForExistence(timeout: 6))
        shot("51-account-wrong-code")
        tap("account-code")
        app.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 6) + "123456")
        tap("sign-in")
        XCTAssertTrue(app.staticTexts["This account is full"].waitForExistence(timeout: 6))
        shot("52-account-full")
        button("Sign the others out")
        XCTAssertTrue(app.staticTexts["You let this phone in on Riley's iPad."].waitForExistence(timeout: 20))
        // It takes no taps for a moment after it appears.
        Thread.sleep(forTimeInterval: 1.4)
        tap("not-me")
        XCTAssertTrue(app.staticTexts["Everybody is signed out"].waitForExistence(timeout: 6))
        shot("53-account-everybody-out")
        button("Close")
        XCTAssertTrue(exists("account-email"))
        shot("54-account-signed-out")
    }

    /// A computer that took this phone off has one row, which doesn't rise by itself.
    func testAccountTookOff() {
        open("took-off")
        XCTAssertFalse(exists("offer-add", timeout: 4))
        reach("add-account-Studio Mac")
        shot("55-account-took-off")
        XCTAssertFalse(app.buttons["Pair again"].exists)
        tap("add-account-Studio Mac")
        XCTAssertTrue(exists("number", timeout: 10))
        button("Cancel")
        tap("tab-settings")
        tap("settings-account")
        shot("56-account-took-off-page")
    }

    /// Turning a new phone away, and taking it off the account.
    func testNewPhoneNotMe() {
        open("new-phone")
        XCTAssertTrue(exists("number", timeout: 10))
        // It takes no taps right after it moved, so it is brought up in large text before the tap.
        let turnAway = app.buttons["not-me"]
        for _ in 0..<4 where !turnAway.isHittable { app.swipeUp() }
        Thread.sleep(forTimeInterval: 1.4)
        shot("57-account-not-me-numbers")
        tap("not-me")
        XCTAssertTrue(exists("remove-phone"))
        shot("57-account-not-me")
        tap("remove-phone")
    }

    /// The warning brings the page up by itself, with every line that a removal can leave.
    func testAccountTold() {
        open("told")
        XCTAssertTrue(exists("account-done", timeout: 10))
        shot("58-account-told")
        reach("hide-warning")
        XCTAssertTrue(exists("hide-warning"))
        app.swipeUp()
        shot("59-account-told-below")
    }

    /// How high the buttons of the card stand, by their identifiers. Empty once it has gone.
    private var buttons: [String: CGFloat] {
        guard let page = try? app.snapshot() else { return [:] }
        var heights: [String: CGFloat] = [:]
        var left: [any XCUIElementSnapshot] = [page]
        while let next = left.popLast() {
            left += next.children
            if next.elementType == .button { heights[next.identifier] = next.frame.midY }
        }
        return heights
    }

    func testClaudeSession() {
        open("demo")
        notNow()
        tap("session-claude")
        XCTAssertTrue(exists("ask-card"))
        shot("20-conversation-waiting")
        app.swipeDown()
        shot("21-conversation-back")
        app.swipeDown()
        app.swipeDown()
        shot("22-conversation-top")
        tap("to-end")
        // Heard alone, the button still says what it allows.
        XCTAssertEqual(app.buttons["allow"].label, "Allow: Run a command")
        tap("allow")
        // While "Allowed" stands, it stands beside Deny. The card goes soon after.
        Thread.sleep(forTimeInterval: 0.3)
        // Both from one look: the card moves and goes between two.
        let buttons = buttons
        if let allow = buttons["allow"], let deny = buttons["deny"] { XCTAssertEqual(allow, deny, accuracy: 1) }
        shot("23-allowed")
        XCTAssertTrue(exists("stop"))
        shot("24-working")
        // While it asked, the agent's own Stop stood in front of them.
        XCTAssertTrue(exists("command-claude/mode") && exists("command-claude/ultracode"))
        XCTAssertLessThan(
            app.buttons["command-claude/mode"].frame.midY, app.buttons["command-claude/ultracode"].frame.midY,
            "the first command is below the second")
        tap("message-field")
        app.typeText("Keep the old totals too")
        shot("25-two-buttons")
        tap("send-queue")
        shot("26-sent")
        tap("all-commands")
        shot("27-palette")
    }

    /// Who has scrolled up taps the round arrow and is at the end, each time.
    func testArrowToTheEnd() {
        open("demo")
        notNow()
        tap("session-claude")
        let last = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Now the table itself'")).firstMatch
        XCTAssertTrue(last.waitForExistence(timeout: 6))
        let arrow = app.buttons["to-end"].firstMatch
        for round in 1...3 {
            for _ in 0..<3 { app.swipeDown() }
            XCTAssertTrue(arrow.waitForExistence(timeout: 4), "\(round): no arrow")
            sleep(1)
            shot("95-arrow-\(round)")
            arrow.tap()
            XCTAssertTrue(arrow.waitForNonExistence(timeout: 2), "\(round): the arrow did nothing")
            XCTAssertTrue(last.wait(for: \.isHittable, toEqual: true, timeout: 2), "\(round): the end isn't there")
        }
    }

    /// The commands go down and then to the right, and the list has them in the same order.
    func testCommandsInTwoRows() {
        open("quiet")
        // One that is done has more to offer than one that works.
        tap("session-site")
        XCTAssertTrue(exists("command-claude/model"))
        let at = { self.app.descendants(matching: .any).matching(identifier: $0).firstMatch.frame }
        let row = ["model", "mode", "effort", "ultracode"].map { at("command-claude/\($0)") }
        XCTAssertEqual(row[0].minX, row[1].minX, accuracy: 1, "the second isn't under the first")
        XCTAssertEqual(row[0].minY, row[2].minY, accuracy: 1, "the third isn't beside the first")
        XCTAssertEqual(row[1].minY, row[3].minY, accuracy: 1, "the fourth isn't beside the second")
        XCTAssertGreaterThan(row[1].minY, row[0].minY + 30)
        shot("27a-two-rows")
        tap("all-commands")
        XCTAssertTrue(exists("palette-claude/model"))
        let list = ["model", "mode", "effort", "ultracode"].map { at("palette-claude/\($0)").minY }
        XCTAssertEqual(list, list.sorted(), "the list has another order")
        shot("27b-one-list")
        // At work it offers only the second and the fourth, and leaves no empty row above them.
        open("stream-pause")
        tap("session-claude")
        XCTAssertTrue(exists("command-claude/model"))
        tap("message-field")
        app.typeText("Go on")
        tap("send")
        XCTAssertTrue(exists("stop"))
        XCTAssertTrue(app.descendants(matching: .any).matching(identifier: "command-claude/model").firstMatch
            .waitForNonExistence(timeout: 2))
        XCTAssertEqual(at("command-claude/mode").midY, at("stop").midY, accuracy: 2, "a row is empty")
        shot("27c-at-work")
    }

    func testOfflineAndNoAgents() {
        open("away-ask")
        XCTAssertFalse(exists("ask-card", timeout: 3))
        XCTAssertFalse(app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'needs you'")).firstMatch.exists)
        shot("80-offline-question")

        open("no-agents")
        notNow()
        tap("new-session")
        XCTAssertTrue(exists("no-agents"))
        shot("81-no-agents")
    }

    func testTerminal() {
        open("demo")
        notNow()
        tap("session-shell")
        shot("30-shell")
        tap("show-all")
        shot("31-shell-output")
        button("Close")
        tap("pane-terminal")
        XCTAssertTrue(exists("terminal"))
        shot("32-terminal")
        tap("terminal")
        // The terminal is not a text field to the test runner, so press the keys themselves.
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 6))
        app.keys["l"].tap()
        app.keys["s"].tap()
        shot("33-terminal-keyboard")
    }

    func testOtherSessions() {
        open("demo")
        notNow()
        tap("session-codex")
        shot("40-codex")
        tap("session-title")
        shot("41-title-menu")
        open("question")
        shot("42-question-sheet")
        notNow()
        tap("session-release")
        shot("43-question")
        open("nano")
        tap("session-nano")
        XCTAssertTrue(exists("screen-text"))
        shot("44-nano")
    }

    func testHeldMessage() {
        open("held")
        notNow()
        tap("session-codex")
        let unsent = app.staticTexts.matching(identifier: "Not sent")
        XCTAssertTrue(unsent.firstMatch.waitForExistence(timeout: 6), "nothing says it was not sent")
        XCTAssertEqual(unsent.count, 2)
        shot("46-held")
        // The computer refuses one from a conversation that Codex has left, and says why.
        app.buttons.matching(identifier: "held-send").element(boundBy: 1).tap()
        let why = "That message was written in another conversation, so it wasn't sent."
        XCTAssertTrue(app.staticTexts[why].waitForExistence(timeout: 6), "the refusal isn't shown")
        shot("46b-held-refused")
        app.buttons.matching(identifier: "held-send").element(boundBy: 0).tap()
        XCTAssertTrue(unsent.element(boundBy: 1).waitForNonExistence(timeout: 6), "the sent one stayed held")
        shot("46c-held-sent")
        // It goes a moment later, and what is under it moves up with its buttons.
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'Waits until Codex is done'"))
            .element(boundBy: 1).waitForNonExistence(timeout: 8), "the sent one still waits")
        app.buttons.matching(identifier: "held-delete").firstMatch.tap()
        let confirm = app.buttons["Delete message"]
        XCTAssertTrue(confirm.waitForExistence(timeout: 6), "it deleted without asking")
        shot("46d-held-delete")
        confirm.tap()
        XCTAssertTrue(app.staticTexts["A queued message was deleted."].waitForExistence(timeout: 6))
        XCTAssertTrue(unsent.firstMatch.waitForNonExistence(timeout: 6))
    }

    /// What is written beside a card waits for the person, not for the agent, and says so until the card is gone.
    func testMessageBesideACard() {
        open("two-questions")
        notNow()
        notNow()
        writesBeside("release", "Waits until you answer the question") {
            app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'main'")).firstMatch.tap()
            tap("send-answer")
        }
        tap("back")
        writesBeside("claude", "Waits until you allow or deny") { tap("allow") }
    }

    private func writesBeside(_ session: String, _ note: String, answers: () -> Void) {
        let says = { [app] (words: String) in
            app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", words)).firstMatch
        }
        pull("session-\(session)")
        tap("session-\(session)")
        tap("message-field")
        app.typeText("Take the newest one")
        tap("send")
        XCTAssertTrue(says(note).waitForExistence(timeout: 6), "it doesn't say what it waits for")
        XCTAssertFalse(says("Waits until Claude Code is done").exists)
        tap("show-ask")
        shot("47-beside-a-card-\(session)")
        XCTAssertTrue(says(note).exists)
        answers()
        XCTAssertTrue(says("Waits until Claude Code is done").waitForExistence(timeout: 6), "it still waits for the person")
        XCTAssertFalse(says(note).exists)
        XCTAssertTrue(says("Waits until").waitForNonExistence(timeout: 10), "it never went")
        XCTAssertTrue(says("Take the newest one").exists, "it is gone")
    }

    func testAliases() {
        open("aliases")
        notNow()
        tap("session-shell")
        XCTAssertTrue(exists("start-alias/work"))
        XCTAssertTrue(app.buttons["start-alias/work"].label.contains("Start work"))
        XCTAssertFalse(app.buttons["start-alias/gst"].label.contains("Start"), "a plain alias is no agent")
        shot("45-shell-aliases")
        tap("start-start/docker")
        XCTAssertTrue(app.buttons["compose up"].waitForExistence(timeout: 6), "no choices for Docker")
        shot("45b-shell-docker")
        // A tap beside the menu closes it.
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.15)).tap()
        tap("all-commands")
        shot("46-palette")
        let find = app.searchFields.firstMatch
        XCTAssertTrue(find.waitForExistence(timeout: 6), "no search field")
        find.tap()
        app.typeText("g")
        XCTAssertTrue(exists("palette-alias/gs"))
        shot("46b-palette-aliases")
        open("aliases")
        notNow()
        tap("new-session")
        tap("more-apps")
        // It is the last one, below the edge, and the grid makes only what is near the screen.
        app.swipeUp()
        XCTAssertTrue(exists("app-alias/work"))
        XCTAssertTrue(app.switches["window-toggle"].isHittable, "the window switch is out of sight")
        shot("47-new-session-aliases")
    }

    func testDialog() {
        open("dialog")
        XCTAssertTrue(exists("ask-rows"))
        // The choices of its numbered menu are buttons with their own words.
        XCTAssertEqual(app.buttons["key-1"].label, "Yes, proceed")
        shot("48-dialog")
        XCTAssertFalse(app.buttons["key-down"].exists, "the other keys are behind More")
        tap("more-keys")
        XCTAssertTrue(exists("ask-screen"))
        tap("key-down")
        Thread.sleep(forTimeInterval: 2)
        shot("48b-dialog-moved")
        tap("key-enter")
        XCTAssertTrue(app.descendants(matching: .any).matching(identifier: "ask-rows").firstMatch
            .waitForNonExistence(timeout: 6), "the card stayed")
    }

    func testDialogWithLongWords() {
        open("dialog-tall")
        XCTAssertTrue(exists("ask-rows"))
        XCTAssertTrue(exists("ask-cut"))
        XCTAssertFalse(app.buttons["key-1"].isEnabled, "a choice before its words were read")
        shot("58-dialog-long-words")
        let words = app.descendants(matching: .any).matching(identifier: "ask-rows").firstMatch
        // One swipe too many would pull the sheet away.
        for _ in 0..<6 where !app.buttons["key-1"].isEnabled { words.swipeDown() }
        XCTAssertTrue(app.buttons["key-1"].wait(for: \.isEnabled, toEqual: true, timeout: 6))
        shot("59-dialog-long-words-read")
    }

    func testDialogWithManyChoices() {
        open("dialog-many")
        notNow()
        tap("session-claude")
        XCTAssertTrue(exists("ask-card"))
        XCTAssertTrue(app.buttons["back"].isHittable, "the card covers the way back")
        shot("60-dialog-many")
        app.buttons["key-3"].swipeUp()
        XCTAssertTrue(app.buttons["key-9"].wait(for: \.isHittable, toEqual: true, timeout: 6))
        shot("61-dialog-many-end")
    }

    func testDialogWithACode() {
        open("dialog-code")
        XCTAssertTrue(exists("ask-rows"))
        tap("copy-code")
        XCTAssertTrue(app.buttons.matching(NSPredicate(format: "label CONTAINS 'Copied'")).firstMatch
            .waitForExistence(timeout: 3), "nothing says it was copied")
        shot("62-dialog-code")
        // The computer's own address opens here, and a tap on it presses no key.
        let link = app.links.matching(NSPredicate(format: "label CONTAINS 'localhost'")).firstMatch
        XCTAssertTrue(link.waitForExistence(timeout: 6), "no link to tap")
        // A link inside Text has no frame to a test, so the tap goes where it stands: on the last line
        // but one of the screen's box, where the last row wraps.
        let box = app.descendants(matching: .any).matching(identifier: "ask-rows").firstMatch
        box.coordinate(withNormalizedOffset: CGVector(dx: 0, dy: 1)).withOffset(CGVector(dx: 170, dy: -36)).tap()
        XCTAssertTrue(app.navigationBars.buttons["Close"].waitForExistence(timeout: 6))
        button("Close")
        XCTAssertTrue(exists("ask-rows"), "the card is gone")
    }

    func testDialogWithoutNumbers() {
        open("dialog-list")
        XCTAssertTrue(exists("ask-rows"))
        shot("49-dialog-list")
        tap("key-esc")
        XCTAssertTrue(app.descendants(matching: .any).matching(identifier: "ask-rows").firstMatch
            .waitForNonExistence(timeout: 6), "the card stayed")
    }

    func testPlan() {
        open("plan")
        // Set as prose: the marks of Markdown are not on the screen.
        XCTAssertTrue(app.staticTexts["Retry with backoff"].waitForExistence(timeout: 10), "the plan is not set")
        XCTAssertFalse(app.staticTexts.matching(NSPredicate(format: "label CONTAINS '##'")).firstMatch.exists)
        XCTAssertTrue(app.buttons["allow"].exists, "a short plan is allowed where it is read")
        // A long line of code wraps: its end is on the screen while Allow is.
        let code = app.staticTexts.matching(NSPredicate(format: "label CONTAINS '--drop-old'")).firstMatch
        XCTAssertTrue(code.exists, "no code in the plan")
        XCTAssertLessThanOrEqual(code.frame.maxX, app.frame.maxX, "the code line runs out of view")
        shot("63-plan")
    }

    /// A finger down on one dialog's button, and another dialog in its place before the lift: the
    /// second one isn't answered unread.
    func testDialogThatChangesUnderAFinger() {
        open("dialog-moves")
        let first = app.buttons["key-1"]
        XCTAssertTrue(first.waitForExistence(timeout: 8))
        XCTAssertEqual(first.label, "Yes, proceed")
        // The stand-in computer shows the next dialog ten seconds after the start.
        first.press(forDuration: 12)
        Thread.sleep(forTimeInterval: 2)
        XCTAssertTrue(app.buttons["key-1"].exists, "the next dialog was answered unread")
        XCTAssertEqual(app.buttons["key-1"].label, "Delete it")
        shot("66-dialog-changed-under-a-finger")
    }

    func testDialogOnAWholeScreen() {
        open("dialog-long")
        XCTAssertTrue(app.buttons["key-1"].waitForExistence(timeout: 10))
        shot("57-dialog-long")
        open("dialog-esc")
        XCTAssertTrue(app.buttons["key-esc"].waitForExistence(timeout: 10))
        XCTAssertFalse(app.buttons["key-1"].exists, "a choice the computer doesn't offer")
        XCTAssertTrue(app.buttons["ask-terminal"].exists)
        shot("58-dialog-esc")
    }

    /// A long conversation with long answers, the keyboard up: what is sent is on the screen at once.
    func testSendInALongConversation() {
        open("long-talk")
        notNow()
        tap("session-claude")
        tap("message-field")
        for n in 1...10 {
            app.typeText("Say ok \(n)x")
            tap("send")
            let said = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "Say ok \(n)x")).firstMatch
            XCTAssertTrue(said.waitForExistence(timeout: 2) && said.isHittable, "sent \(n) is not on screen")
            if n == 10 { shot("65-sent-long") }
            Thread.sleep(forTimeInterval: 1)
        }
    }

    func testChangeToAFile() {
        open("edit")
        XCTAssertTrue(exists("ask-changed"))
        XCTAssertTrue(app.buttons["Show all changes"].exists)
        XCTAssertTrue(app.buttons["allow"].exists, "a file in the project is allowed from the card")
        shot("53-change")
        tap("ask-change")
        XCTAssertTrue(app.navigationBars.buttons["Close"].waitForExistence(timeout: 6))
        shot("54-change-whole")
        button("Close")
        notNow()
        tap("session-claude")
        XCTAssertTrue(exists("ask-change"), "no change on the card in the conversation")
        shot("55-change-conversation")

        open("edit-see")
        XCTAssertTrue(exists("show-whole"))
        XCTAssertFalse(app.buttons["allow"].exists, "Allow without having seen the change")
        shot("56-change-see-first")
        tap("show-whole")
        XCTAssertTrue(app.navigationBars.buttons["Close"].waitForExistence(timeout: 6))
        XCTAssertFalse(app.buttons["allow"].firstMatch.isHittable, "Allow before the end of the change")
        app.swipeUp(velocity: .fast)
        app.swipeUp(velocity: .fast)
        app.swipeUp(velocity: .fast)
        XCTAssertTrue(app.buttons["allow"].firstMatch.isHittable, "no Allow at the end")

        // An older computer says nothing about a change: then all of it has to be seen.
        open("edit-old")
        XCTAssertTrue(exists("show-whole"))
        XCTAssertFalse(app.buttons["allow"].exists, "Allow without having seen the change")

        // What has to be seen and has nothing to show is not allowed from the phone.
        open("edit-none")
        XCTAssertTrue(exists("ask-cut"))
        XCTAssertFalse(app.buttons["allow"].exists, "Allow for a change that shows nothing")

        // What the computer couldn't send all of is not allowed past the part that is there, either.
        open("edit-cut")
        XCTAssertTrue(exists("ask-cut"))
        XCTAssertFalse(app.buttons["allow"].exists, "Allow for a change that isn't all there")
        tap("ask-change")
        XCTAssertTrue(app.navigationBars.buttons["Close"].waitForExistence(timeout: 6))
        app.swipeUp(velocity: .fast)
        app.swipeUp(velocity: .fast)
        app.swipeUp(velocity: .fast)
        XCTAssertFalse(app.buttons["allow"].exists, "Allow under part of a change")
    }

    func testPage() throws {
        // The page names things on this computer: showing it may ask for none of them.
        let nobody = expectation(description: "nothing was asked for")
        nobody.isInverted = true
        nobody.assertForOverFulfill = false
        let listening = expectation(description: "listening")
        let listener = try NWListener(using: .tcp)
        listener.newConnectionHandler = { connection in
            nobody.fulfill()
            connection.cancel()
        }
        listener.stateUpdateHandler = { if case .ready = $0 { listening.fulfill() } }
        listener.start(queue: .global())
        defer { listener.cancel() }
        wait(for: [listening], timeout: 10)
        open("page", extra: ["-page-port", "\(try XCTUnwrap(listener.port).rawValue)"])
        notNow()
        tap("session-claude")
        // The file stands above its lines, where it is seen at once.
        let made = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Created'")).firstMatch
        XCTAssertTrue(made.waitForExistence(timeout: 6))
        made.tap()
        let line = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'Line 1 of'")).firstMatch
        XCTAssertTrue(line.waitForExistence(timeout: 6), "no lines")
        let card = app.descendants(matching: .any).matching(identifier: "file-tides.html").firstMatch
        XCTAssertTrue(card.isHittable && card.frame.maxY <= line.frame.minY, "the file is not above its lines")
        shot("51-made")
        made.tap()
        XCTAssertTrue(line.waitForNonExistence(timeout: 6))
        tap("file-tides.html")
        XCTAssertTrue(app.navigationBars["tides.html"].waitForExistence(timeout: 6), "no name over the page")
        XCTAssertTrue(app.webViews.staticTexts["Tides"].waitForExistence(timeout: 20), "the page did not come")
        wait(for: [nobody], timeout: 3)
        shot("52-page")
        button("Close")
        XCTAssertTrue(exists("file-tides.html"))
    }

    /// "Not now" counts for good, and so does going to the session. The question stays on its row and in its
    /// conversation.
    func testNotNowCountsForGood() {
        open("two-questions", extra: ["-keeps", "-forgets"])
        let question = app.staticTexts["Which branch should the release be cut from?"]
        XCTAssertTrue(question.waitForExistence(timeout: 6), "the longest wait isn't first")
        XCTAssertTrue(app.staticTexts["1 of 2"].exists)
        // Only the command has an Allow. The list behind the sheet shows both questions.
        XCTAssertFalse(exists("allow", timeout: 1), "the longest wait isn't first")
        // The second tap of a double one is for nothing, and not for the next question.
        Thread.sleep(forTimeInterval: 1.4)
        app.buttons["not-now"].firstMatch.doubleTap()
        XCTAssertTrue(exists("allow"), "the other one didn't come")
        XCTAssertFalse(app.staticTexts["1 of 2"].exists, "it counts the one that was put off")
        app.buttons.matching(NSPredicate(format: "label ENDSWITH %@", "shop")).firstMatch.tap()
        XCTAssertTrue(exists("back"))
        tap("back")
        XCUIDevice.shared.press(.home)
        app.activate()
        XCTAssertFalse(exists("not-now", timeout: 5), "one came again with the app")
        shot("16-put-off")
        open("two-questions", extra: ["-keeps"])
        XCTAssertFalse(exists("not-now", timeout: 5), "one came again once the app was ended")
        XCTAssertTrue(question.exists, "its row doesn't say it")
        tap("session-release")
        XCTAssertTrue(exists("ask-card"), "its conversation doesn't have it")
        XCTAssertFalse(exists("not-now", timeout: 1), "it came as a sheet")
        shot("16-still-there")
    }

    /// A swipe puts off what was seen. What waited behind it comes when the app is opened the next time.
    func testSwipedAwayBringsTheRestLater() {
        open("two-questions", extra: ["-keeps", "-forgets"])
        XCTAssertTrue(app.staticTexts["1 of 2"].waitForExistence(timeout: 6))
        app.staticTexts["1 of 2"].coordinate(withNormalizedOffset: .zero)
            .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.99)))
        XCTAssertFalse(exists("not-now", timeout: 4), "the sheet is still there")
        XCUIDevice.shared.press(.home)
        app.activate()
        XCTAssertTrue(exists("allow"), "nobody was shown the other one")
        XCTAssertFalse(app.staticTexts["1 of 2"].exists, "the one that was swiped away came again")
        shot("17-the-other-one")
        open("two-questions", extra: ["-keeps"])
        XCTAssertTrue(exists("allow"), "nobody was shown the other one once the app was ended")
        XCTAssertFalse(app.staticTexts["1 of 2"].exists, "the one that was swiped away came again once the app was ended")
    }

    /// The sheet goes with the computer that asks, and comes again with it.
    func testSheetComesBackWithItsComputer() {
        open("two-questions-away")
        let sheet = app.buttons["not-now"].firstMatch
        XCTAssertTrue(sheet.waitForExistence(timeout: 6))
        XCTAssertTrue(sheet.waitForNonExistence(timeout: 25), "it asks for a computer that is away")
        XCTAssertTrue(sheet.waitForExistence(timeout: 20), "nothing asks any more")
        XCTAssertTrue(app.staticTexts["Which branch should the release be cut from?"].exists, "the first one is lost")
        XCTAssertTrue(app.staticTexts["1 of 2"].exists)
    }

    /// A tapped notification leads to its question, and another session's doesn't come over that. It comes once
    /// the first is answered, or its page is left.
    func testNothingRisesOverATappedQuestion() {
        for way in ["allow", "back"] {
            open("two-questions", extra: ["-tapped"])
            XCTAssertTrue(app.staticTexts["1 of 2"].waitForExistence(timeout: 6), "nothing asks")
            XCTAssertTrue(exists("session-title", timeout: 10), "it didn't open")
            XCTAssertFalse(exists("not-now", timeout: 5), "another session's question is over it")
            XCTAssertTrue(app.staticTexts["npm run migrate -- --env staging"].firstMatch.isHittable, "its card is out of sight")
            if way == "allow" { shot("17-tapped") }
            tap(way)
            XCTAssertTrue(exists("not-now", timeout: 10), "the other question is lost: \(way)")
            XCTAssertTrue(app.staticTexts["Which branch should the release be cut from?"].exists)
        }
    }

    /// The computer's `kr` has only just started, and the question of the tapped notification comes some seconds
    /// after its page. Until then the other one doesn't come either.
    func testNothingRisesBeforeATappedQuestionIsThere() {
        open("two-questions-late", extra: ["-tapped"])
        XCTAssertTrue(exists("not-now"), "nothing asks")
        XCTAssertTrue(exists("session-title", timeout: 10), "it didn't open")
        XCTAssertTrue(app.staticTexts["npm run migrate -- --env staging"].firstMatch.waitForExistence(timeout: 15), "it never came")
        // It has another name than the notification, which is given up 15 seconds after the tap.
        XCTAssertFalse(exists("not-now", timeout: 14), "another session's question is over it")
        tap("back")
        XCTAssertTrue(exists("not-now", timeout: 10), "the other question is lost")
        // Somebody answered it at the computer before the tap, so it never comes.
        open("two-questions-over", extra: ["-tapped"])
        XCTAssertTrue(exists("not-now"), "nothing asks")
        XCTAssertTrue(exists("session-title", timeout: 10), "it didn't open")
        XCTAssertFalse(exists("not-now", timeout: 5), "the other question didn't wait")
        XCTAssertTrue(exists("not-now", timeout: 20), "the other question waits for one that is over")
    }

    /// In Terminal the sheet shows the tapped question, and "Not now" there lets the next one come.
    func testAnotherQuestionComesAfterNotNow() {
        open("asks-over-two", extra: ["-tapped-outside"])
        tap("session-claude")
        tap("pane-terminal")
        XCUIDevice.shared.press(.home)
        // Both come 20 seconds after the session was opened.
        Thread.sleep(forTimeInterval: 22)
        app.activate()
        XCTAssertTrue(exists("not-now", timeout: 10), "the tapped one didn't rise")
        XCTAssertTrue(app.staticTexts["npm run migrate -- --env staging"].firstMatch.exists, "it is another one")
        tap("not-now")
        XCTAssertTrue(
            app.staticTexts["Which branch should the release be cut from?"].firstMatch.waitForExistence(timeout: 8),
            "the other one waits for one that was put off")
    }

    /// Two wait in one session, and the notification of the later one is tapped. Somebody has just read that one,
    /// so Allow must not be on the other one's card.
    func testATappedQuestionComesBeforeAnOlderOne() {
        open("two-in-one", extra: ["-tapped"])
        XCTAssertTrue(app.staticTexts["1 of 2"].waitForExistence(timeout: 6), "nothing asks")
        XCTAssertTrue(exists("session-title", timeout: 10), "it didn't open")
        XCTAssertTrue(app.staticTexts["npm run migrate -- --env staging"].firstMatch.waitForExistence(timeout: 4), "it isn't the first")
        shot("17-tapped-first")
        tap("allow")
        XCTAssertTrue(
            app.staticTexts["Which branch should the release be cut from?"].firstMatch.waitForExistence(timeout: 10),
            "the older one is lost")
    }

    /// Somebody leaves the app with the list of commands, the photos or another session's page open, or in the
    /// middle of pairing. A session asks for something, its notification is tapped, and the question is what they see.
    func testATappedNotificationClosesWhatIsOpen() {
        for open in ["commands", "photos", "page", "pairing"] {
            self.open("asks-over", extra: ["-tapped-outside"])
            tap(open == "page" ? "session-codex" : "session-claude")
            if open == "page" {
                tap("file-tides.html")
                XCTAssertTrue(app.navigationBars["tides.html"].waitForExistence(timeout: 6), "the file didn't open")
            } else if open == "commands" {
                tap("all-commands")
                XCTAssertTrue(exists("palette-claude/model"), "no list")
            } else if open == "pairing" {
                tap("back")
                reach("add-machine")
                tap("add-machine")
                XCTAssertTrue(exists("close-pairing"), "no pairing screen")
            } else {
                tap("attach")
                button("Photo Library")
                // They come from the system, which names them differently in each version.
                Thread.sleep(forTimeInterval: 4)
                let field = app.descendants(matching: .any).matching(identifier: "message-field").firstMatch
                XCTAssertFalse(field.exists && field.isHittable, "no photos")
            }
            shot("17-open-\(open)")
            XCUIDevice.shared.press(.home)
            // The question comes 20 seconds after the session was opened.
            Thread.sleep(forTimeInterval: 20)
            app.activate()
            XCTAssertTrue(exists("allow", timeout: 10), "the question never came: \(open)")
            Thread.sleep(forTimeInterval: 2)
            shot("17-tapped-over-\(open)")
            let allow = app.descendants(matching: .any).matching(identifier: "allow").firstMatch
            guard inReach(allow) else {
                XCTFail("the question is out of sight: \(open)")
                continue
            }
            tap("allow")
            XCTAssertTrue(allow.waitForNonExistence(timeout: 6), "Allow did nothing: \(open)")
        }
    }

    /// Half a message, or half a line for a command: the question comes up, and the words are there afterwards.
    func testWordsStayWhenANotificationIsTapped() {
        for place in ["message", "command"] {
            open("asks-over", extra: ["-tapped-outside"])
            tap("session-claude")
            let command = "palette-claude/skill/sea:tides"
            if place == "message" {
                tap("message-field")
            } else {
                tap("all-commands")
                reach(command)
                tap(command)
                XCTAssertTrue(app.alerts.firstMatch.waitForExistence(timeout: 4), "no box")
            }
            app.typeText("Half of it")
            XCUIDevice.shared.press(.home)
            Thread.sleep(forTimeInterval: 20)
            app.activate()
            XCTAssertTrue(exists("allow", timeout: 10), "the question never came: \(place)")
            Thread.sleep(forTimeInterval: 2)
            shot("17-tapped-over-\(place)")
            let allow = app.descendants(matching: .any).matching(identifier: "allow").firstMatch
            guard inReach(allow) else {
                XCTFail("the question is out of sight: \(place)")
                continue
            }
            tap("allow")
            XCTAssertTrue(allow.waitForNonExistence(timeout: 6), "Allow did nothing: \(place)")
            if place == "message" {
                let field = app.descendants(matching: .any).matching(identifier: "message-field").firstMatch
                XCTAssertEqual(field.value as? String, "Half of it")
            } else {
                // It isn't offered while the agent works.
                tap("stop")
                XCTAssertTrue(exists("command-claude/model"), "it still works")
                tap("all-commands")
                reach(command)
                tap(command)
                let field = app.alerts.firstMatch.textFields.firstMatch
                XCTAssertTrue(field.waitForExistence(timeout: 4), "no box")
                XCTAssertEqual(field.value as? String, "Half of it")
            }
        }
    }

    /// The sheet shows another session's question as somebody leaves the app. After the tap it is the tapped one's
    /// page, with nothing over it.
    func testATappedQuestionTakesTheSheetsPlace() {
        open("two-questions", extra: ["-tapped-outside"])
        XCTAssertTrue(exists("not-now"), "nothing asks")
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 3)
        app.activate()
        XCTAssertTrue(exists("session-title", timeout: 10), "it didn't open")
        XCTAssertFalse(exists("not-now", timeout: 5), "another session's question is over it")
        shot("17-tapped-over-the-sheet")
        XCTAssertTrue(inReach(app.descendants(matching: .any).matching(identifier: "allow").firstMatch), "it is out of sight")
        tap("allow")
        XCTAssertTrue(exists("not-now", timeout: 10), "the other question is lost")
    }

    /// The sheet waits under a file, and comes once that is closed.
    func testSheetWaitsUnderAFile() {
        open("asks-over")
        tap("session-codex")
        tap("file-tides.html")
        XCTAssertTrue(app.navigationBars["tides.html"].waitForExistence(timeout: 6), "the file didn't open")
        // The question comes 20 seconds after the session was opened.
        XCTAssertFalse(exists("not-now", timeout: 25), "the sheet rose over a file")
        shot("17-under-a-file")
        button("Close")
        XCTAssertTrue(exists("not-now"), "the question was lost behind the file")
    }

    /// Puts the cursor into the message field. Where it already is, one more tap brings up iOS's own menu,
    /// which lies over the commands.
    private func write() {
        if !app.keyboards.firstMatch.exists { tap("message-field") }
    }

    /// A question that comes while a box asks for a line waits for the box, and comes once that is
    /// gone: sent or not, and also when the keyboard was up before it.
    func testQuestionComesAfterABox() {
        open("asks-later")
        tap("session-shell")
        for button in ["Cancel", "Start less"] {
            write()
            app.typeText("ls")
            tap("send")
            write()
            tap("command-start/less")
            let box = app.alerts.firstMatch
            XCTAssertTrue(box.waitForExistence(timeout: 4), "no box")
            app.typeText("notes")
            XCTAssertFalse(exists("allow", timeout: 9), "the question came over the box")
            XCTAssertEqual(box.textFields.firstMatch.value as? String, "notes")
            box.buttons[button].tap()
            XCTAssertTrue(exists("allow"), "the question was lost behind the box: \(button)")
            shot("18-after-the-box")
            tap("deny")
            XCTAssertTrue(app.descendants(matching: .any).matching(identifier: "allow").firstMatch
                .waitForNonExistence(timeout: 6))
        }
    }

    /// Somebody types, and a question of another session waits for the end of that.
    private func typeWhileAQuestionWaits() {
        open("asks-later")
        tap("session-shell")
        write()
        app.typeText("ls")
        tap("send")
        write()
        // It comes some seven seconds after the message.
        XCTAssertFalse(exists("allow", timeout: 10), "the question came over the typing")
    }

    /// A command that asks for a line ends the typing too. Its box comes all the same, and the question that
    /// waited once that is gone.
    func testBoxComesBeforeAWaitingQuestion() {
        typeWhileAQuestionWaits()
        tap("command-start/less")
        let box = app.alerts.firstMatch
        XCTAssertTrue(box.waitForExistence(timeout: 4), "no box")
        app.typeText("notes")
        XCTAssertFalse(exists("allow", timeout: 3), "the question came over the box")
        XCTAssertEqual(box.textFields.firstMatch.value as? String, "notes")
        box.buttons["Cancel"].tap()
        XCTAssertTrue(exists("allow"), "the question was lost behind the box")
    }

    /// The same for the list of all commands.
    func testListComesBeforeAWaitingQuestion() {
        typeWhileAQuestionWaits()
        tap("all-commands")
        XCTAssertTrue(exists("palette-start/less"), "no list")
        XCTAssertFalse(exists("allow", timeout: 3), "the question came over the list")
        app.swipeDown(velocity: .fast)
        XCTAssertTrue(exists("allow"), "the question was lost behind the list")
    }

    /// What a web page or a rich text app copies comes with more than its words. The words are what
    /// is pasted, and a picture and a file still attach.
    func testPasteKeepsWords() {
        open("demo")
        notNow()
        tap("session-claude")
        let field = app.textViews["message-field"]
        XCTAssertTrue(field.waitForExistence(timeout: 6))
        field.tap()
        let plain = UTType.utf8PlainText.identifier
        let address = URL(string: "https://example.org/read")!
        let copies: [(String, [String: Any])] = [
            ("from a page", [plain: "from a page", "com.apple.webarchive": Data("<p>".utf8)]),
            (address.absoluteString, [plain: address.absoluteString, UTType.url.identifier: address]),
            ("from a letter", [plain: "from a letter", "com.apple.flat-rtfd": Data("x".utf8)]),
            ("from a chat", [plain: "from a chat", UTType.html.identifier: "<b>x</b>", "org.example.message": Data()]),
            ("https://example.org/bare", [UTType.url.identifier: URL(string: "https://example.org/bare")!]),
        ]
        let files = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Remove "))
        for (words, item) in copies {
            copy([item])
            paste(into: field)
            let there = NSPredicate(format: "value CONTAINS %@", words)
            let came = XCTNSPredicateExpectation(predicate: there, object: field)
            XCTAssertEqual(XCTWaiter.wait(for: [came], timeout: 4), .completed, "lost: \(words)")
            XCTAssertEqual(files.count, 0, "attached instead: \(words)")
        }
        shot("18-pasted-words")
        let size = CGSize(width: 8, height: 8)
        let picture = UIGraphicsImageRenderer(size: size).pngData { $0.fill(CGRect(origin: .zero, size: size)) }
        copy([[UTType.png.identifier: picture]])
        paste(into: field)
        XCTAssertTrue(files.firstMatch.waitForExistence(timeout: 6), "a picture did not attach")
        copy([[UTType.pdf.identifier: Data("%PDF-1.4".utf8)]])
        paste(into: field)
        let two = XCTNSPredicateExpectation(predicate: NSPredicate(format: "count == 2"), object: files)
        XCTAssertEqual(XCTWaiter.wait(for: [two], timeout: 6), .completed, "a file did not attach")
        shot("18-pasted-files")
    }

    /// Only the app in front may write to the clipboard.
    private func copy(_ items: [[String: Any]]) {
        XCUIApplication(bundleIdentifier: Bundle.main.bundleIdentifier ?? "").activate()
        // It learns that it is in front only while this thread is free.
        let late = Date.now + 5
        while UIApplication.shared.applicationState != .active, .now < late {
            RunLoop.current.run(until: .now + 0.1)
        }
        UIPasteboard.general.items = items
        app.activate()
    }

    private func paste(into field: XCUIElement) {
        field.press(forDuration: 1.2)
        let item = app.menuItems["Paste"]
        XCTAssertTrue(item.waitForExistence(timeout: 4), "no Paste in the menu")
        item.tap()
    }

    /// The system ends the app behind the person's back: what was half written is still there.
    func testHalfWrittenMessageOutlivesTheApp() {
        open("demo", extra: ["-keeps"])
        notNow()
        tap("session-claude")
        tap("message-field")
        app.typeText("Half of a thought")
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 2)
        app.terminate()
        app.launch()
        let field = app.textViews["message-field"]
        XCTAssertTrue(field.waitForExistence(timeout: 8), "not back in the session")
        XCTAssertEqual(field.value as? String, "Half of a thought")
        field.tap()
        app.typeText(", and the rest")
        XCTAssertEqual(field.value as? String, "Half of a thought, and the rest")
        shot("19-after-the-app-ended")
    }

    /// What was written in the sheet over the Terminal stands in the conversation's card too.
    func testWordsFromTheSheetStandInTheCard() {
        open("asks-over")
        tap("session-claude")
        tap("pane-terminal")
        XCTAssertTrue(exists("not-now", timeout: 25), "the question didn't rise over the Terminal")
        tap("more-answers")
        button("Tell it what to do instead")
        let field = app.descendants(matching: .any).matching(identifier: "deny-say")
            .matching(NSPredicate(format: "elementType == %d OR elementType == %d",
                                  XCUIElement.ElementType.textField.rawValue, XCUIElement.ElementType.textView.rawValue))
            .firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 4))
        app.typeText("Use staging")
        XCTAssertEqual(field.value as? String, "Use staging")
        app.staticTexts["Needs you"].firstMatch.coordinate(withNormalizedOffset: .zero)
            .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.99)))
        XCTAssertFalse(exists("not-now", timeout: 3), "the sheet is still there")
        tap("pane-conversation")
        XCTAssertTrue(field.waitForExistence(timeout: 4), "the card knows nothing of it")
        XCTAssertEqual(field.value as? String, "Use staging")
        shot("19-from-the-sheet")
    }

    /// Words that gave way to a choice in the sheet over the Terminal don't come back on the card, and so aren't
    /// sent with it.
    func testAChoiceInTheSheetTakesTheWordsAway() {
        open("asks-over-choice")
        tap("session-claude")
        let field = ownAnswer(0)
        XCTAssertTrue(field.waitForExistence(timeout: 25), "no question")
        sleep(2)
        drag(to: field, "the field")
        sleep(1)
        field.tap()
        app.typeText("Both of them")
        XCTAssertEqual(field.value as? String, "Both of them")
        tap("pane-terminal")
        XCTAssertTrue(exists("not-now", timeout: 10), "the question didn't rise over the Terminal")
        sleep(2)
        XCTAssertEqual(field.value as? String, "Both of them", "the sheet knows nothing of it")
        let choice = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "After tax")).firstMatch
        choice.tap()
        XCTAssertNotEqual(field.value as? String, "Both of them", "both are chosen")
        app.staticTexts["Claude Code asks"].firstMatch.coordinate(withNormalizedOffset: .zero)
            .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.99)))
        XCTAssertFalse(exists("not-now", timeout: 3), "the sheet is still there")
        tap("pane-conversation")
        XCTAssertTrue(field.waitForExistence(timeout: 4))
        XCTAssertNotEqual(field.value as? String, "Both of them", "the words are back")
        XCTAssertTrue(choice.isSelected, "the choice is lost")
        shot("19-a-choice-from-the-sheet")
    }

    /// An answer that was half written in the app before the update is still there after it.
    func testHalfWrittenAnswerOutlivesAnUpdate() {
        open("one-question", extra: ["-keeps", "-forgets"])
        let field = ownAnswer(0)
        drag(to: field, "the field")
        sleep(2)
        field.tap()
        app.typeText("Half of a thought")
        XCUIDevice.shared.press(.home)
        Thread.sleep(forTimeInterval: 2)
        open("one-question", extra: ["-keeps", "-older"])
        XCTAssertTrue(field.waitForExistence(timeout: 8), "the question didn't rise")
        XCTAssertEqual(field.value as? String, "Half of a thought")
        shot("19-after-an-update")
    }

    /// Claude Code's session, opened from the question sheet over the terminal's.
    private func openOverIt() {
        open("asks-over")
        tap("session-shell")
        let link = app.buttons.matching(NSPredicate(format: "label ENDSWITH %@", "shop")).firstMatch
        XCTAssertTrue(link.waitForExistence(timeout: 30), "no sheet")
        link.tap()
        XCTAssertTrue(exists("session-title"))
    }

    /// As in the agents' own terminals.
    func testSingleLineBreaksStay() {
        open("lines")
        notNow()
        tap("session-claude")
        for text in ["Tests: 12 passed\nLint: clean", "The first line.\nThe second line.", "In two lines", "prices"] {
            XCTAssertTrue(app.staticTexts[text].waitForExistence(timeout: 6), "not as written: \(text)")
        }
        let point = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "A point\nand more of it"))
        XCTAssertTrue(point.firstMatch.exists, "a point lost its line break")
        shot("44-line-breaks")
    }

    /// What agents say to each other is wrapped and read from its top, and all of it is there.
    func testWordsOfAgents() {
        open("agents")
        notNow()
        tap("session-claude")
        let words = { [app] (part: String) in
            app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", part)).firstMatch
        }
        button("Message to reviewer: The branch is ready")
        let first = words("is ready for you. Please read")
        XCTAssertTrue(first.waitForExistence(timeout: 6), "the message didn't open")
        XCTAssertLessThanOrEqual(first.frame.maxX, app.frame.maxX, "a paragraph runs out of the screen")
        XCTAssertGreaterThan(first.frame.height, 50, "a paragraph stands on one line")
        shot("44-message-to-agent")
        button("Message to reviewer: The branch is ready")
        XCTAssertTrue(first.waitForNonExistence(timeout: 6))

        let report = app.buttons["Subagent finished: Check the page of orders"].firstMatch
        let stood = report.frame.minY
        button("Subagent finished: Check the page of orders")
        XCTAssertTrue(words("The page of orders is safe, but").waitForExistence(timeout: 6), "the report didn't open")
        XCTAssertLessThanOrEqual(report.frame.minY, stood + 1, "the row went down")
        XCTAssertTrue(words("The page of orders is safe, but").isHittable, "the report isn't at its top")
        shot("44-report")
        let all = app.buttons["Show all"].firstMatch
        roll(to: all)
        // It goes on where its start ends, and the page stays where it is.
        let last = words("Order 8")
        let place = last.frame.minY
        all.tap()
        XCTAssertTrue(words("Order 9").waitForExistence(timeout: 6), "it doesn't go on")
        shot("44-report-goes-on")
        XCTAssertEqual(last.frame.minY, place, accuracy: 1, "the page jumped")
        let end = words("That is all that I found.")
        roll(to: end)
        XCTAssertTrue(end.isHittable, "the end of the report isn't there")
        shot("44-report-end")
    }

    /// One that would hold up the app has its first part in the conversation, and all of it on a page of its own.
    func testLongWordsOfAgents() {
        open("agents", extra: ["-orders", "300"])
        notNow()
        let (all, close) = openLongReport()
        // The row under the page begins with the same words.
        let starts = app.staticTexts.matching(identifier: "The page of orders is safe, but two of its calls are slow.")
        let start = starts.element(boundBy: starts.count - 1)
        XCTAssertTrue(start.wait(for: \.isHittable, toEqual: true, timeout: 3), "the page doesn't begin at its top")
        shot("44-long-page")
        let end = app.staticTexts["That is all that I found."].firstMatch
        for _ in 0..<80 where !(end.exists && end.isHittable) { app.swipeUp(velocity: .fast) }
        XCTAssertTrue(end.isHittable, "the end of the report isn't there")
        close.tap()
        XCTAssertTrue(close.waitForNonExistence(timeout: 6))
        XCTAssertTrue(all.isHittable, "the conversation moved meanwhile")
    }

    /// Until it stands above the question that covers the end of the page: iOS says of what lies under that, too,
    /// that it can be tapped.
    private func roll(to element: XCUIElement) {
        let card = app.descendants(matching: .any).matching(identifier: "ask-card").firstMatch
        for _ in 0..<40 {
            if inReach(element), !card.exists || element.frame.maxY < card.frame.minY { return }
            app.swipeUp(velocity: element.exists && element.frame.minY < 2 * app.frame.height ? .default : .fast)
        }
    }

    /// To the page of its own that a very long report has: the button that led there, and the one that closes it.
    private func openLongReport() -> (all: XCUIElement, close: XCUIElement) {
        tap("session-claude")
        button("Subagent finished: Check the page of orders")
        let all = app.buttons["Show all"].firstMatch
        roll(to: all)
        all.tap()
        XCTAssertTrue(app.staticTexts["Order 9"].waitForExistence(timeout: 6), "it doesn't go on")
        roll(to: all)
        shot("44-long-first")
        XCTAssertFalse(app.staticTexts["Order 300"].exists, "all of it is drawn at once")
        all.tap()
        let close = app.buttons["Close"].firstMatch
        XCTAssertTrue(close.waitForExistence(timeout: 6), "no page of its own")
        return (all, close)
    }

    /// A session asks while somebody has left the app with a very long report open. Its notification closes the report.
    func testATappedNotificationClosesALongReport() {
        open("asks-over", extra: ["-tapped-outside", "-orders", "300"])
        let close = openLongReport().close
        XCUIDevice.shared.press(.home)
        // The question comes 20 seconds after the session was opened.
        Thread.sleep(forTimeInterval: 20)
        app.activate()
        let allow = app.descendants(matching: .any).matching(identifier: "allow").firstMatch
        XCTAssertTrue(allow.waitForExistence(timeout: 10), "the question never came")
        XCTAssertTrue(close.waitForNonExistence(timeout: 6), "the report still lies over it")
        shot("17-tapped-over-report")
        tap("allow")
        XCTAssertTrue(allow.waitForNonExistence(timeout: 6), "Allow did nothing")
    }

    /// A list of tasks has boxes, and a screen reader says what they mean.
    func testListOfTasks() {
        open("lines")
        notNow()
        tap("session-claude")
        let heard = { [app] (words: String) in
            app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", words)).firstMatch
        }
        for words in ["To do: Buy milk at the shop", "Done: Call the bank", "To do: Ask for the new card"] {
            XCTAssertTrue(heard(words).waitForExistence(timeout: 6), "no \(words)")
        }
        let marks = app.staticTexts.matching(NSPredicate(format: "label CONTAINS '[ ] Buy' OR label CONTAINS '[x] Call'"))
        XCTAssertFalse(marks.firstMatch.exists, "the marks of the boxes are on the screen")
        for words in ["[y] is no box", "[x] is code"] {
            XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", words))
                .firstMatch.exists, "no \(words)")
        }
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS '[ ] keeps its number'"))
            .firstMatch.exists)
        shot("44-tasks")
    }

    /// Two agents at rest in one folder read the same but for what each was asked last.
    func testWhatAnAgentAtRestWasAsked() {
        open("demo")
        notNow()
        let row = app.descendants(matching: .any).matching(identifier: "session-site").firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 6))
        XCTAssertTrue(row.label.contains("Add a pricing page"), "the row says only: \(row.label)")
        tap("session-claude")
        tap("session-title")
        let entry = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Claude Code · site")).firstMatch
        XCTAssertTrue(entry.waitForExistence(timeout: 6), "the menu doesn't have it")
        shot("48-asked-menu")
        // Before iOS 27 a test sees only the first line of what is in a menu.
        if #available(iOS 27, *) {
            XCTAssertTrue(entry.label.contains("Add a pricing page"), "the menu says only: \(entry.label)")
        }
    }

    /// A screen that moved to the session under it, and went back: that session is still followed.
    func testBackFromAMoveStaysFollowed() {
        openOverIt()
        // Its page still glides in, and a tap on it would go nowhere.
        let title = app.descendants(matching: .any).matching(identifier: "session-title").firstMatch
        XCTAssertTrue(title.wait(for: \.isHittable, toEqual: true, timeout: 5), "the title can't be tapped")
        title.tap()
        app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Terminal · shop")).firstMatch.tap()
        Thread.sleep(forTimeInterval: 1)
        tap("back")
        Thread.sleep(forTimeInterval: 1)
        tap("message-field")
        app.typeText("date")
        tap("send")
        let ran = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "date: done"))
        XCTAssertTrue(ran.firstMatch.waitForExistence(timeout: 8), "nothing of what ran came")
        shot("20-back-and-followed")
    }

    /// Ending says what it stops, and of an agent that can take up its conversation again, that too.
    func testEndingSaysWhatGoesOn() {
        open("quiet")
        let says = { [app] (words: String) in
            app.staticTexts.matching(NSPredicate(format: "label == %@", words)).firstMatch
        }
        pull("session-site")
        tap("session-site")
        tap("session-title")
        button("End session")
        let all = "Claude Code stops. You can continue this conversation later."
        XCTAssertTrue(says(all).waitForExistence(timeout: 4), "it doesn't say that it can go on")
        XCTAssertTrue(says("End this session?").exists)
        shot("92-end-an-agent")
        // At work it doesn't offer to take one up, and it can all the same.
        open("stream-pause")
        tap("session-claude")
        XCTAssertTrue(exists("command-claude/model"))
        tap("message-field")
        app.typeText("Go on")
        tap("send")
        XCTAssertTrue(exists("stop"))
        tap("session-title")
        button("End session")
        XCTAssertTrue(says(all).waitForExistence(timeout: 4), "it doesn't say so of one that works")
        // A program that keeps no conversation says only that it stops.
        open("nano")
        pull("session-nano")
        tap("session-nano")
        tap("session-title")
        button("End session")
        XCTAssertTrue(says("nano stops.").waitForExistence(timeout: 4), "it doesn't say what stops")
        shot("92-end-nano")
    }

    /// "End session" on a session opened over another goes back one screen, not two.
    func testEndingGoesBackOneScreen() {
        openOverIt()
        tap("session-title")
        button("End session")
        Thread.sleep(forTimeInterval: 1)
        button("End session")
        Thread.sleep(forTimeInterval: 3)
        let title = app.descendants(matching: .any).matching(identifier: "session-title").firstMatch
        XCTAssertTrue(title.exists, "went back to the list")
        XCTAssertTrue(title.label.hasPrefix("Terminal"), title.label)
        shot("21-one-back")
    }

    /// A tap that the computer hasn't answered after a while says so, and stops saying it.
    func testLateAnswerSaysSo() {
        open("late")
        notNow()
        tap("session-site")
        tap("command-claude/ultracode")
        let line = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "answered yet")).firstMatch
        XCTAssertTrue(line.waitForExistence(timeout: 8), "nothing was said")
        // A failure's line goes after four seconds. This one is true for longer than that.
        Thread.sleep(forTimeInterval: 5)
        XCTAssertTrue(line.exists, "it went while the computer still hadn't answered")
        shot("22-not-answered-yet")
        XCTAssertTrue(line.waitForNonExistence(timeout: 10), "it stayed")
    }

    /// What was for a program that has left can be copied, not sent to whatever is there now.
    func testCopyWhereItsProgramHasLeft() {
        open("left")
        notNow()
        tap("session-shell")
        tap("message-field")
        app.typeText("date")
        tap("send")
        XCTAssertTrue(app.buttons["Delete"].waitForExistence(timeout: 6))
        XCTAssertFalse(app.buttons["Send again"].exists)
        app.buttons["Copy"].tap()
        XCTAssertTrue(app.buttons["Copied"].waitForExistence(timeout: 4))
        shot("23-copy-not-send-again")
    }

    /// A message that failed stays where it did, and what comes later goes below it.
    func testWhatComesLaterGoesBelowAFailedMessage() {
        open("demo")
        notNow()
        tap("session-shell")
        tap("message-field")
        app.typeText("refuse this")
        tap("send")
        let delete = app.buttons["Delete"]
        XCTAssertTrue(delete.waitForExistence(timeout: 6))
        app.typeText("date")
        tap("send")
        let answer = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'date: done'")).firstMatch
        XCTAssertTrue(answer.waitForExistence(timeout: 6))
        XCTAssertGreaterThan(answer.frame.minY, delete.frame.maxY)
        shot("24-failed-above-the-answer")
        // Sent again, it is the newest.
        app.buttons["Send again"].tap()
        let below = NSPredicate { [self] _, _ in delete.exists && delete.frame.minY > answer.frame.maxY && app.buttons["Send again"].isHittable }
        expectation(for: below, evaluatedWith: nil)
        waitForExpectations(timeout: 6)
        shot("25-failed-again-below-the-answer")
    }

    func testCards() {
        open("demo")
        notNow()
        tap("session-claude")
        app.swipeDown()
        if exists("web-card", timeout: 3) {
            tap("web-card")
            Thread.sleep(forTimeInterval: 4)
            shot("50-web")
            button("Close")
        }
        tap("file-discount-flow.png")
        Thread.sleep(forTimeInterval: 15)
        shot("51-quicklook")
    }

    func testStates() {
        open("nothing")
        shot("60-nothing-runs")
        open("connecting")
        notNow()
        shot("61-connecting")
        open("removed")
        shot("62-removed-and-old")
        open("many")
        notNow()
        shot("63-many")
        open("long")
        notNow()
        shot("64-long-names")
        tap("session-claude")
        shot("65-long-title")
        open("quiet")
        shot("66-working-row")
        open("faster")
        tap("allow")
        XCTAssertTrue(exists("already-answered"))
        shot("67-somebody-faster")
        open("errors")
        tap("allow")
        XCTAssertTrue(exists("answer-failed"))
        shot("68-answer-failed")
        open("newapp")
        notNow()
        XCTAssertTrue(exists("start-new"))
        shot("69-new-app")
    }

    /// With the largest text a person still gets to the end of what is asked, answers it, writes, stops
    /// what works, opens a file and comes back.
    func testLargestText() {
        let large = ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"]
        open("empty", extra: large)
        shot("70-welcome-largest")
        open("demo", extra: large)
        XCTAssertTrue(exists("ask-card"))
        shot("71-needs-you-largest")
        pull("allow")
        XCTAssertTrue(app.buttons["deny"].firstMatch.isHittable, "Deny isn't in view with Allow")
        shot("72-needs-you-largest-end")
        pull("not-now")
        tap("not-now")
        notNow()
        shot("73-machines-largest")

        pull("session-claude")
        tap("session-claude")
        XCTAssertTrue(exists("ask-card"))
        pull("allow")
        XCTAssertTrue(app.buttons["deny"].firstMatch.isHittable, "Deny isn't in view with Allow in the session")
        shot("74-card-largest")
        tap("allow")
        XCTAssertTrue(app.buttons["allow"].firstMatch.waitForNonExistence(timeout: 10), "the card stays")
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'Allowed'"))
            .firstMatch.waitForExistence(timeout: 6), "it wasn't allowed")
        pull("file-discount-flow.png", down: true)
        tap("file-discount-flow.png")
        let back = app.buttons["back"].firstMatch
        XCTAssertTrue(back.wait(for: \.isHittable, toEqual: false, timeout: 20), "the file didn't open")
        shot("75-file-largest")
        // iOS shows the file, and a test can't see into that. Its X is in the corner, since iOS 27 the left
        // one, and where it has gone a tap brings it back.
        let cross = if #available(iOS 27, *) { 36.0 } else { app.frame.width - 36 }
        for _ in 0..<4 where !back.isHittable {
            app.coordinate(withNormalizedOffset: .zero)
                .withOffset(CGVector(dx: cross, dy: back.frame.midY)).tap()
            _ = back.wait(for: \.isHittable, toEqual: true, timeout: 4)
        }
        XCTAssertTrue(back.isHittable, "no way back from the file")
        tap("back")

        pull("session-codex")
        tap("session-codex")
        XCTAssertTrue(app.buttons["stop"].firstMatch.wait(for: \.isHittable, toEqual: true, timeout: 8), "no Stop")
        tap("message-field")
        app.typeText("Say when the tests are green")
        XCTAssertTrue(app.buttons["send-now"].firstMatch.isHittable, "Interrupt and send is out of reach")
        XCTAssertTrue(app.buttons["stop"].firstMatch.isHittable, "Stop is out of reach while something is written")
        shot("76-typing-largest")
        tap("send-queue")
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'tests are green'"))
            .firstMatch.waitForExistence(timeout: 6), "what was sent isn't there")
        tap("back")
        XCTAssertTrue(exists("tab-settings"))
    }

    /// The next question of a dialog begins at its start, also where the person had scrolled to the
    /// answers of the one before.
    func testNextQuestionAtItsStart() {
        open("dialog-moves", extra: ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"])
        XCTAssertTrue(exists("ask-card"))
        pull("not-now")
        let next = app.staticTexts["Claude Code asks before it deletes"].firstMatch
        XCTAssertTrue(next.waitForExistence(timeout: 14))
        Thread.sleep(forTimeInterval: 1)
        shot("78-next-question")
        XCTAssertTrue(next.isHittable, "the next question is above the screen, and its answers are on it")
    }

    /// What a computer that was away last had isn't listed while it is looked for again: its rows would
    /// go once more, perhaps under a finger.
    func testAwayWhileItIsLookedFor() {
        open("demo", extra: ["-keeps", "-forgets"])
        XCTAssertTrue(exists("not-now"))
        open("connecting", extra: ["-keeps"])
        notNow()
        pull(app.staticTexts["MacBook Air"].firstMatch, "the computer that was away")
        shot("84-looked-for")
        let old = app.descendants(matching: .any).matching(identifier: "session-old").firstMatch
        XCTAssertFalse(old.exists, "it shows what may go again")
        XCTAssertTrue(exists("session-build"), "one that was there lost its sessions")
    }

    /// A page that somebody opened is read and closed. It isn't a question: nothing says that it waits.
    func testPageThatSomebodyOpened() {
        open("opened-page")
        XCTAssertFalse(exists("not-now", timeout: 3), "it rose as a question")
        let row = app.descendants(matching: .any).matching(identifier: "session-claude").firstMatch
        XCTAssertFalse(row.label.contains("Needs you"), row.label)
        shot("94-page-list")
        tap("session-claude")
        let name = app.staticTexts["page-name"].firstMatch
        XCTAssertTrue(name.waitForExistence(timeout: 6))
        XCTAssertEqual(name.label, "Usage")
        XCTAssertFalse(app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'waiting for you'")).firstMatch.exists)
        XCTAssertTrue(app.staticTexts["Current session"].firstMatch.isHittable, "it doesn't begin at its top")
        shot("94-page")
        // A long row wraps under its own first letter, and nothing runs out at the side.
        let long = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Long conversations'")).firstMatch
        let short = app.staticTexts["Resets at 14:00"].firstMatch
        XCTAssertTrue(long.exists)
        XCTAssertLessThanOrEqual(long.frame.maxX, app.frame.maxX - 8, "a row runs out of the card")
        XCTAssertGreaterThan(long.frame.height, short.frame.height * 2, "a long row is cut")
        XCTAssertEqual(long.frame.minX, short.frame.minX, accuracy: 1)
        let close = app.buttons["page-close"].firstMatch
        XCTAssertTrue(close.isHittable, "Close isn't in reach")
        // Nothing is above, and the key for it keeps its place.
        XCTAssertTrue(app.buttons["page-pagedown"].isEnabled)
        XCTAssertFalse(app.buttons["page-pageup"].isEnabled)
        // On its side the phone still shows some of the rows.
        XCUIDevice.shared.orientation = .landscapeLeft
        defer { XCUIDevice.shared.orientation = .portrait }
        XCTAssertTrue(close.waitForExistence(timeout: 4))
        let third = app.staticTexts["Resets at 14:00"].firstMatch
        XCTAssertTrue(third.waitForExistence(timeout: 4) && third.isHittable, "there is no room for the rows")
        XCTAssertTrue(close.isHittable, "Close isn't in reach on its side")
        shot("94-page-on-its-side")
        XCUIDevice.shared.orientation = .portrait
        // Its numbers change by themselves: who has scrolled stays there.
        let last = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH '24 Dec'")).firstMatch
        let (low, high) = (CGVector(dx: 0.5, dy: 8), CGVector(dx: 0.5, dy: 2))
        for _ in 0..<16 where !last.isHittable {
            name.coordinate(withNormalizedOffset: low)
                .press(forDuration: 0.05, thenDragTo: name.coordinate(withNormalizedOffset: high))
        }
        XCTAssertTrue(last.isHittable, "the end of the page is out of reach")
        let stood = last.frame.minY
        XCTAssertTrue(app.staticTexts["████░░░░░░  39% used"].firstMatch.waitForExistence(timeout: 45), "no new numbers")
        XCTAssertEqual(last.frame.minY, stood, accuracy: 2, "it moved away from what is read")
        // After a key it is read from the top again.
        tap("page-pagedown")
        let further = app.staticTexts["The month before"].firstMatch
        XCTAssertTrue(further.waitForExistence(timeout: 6), "no next part")
        XCTAssertTrue(further.wait(for: \.isHittable, toEqual: true, timeout: 3), "the next part doesn't begin at its top")
        XCTAssertTrue(app.buttons["page-pageup"].isEnabled)
        XCTAssertFalse(app.buttons["page-pagedown"].isEnabled)
        tap("page-right")
        XCTAssertTrue(app.staticTexts["Version   2.1.358"].firstMatch.waitForExistence(timeout: 6), "no next tab")
        XCTAssertEqual(name.label, "Status")
        XCTAssertFalse(app.buttons["page-pagedown"].exists, "a key that does nothing there")
        XCTAssertFalse(app.descendants(matching: .any).matching(identifier: "answer-failed").firstMatch.exists)
        shot("94-page-next")
        tap("page-left")
        XCTAssertTrue(app.staticTexts["Current session"].firstMatch.waitForExistence(timeout: 6), "no tab before")
        close.tap()
        XCTAssertTrue(name.waitForNonExistence(timeout: 6), "it stays")
        shot("94-page-closed")
    }

    /// A question goes before a page that was there first, and the page isn't one more that waits.
    func testQuestionBeforeAPage() {
        open("page-and-question")
        XCTAssertTrue(exists("not-now"), "the question didn't rise")
        notNow()
        tap("session-claude")
        let allow = app.buttons["allow"].firstMatch
        XCTAssertTrue(allow.waitForExistence(timeout: 6), "the page hides the question")
        XCTAssertFalse(app.staticTexts["page-name"].exists)
        XCTAssertFalse(app.staticTexts["1 more after this"].exists)
        shot("94-question-first")
        // A card takes no touch right after it came.
        sleep(1)
        allow.tap()
        XCTAssertTrue(app.staticTexts["page-name"].firstMatch.waitForExistence(timeout: 6), "the page is gone too")
    }

    /// Without a network the phone says that it is the phone, on the list and in a session, and what was
    /// there stays to be read.
    func testPhoneWithoutANetwork() {
        open("no-network")
        let says = app.staticTexts.matching(NSPredicate(format: "label ENDSWITH 'Your phone is offline'")).firstMatch
        XCTAssertTrue(says.waitForExistence(timeout: 6), "the list doesn't say it")
        XCTAssertFalse(exists("not-now", timeout: 2), "a question rose that can't be answered")
        shot("93-offline-list")
        tap("session-claude")
        XCTAssertTrue(exists("session-title"))
        let notice = app.descendants(matching: .any).matching(identifier: "link-notice").firstMatch
        XCTAssertTrue(notice.waitForExistence(timeout: 6), "the session says nothing")
        XCTAssertEqual(notice.label, "Your phone is offline")
        XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'discount-flow.png'"))
            .firstMatch.waitForExistence(timeout: 6), "what was there is gone")
        shot("93-offline-session")
    }

    /// Nor does the menu behind a session's title offer what is on a computer that is off.
    func testTitleLeavesOutAComputerThatIsOff() {
        open("demo")
        notNow()
        tap("session-shell")
        tap("session-title")
        let named = { [app] (words: String) in
            app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", words)).firstMatch
        }
        XCTAssertTrue(named("build-box").waitForExistence(timeout: 6))
        shot("90-title-menu")
        XCTAssertFalse(named("MacBook Air").exists, "it offers what is on a computer that is off")
        XCTAssertTrue(app.buttons["End session"].firstMatch.exists)
    }

    /// Where everything is done, the sessions used last still stand in the list.
    func testQuietSessionsStand() {
        open("evening")
        XCTAssertTrue(exists("session-e0"))
        XCTAssertTrue(exists("session-e4"))
        XCTAssertFalse(app.descendants(matching: .any).matching(identifier: "session-e5").firstMatch.exists)
        let rest = app.buttons["folded-Studio Mac"].firstMatch
        XCTAssertTrue(rest.label.contains("3 more, idle or finished"), rest.label)
        shot("83-evening")
        pull(rest, "the rest")
        rest.tap()
        pull(app.descendants(matching: .any).matching(identifier: "session-e7").firstMatch, "session-e7")
    }

    /// A row that is a button takes a tap also where it is empty.
    func testRowsTakeATapInTheirMiddle() {
        open("quiet")
        let add = app.buttons["add-machine"].firstMatch
        pull(add, "Add a machine")
        XCTAssertGreaterThan(add.frame.width, app.frame.width * 0.8)
        add.coordinate(withNormalizedOffset: CGVector(dx: 0.8, dy: 0.5)).tap()
        XCTAssertTrue(exists("code-field") || app.textFields.firstMatch.exists, "Add a machine")
        shot("88-add-a-machine")
        open("quiet")
        tap("new-session")
        let folder = app.buttons["another-folder"].firstMatch
        XCTAssertTrue(folder.waitForExistence(timeout: 6))
        pull(folder, "Another folder")
        folder.coordinate(withNormalizedOffset: CGVector(dx: 0.8, dy: 0.5)).tap()
        XCTAssertTrue(folder.waitForNonExistence(timeout: 3), "Another folder")
        shot("88-another-folder")
    }

    /// Nothing was started: the sheet stays, and the path can be mended where it was typed.
    func testAFolderThatIsntThereCanBeMended() {
        open("quiet")
        tap("new-session")
        tap("another-folder")
        tap("folder-field")
        app.typeText("no/such")
        tap("start")
        let why = app.staticTexts["That folder isn't there."].firstMatch
        XCTAssertTrue(why.waitForExistence(timeout: 6))
        XCTAssertEqual(app.textFields["folder-field"].firstMatch.value as? String, "~/no/such")
        shot("88-folder-isnt-there")
        app.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 7) + "work/docs")
        XCTAssertTrue(why.waitForNonExistence(timeout: 3), "it still speaks of the other folder")
        tap("start")
        let title = app.descendants(matching: .any).matching(identifier: "session-title").firstMatch
        XCTAssertTrue(title.waitForExistence(timeout: 10), "the mended path didn't start anything")
        // The folder comes with the session, a moment after its screen.
        let there = XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "label CONTAINS %@", "docs"), object: title)
        XCTAssertEqual(XCTWaiter.wait(for: [there], timeout: 10), .completed, "it started elsewhere: \(title.label)")
    }

    /// Where no command has a picture, their names stand at the edge like everything else.
    func testCommandsWithoutPictures() {
        open("older")
        tap("session-codex")
        tap("all-commands")
        XCTAssertTrue(exists("palette-codex/new"))
        // The list doesn't hold a row that is out of view.
        reach("palette-codex/review")
        // The same word is on a button behind the list.
        let name = app.buttons["palette-codex/review"].staticTexts["Review changes"].firstMatch
        XCTAssertTrue(name.exists)
        // The list's own margin and the row's, 41 points together. The column would make it 77.
        XCTAssertLessThan(name.frame.minX, 50, "there is an empty column")
        shot("82-commands-without-pictures")
    }

    /// What an agent did keeps its look once the agent has ended and the session is a shell again.
    func testStepsOfAnEndedAgent() {
        defer { XCUIDevice.shared.appearance = .light }
        for (name, size) in [("usual", "L"), ("dark", "L"), ("largest", "AccessibilityXXXL")] {
            XCUIDevice.shared.appearance = name == "dark" ? .dark : .light
            open("ended", extra: ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategory\(size)"])
            pull("not-now")
            tap("not-now")
            pull("session-shell")
            tap("session-shell")
            // A step is a row to tap, and a command of the shell stands there as words.
            let named = { (words: String) in NSPredicate(format: "label CONTAINS %@", words) }
            let last = app.staticTexts["git log --oneline"].firstMatch
            XCTAssertTrue(last.waitForExistence(timeout: 6), "\(name): the shell's command isn't a block")
            shot("81-ended-\(name)")
            XCTAssertFalse(app.buttons.matching(named("git log --oneline")).firstMatch.exists)
            pull(app.buttons.matching(named("Ran python3 tides.py")).firstMatch, "the step with a detail", down: true)
            pull(app.buttons.matching(named("Read tides.py")).firstMatch, "the step with a picture", down: true)
            if name == "largest" { shot("81-ended-largest-steps") }
        }
    }

    /// The second of two questions may be out of sight, and the button leads to it.
    func testNextOfTwoQuestions() {
        for (name, size) in [("usual", "L"), ("largest", "AccessibilityXXXL")] {
            let look = ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategory\(size)"]
            open("questions", extra: look)
            answerTwo("sheet-\(name)")
            open("questions", extra: look)
            pull("not-now")
            tap("not-now")
            pull("session-release")
            tap("session-release")
            answerTwo("card-\(name)")
        }
    }

    /// An agent asks up to four questions at once: at every size of text the next one is out of sight.
    func testNextOfFourQuestions() {
        nextOfFour("L", card: true)
        nextOfFour("L", card: false)
    }
    /// Here it is a long way from one question to the next, so once: from the end the card has its own test.
    func testNextOfFourInLargestText() { nextOfFour("AccessibilityXXXL", card: false) }

    private func nextOfFour(_ size: String, card: Bool) {
        let name = "\(card ? "card" : "sheet")-\(size)"
        fourQuestions(size, card: card)
        var led = 0
        for (question, answer) in [("Which fruit?", "Red"), ("Which season?", "Apple"), ("Which animal?", "Spring")] {
            choose(answer, name)
            led += next(question, name)
        }
        XCTAssertGreaterThan(led, 0, "\(name): the button never had to lead anywhere")
        choose("Otter", name)
        let send = app.buttons["send-answer"].firstMatch
        XCTAssertEqual(send.label, "Send answer", name)
        drag(to: send, "\(name): the button")
        send.tap()
        XCTAssertTrue(app.descendants(matching: .any).matching(identifier: "ask-card").firstMatch
            .waitForNonExistence(timeout: 6), "\(name): the card stays")
    }

    /// Writes one line, then three, then eight in the own answer of one question. All of the field shows each time,
    /// and what sends it is reached with the keyboard up.
    func testWritingTheAnswerToOneQuestion() { writeOne("L") }
    func testWritingInLargestText() { writeOne("AccessibilityXXXL") }

    private func writeOne(_ size: String) {
        for card in [true, false] {
            let name = "\(card ? "card" : "sheet") \(size)"
            fourQuestions(size, card: card, scenario: "one-question")
            let field = ownAnswer(0)
            drag(to: field, "\(name): the field")
            // A card takes no touch right after it moved.
            sleep(1)
            field.tap()
            sleep(1)
            shows(field, "\(name), empty")
            let line = "and then the old one too, "
            var all = ""
            for (lines, words) in [(1, "Both of them"), (3, String(repeating: line, count: 3)), (8, String(repeating: line, count: 8))] {
                app.typeText(words)
                all += words
                sleep(1)
                XCTAssertEqual(field.value as? String, all, "\(name): letters are lost")
                shot("91-one-\(card ? "card" : "sheet")-\(size.prefix(2))-\(lines)")
                shows(field, "\(name), \(lines) lines")
            }
            let send = reachSend(name)
            XCTAssertEqual(send.label, "Send answer", name)
            send.tap()
            XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 6), "\(name): the keyboard stays")
            XCTAssertTrue(field.waitForNonExistence(timeout: 6), "\(name): the card stays")
            if card { XCTAssertTrue(inReach(app.textViews["message-field"].firstMatch), "the message bar is gone") }
        }
    }

    /// Who scrolls away from the line that is written stays there until the next letter.
    func testScrollingWhileWriting() {
        for card in [true, false] {
            let name = card ? "card" : "sheet"
            fourQuestions("L", card: card)
            let field = ownAnswer(3)
            drag(to: field, "\(name): the last field")
            sleep(1)
            field.tap()
            app.typeText("One that sleeps")
            let stood = field.frame.minY
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.25))
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.45)),
                       withVelocity: .fast, thenHoldForDuration: 1)
            let now = field.frame.minY
            XCTAssertGreaterThan(now, stood + 40, "\(name): it went back under the finger")
            sleep(1)
            XCTAssertEqual(field.frame.minY, now, accuracy: 2, "\(name): it went back by itself")
            shot("91-scrolled-\(name)")
            app.typeText(" in the winter")
            sleep(1)
            shows(field, name)
            XCTAssertEqual(field.value as? String, "One that sleeps in the winter", "\(name): letters are lost")
        }
    }

    /// Dictation puts several lines in at once, and takes words back.
    func testABlockOfWords() {
        for card in [true, false] {
            let name = card ? "card" : "sheet"
            fourQuestions("L", card: card, scenario: "one-question")
            let field = ownAnswer(0)
            drag(to: field, "\(name): the field")
            sleep(1)
            field.tap()
            let words = String(repeating: "and then the old one too, ", count: 4)
            copy([[UTType.utf8PlainText.identifier: words]])
            // The keyboard comes back with the app and moves the card, which takes no touch until it stands.
            sleep(2)
            paste(into: field)
            sleep(1)
            XCTAssertEqual(field.value as? String, words, "\(name): the block didn't come whole")
            shows(field, "\(name), a block")
            shot("91-block-\(name)")
            app.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 60))
            sleep(1)
            XCTAssertEqual(field.value as? String, String(words.dropLast(60)), "\(name): more or less went than that")
            shows(field, "\(name), less again")
        }
    }

    /// The button leads from an answer that was written to a question without choices, and the writing goes on there.
    func testNextQuestionIsOnlyWritten() {
        fourQuestions("L", card: true, scenario: "written-question")
        drag(to: ownAnswer(0), "the first field")
        sleep(1)
        ownAnswer(0).tap()
        app.typeText("Both of them")
        let send = reachSend("card")
        XCTAssertEqual(send.label, "Next question")
        sleep(1)
        send.tap()
        sleep(1)
        app.typeText("spring-sale")
        sleep(1)
        shot("91-only-written")
        XCTAssertEqual(ownAnswer(0).value as? String, "Both of them")
        XCTAssertEqual(ownAnswer(1).value as? String, "spring-sale")
        shows(ownAnswer(1), "card")
        XCTAssertTrue(app.staticTexts["What should the branch be called?"].firstMatch.isHittable, "its words are out of sight")
        XCTAssertEqual(reachSend("card").label, "Send answer")
    }

    /// The card stays behind the terminal: it keeps what was written, and not the keyboard.
    func testTerminalWhileWriting() {
        fourQuestions("L", card: true, scenario: "one-question")
        let field = ownAnswer(0)
        drag(to: field, "the field")
        sleep(1)
        field.tap()
        app.typeText("Both")
        tap("pane-terminal")
        XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 4), "what is typed for the terminal goes into the card")
        shot("91-terminal")
        tap("pane-conversation")
        sleep(1)
        shot("91-back-from-terminal")
        XCTAssertEqual(field.value as? String, "Both")
        XCTAssertTrue(inReach(app.textViews["message-field"].firstMatch), "the message bar is gone")
    }

    /// With the phone on its side there is room for little more than the line that is written. That line shows.
    func testWritingOnItsSide() {
        fourQuestions("L", card: true, scenario: "one-question")
        XCUIDevice.shared.orientation = .landscapeLeft
        defer { XCUIDevice.shared.orientation = .portrait }
        sleep(2)
        let field = ownAnswer(0)
        // A short way each time: the questions have little height there, and then the whole card moves.
        for _ in 0..<16 where !inReach(field) {
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.36))
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.26)),
                       withVelocity: .slow, thenHoldForDuration: 0.1)
        }
        sleep(1)
        field.tap()
        // iOS explains its keyboard once, over the keyboard.
        let hint = app.buttons["Continue"].firstMatch
        if hint.waitForExistence(timeout: 2) { hint.tap() }
        for words in ["Both of them", String(repeating: " and then the old one too,", count: 5)] {
            app.typeText(words)
            sleep(1)
            shot("91-side-\(words.count)")
            let end = field.frame.maxY
            XCTAssertLessThanOrEqual(end, app.keyboards.firstMatch.frame.minY, "the keyboard covers the line")
            for around in app.scrollViews.containing(.any, identifier: "own-answer").allElementsBoundByIndex {
                XCTAssertLessThanOrEqual(end, around.frame.maxY + 1, "the line is out at the bottom")
                XCTAssertGreaterThanOrEqual(end - 34, around.frame.minY, "the line is out at the top")
            }
        }
    }

    /// An own answer to the last of four questions shows while it is written, and the button leads to the first with
    /// the keyboard up.
    func testWritingInACard() {
        for card in [true, false] {
            let name = card ? "card" : "sheet"
            fourQuestions("L", card: card)
            let field = ownAnswer(3)
            drag(to: field, "\(name): the last field")
            sleep(1)
            field.tap()
            let words = "One that sleeps through the winter and is awake long before the first flowers are"
            app.typeText(words)
            sleep(1)
            XCTAssertEqual(field.value as? String, words, "\(name): letters are lost")
            shot("91-written-\(name)")
            shows(field, name)
            let send = reachSend(name)
            sleep(1)
            XCTAssertEqual(send.label, "Next question", name)
            send.tap()
            let red = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Red'")).firstMatch
            XCTAssertTrue(red.wait(for: \.isHittable, toEqual: true, timeout: 3), "\(name): the first question isn't brought into view")
            XCTAssertTrue(app.staticTexts["Which colour?"].firstMatch.isHittable, "\(name): only its choices are in view")
            XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 3), "\(name): what is typed goes into the question before")
            // There is more room without the keyboard, and all of it is used.
            sleep(1)
            shot("91-next-\(name)")
            XCTAssertTrue(red.isHittable && app.staticTexts["Which colour?"].firstMatch.isHittable, "\(name): the first question went out of sight again")
            if card {
                let end = app.scrollViews.containing(.button, identifier: "send-answer").firstMatch.frame.maxY
                XCTAssertTrue(inReach(send), "the button is out of sight")
                XCTAssertLessThan(end - send.frame.maxY, 24, "an empty strip")
            }
        }
    }

    /// Somebody else answers while an answer is written on the card: the message bar is there again.
    func testCardGoesWhileWriting() {
        fourQuestions("L", card: true, scenario: "question-goes")
        let field = ownAnswer(0)
        drag(to: field, "the field")
        sleep(1)
        field.tap()
        app.typeText("Both")
        XCTAssertEqual(field.value as? String, "Both")
        XCTAssertFalse(app.buttons["all-commands"].firstMatch.exists, "the commands take the card's room")
        XCTAssertTrue(field.waitForNonExistence(timeout: 40), "the card stays")
        sleep(1)
        shot("91-card-gone")
        XCTAssertFalse(app.keyboards.firstMatch.exists, "the keyboard stays")
        XCTAssertTrue(exists("all-commands"), "the commands are gone")
        XCTAssertTrue(inReach(app.textViews["message-field"].firstMatch), "the message bar is gone")
    }

    /// The field for an own answer to the question at this place.
    private func ownAnswer(_ place: Int) -> XCUIElement {
        let kinds = [XCUIElement.ElementType.textField, .textView].map { "elementType == \($0.rawValue)" }
        return app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier == 'own-answer' AND (\(kinds.joined(separator: " OR ")))"))
            .element(boundBy: place)
    }

    /// All of a field is in every part that scrolls around it, and above the keyboard.
    private func shows(_ field: XCUIElement, _ name: String, line: UInt = #line) {
        let keys = app.keyboards.firstMatch
        XCTAssertTrue(keys.waitForExistence(timeout: 4), "\(name): no keyboard on the screen", line: line)
        let frame = field.frame
        XCTAssertGreaterThan(frame.height, 0, "\(name): the field has no place", line: line)
        XCTAssertLessThanOrEqual(frame.maxY, keys.frame.minY, "\(name): the keyboard covers the words", line: line)
        let parts = app.scrollViews.containing(.any, identifier: "own-answer").allElementsBoundByIndex
        XCTAssertFalse(parts.isEmpty, "\(name): nothing scrolls around the field", line: line)
        for around in parts {
            XCTAssertGreaterThanOrEqual(frame.minY, around.frame.minY - 1, "\(name): out at the top", line: line)
            XCTAssertLessThanOrEqual(frame.maxY, around.frame.maxY + 1, "\(name): out at the bottom", line: line)
        }
    }

    /// What sends the answer, brought into view with the keyboard up.
    private func reachSend(_ name: String) -> XCUIElement {
        let send = app.buttons["send-answer"].firstMatch
        let keys = app.keyboards.firstMatch
        for _ in 0..<8 where !inReach(send) || keys.exists && send.frame.maxY > keys.frame.minY {
            // Above the keyboard, which may cover the middle of what scrolls.
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.25)))
        }
        XCTAssertTrue(inReach(send), "\(name): the button is out of reach")
        XCTAssertTrue(keys.exists, "\(name): the keyboard had to go for the button")
        return send
    }

    /// From the end of the card the button leads back to what was left out, as often as it is tapped.
    func testNextFromTheEndOfTheQuestions() {
        nextFromTheEnd("L", card: true)
        nextFromTheEnd("L", card: false)
    }
    func testNextFromTheEndInLargestText() { nextFromTheEnd("AccessibilityXXXL", card: true) }

    private func nextFromTheEnd(_ size: String, card: Bool) {
        let name = "\(card ? "card" : "sheet")-end-\(size)"
        fourQuestions(size, card: card)
        choose("Red", name)
        var led = 0
        for _ in 0..<2 {
            drag(to: app.staticTexts["Which animal?"].firstMatch, "\(name): the last question")
            choose("Otter", name)
            led += next("Which fruit?", name)
        }
        // On a big phone's sheet both can be in sight.
        XCTAssertGreaterThan(led, 0, "\(name): the button never had to lead anywhere")
    }

    /// With the largest text the card ends below its button, and not after an empty strip.
    func testCardEndsBelowItsButton() {
        fourQuestions("AccessibilityXXXL", card: true)
        let send = app.buttons["send-answer"].firstMatch
        drag(to: send, "the button")
        for _ in 0..<2 {
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.55))
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.3)))
        }
        shot("89-end-of-a-card")
        let card = app.scrollViews.containing(.button, identifier: "send-answer").firstMatch.frame
        XCTAssertLessThan(card.maxY - send.frame.maxY, 24, "an empty strip")
        XCTAssertGreaterThanOrEqual(card.maxY, send.frame.maxY, "the button is cut off")
    }

    private func fourQuestions(_ size: String, card: Bool, scenario: String = "four-questions") {
        open(scenario, extra: ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategory\(size)"])
        XCTAssertTrue(exists("ask-card"))
        // The card and the sheet take no touches while they rise.
        sleep(2)
        guard card else { return }
        drag(to: app.buttons["not-now"].firstMatch, "Not now")
        tap("not-now")
        sleep(1)
        pull("session-release")
        tap("session-release")
        XCTAssertTrue(exists("ask-card"))
        sleep(2)
    }

    private func choose(_ answer: String, _ name: String) {
        let choice = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", answer)).firstMatch
        drag(to: choice, "\(name): \(answer)")
        choice.tap()
    }

    /// Taps the button, which leads to this question unless it is in sight. Gives 1 if it led there.
    private func next(_ question: String, _ name: String) -> Int {
        let send = app.buttons["send-answer"].firstMatch
        let words = app.staticTexts[question].firstMatch
        drag(to: send, "\(name): the button")
        guard send.label == "Next question" else {
            XCTAssertTrue(words.isHittable, "\(name): \(question) is out of sight, and nothing leads to it")
            return 0
        }
        send.tap()
        XCTAssertTrue(words.wait(for: \.isHittable, toEqual: true, timeout: 3), "\(name): \(question) isn't brought into view")
        // Until then its words were in view at most, and no answer.
        XCTAssertTrue(send.wait(for: \.label, toEqual: "Send answer", timeout: 3), "\(name): it still leads to \(question)")
        shot("87-\(name)-\(question.dropFirst(6).dropLast())")
        return 1
    }

    /// Within the card, which ends above the bar. What only begins to show there counts as in reach too,
    /// and a tap on it goes past it.
    private func drag(to element: XCUIElement, _ name: String) {
        let bar = app.textViews["message-field"].firstMatch
        let end = bar.exists ? bar.frame.minY : app.frame.maxY
        for _ in 0..<16 where !inReach(element) || element.frame.maxY > end {
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.55))
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.3)))
        }
        XCTAssertTrue(inReach(element), "\(name) is out of reach")
    }

    /// What the fade at the end of a row hides takes no tap, and a swipe that begins there still scrolls.
    func testHiddenEndsOfTheRows() {
        open("quiet")
        pull("session-site")
        tap("session-site")
        let all = app.buttons["all-commands"].firstMatch
        XCTAssertTrue(all.waitForExistence(timeout: 6))
        var end = all.frame.minX - 8
        shot("85-ends-commands")
        // Below the last button in sight, wherever it stands: its first letters show, and its end doesn't.
        guard let last = command(over: end - 10) else { return XCTFail("nothing is cut at the end") }
        at(end - 10, last.frame.midY).tap()
        XCTAssertFalse(went(last, all), "a tap on what is hidden at the end ran it")
        var stood = last.frame.minX
        slideRow(from: end - 10, to: end - 150, last.frame.midY)
        XCTAssertLessThan(last.frame.minX, stood - 30, "a swipe from there doesn't scroll")
        XCTAssertFalse(went(last, all), "the swipe ran it")
        guard let first = command(over: 10) else { return XCTFail("nothing is cut at the start") }
        at(10, first.frame.midY).tap()
        XCTAssertFalse(went(first, all), "a tap on what is hidden at the start ran it")
        last.tap()
        XCTAssertTrue(went(last, all), "what is in sight takes no tap")

        open("quiet")
        tap("session-shell")
        tap("pane-terminal")
        let keyboard = app.buttons["Show keyboard"].firstMatch
        let alt = app.buttons["Alt"].firstMatch
        XCTAssertTrue(keyboard.waitForExistence(timeout: 6) && alt.exists)
        end = keyboard.frame.minX - 8
        slide(alt, to: end - 40)
        shot("86-ends-keys")
        at(end - 12, alt.frame.midY).tap()
        sleep(1)
        XCTAssertEqual(alt.value as? String, "off", "a tap on what is hidden pressed it")
        at(end - 27, alt.frame.midY).tap()
        sleep(1)
        XCTAssertEqual(alt.value as? String, "on for one key", "what is in sight takes no tap")
        stood = alt.frame.minX
        slideRow(from: end - 12, to: end - 150, alt.frame.midY)
        XCTAssertLessThan(alt.frame.minX, stood - 60, "a swipe from there doesn't scroll")
    }

    private func at(_ x: CGFloat, _ y: CGFloat) -> XCUICoordinate {
        app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: x, dy: y))
    }

    private func slideRow(from: CGFloat, to: CGFloat, _ y: CGFloat) {
        at(from, y).press(forDuration: 0.05, thenDragTo: at(to, y), withVelocity: .slow, thenHoldForDuration: 0.3)
    }

    /// Slides a row until this button begins about there.
    private func slide(_ button: XCUIElement, to x: CGFloat) {
        for _ in 0..<12 where abs(button.frame.minX - x) > 8 {
            let way = max(-150, min(150, x - button.frame.minX))
            // The first points of a drag go into telling it from a tap.
            let from: CGFloat = way < 0 ? 210 : 60
            slideRow(from: from, to: from + way + (way < 0 ? -10 : 10), button.frame.midY)
        }
        XCTAssertEqual(button.frame.minX, x, accuracy: 8, "the row doesn't go there")
    }

    /// The command in the row that lies over this place.
    private func command(over x: CGFloat) -> XCUIElement? {
        app.descendants(matching: .any).matching(NSPredicate(format: "identifier BEGINSWITH 'command-'"))
            .allElementsBoundByIndex.first { $0.frame.minX < x && $0.frame.maxX > x }
    }

    /// The command was sent, which the stand-in writes down, or its choices came up over everything.
    private func went(_ command: XCUIElement, _ all: XCUIElement) -> Bool {
        app.staticTexts[String(command.identifier.dropFirst("command-".count))].firstMatch.waitForExistence(timeout: 2)
            || !all.isHittable
    }

    private func answerTwo(_ name: String) {
        let choice = { [app] (words: String) in
            app.buttons.matching(NSPredicate(format: "label CONTAINS %@", words)).firstMatch
        }
        let send = app.buttons["send-answer"].firstMatch
        XCTAssertTrue(send.waitForExistence(timeout: 6))
        XCTAssertFalse(send.isEnabled, "\(name): nothing is answered yet")
        pull(choice("What is merged today"), "the first choice")
        choice("What is merged today").tap()
        pull("send-answer")
        shot("79-two-\(name)")
        // Where the second one is in view already, the button has nowhere to lead.
        if send.label == "Next question" { send.tap() } else { XCTAssertFalse(send.isEnabled) }
        let second = app.staticTexts["When should it go out?"].firstMatch
        XCTAssertTrue(second.wait(for: \.isHittable, toEqual: true, timeout: 3), "\(name): it isn't brought into view")
        shot("80-two-next-\(name)")
        pull(choice("As soon as the tests are green"), "the second choice")
        choice("As soon as the tests are green").tap()
        XCTAssertEqual(send.label, "Send answer")
        pull("send-answer")
        send.tap()
        XCTAssertTrue(app.descendants(matching: .any).matching(identifier: "ask-card").firstMatch
            .waitForNonExistence(timeout: 6), "\(name): the card stays")
    }

    /// Scrolls until it can be tapped.
    private func pull(_ id: String, down: Bool = false, file: StaticString = #filePath, line: UInt = #line) {
        pull(app.descendants(matching: .any).matching(identifier: id).firstMatch, id, down: down, file: file, line: line)
    }

    private func pull(
        _ element: XCUIElement, _ name: String, down: Bool = false, file: StaticString = #filePath, line: UInt = #line
    ) {
        _ = element.waitForExistence(timeout: 3)
        for _ in 0..<14 {
            // What only looks out above the bar at the bottom is under it where a tap would land.
            if inReach(element),
               element.frame.midY < app.frame.height * 0.85 || !name.hasPrefix("session-") { break }
            let (low, high) = (CGVector(dx: 0.5, dy: 0.7), CGVector(dx: 0.5, dy: 0.45))
            app.coordinate(withNormalizedOffset: down ? high : low)
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: down ? low : high))
        }
        XCTAssertTrue(inReach(element), "\(name) is out of reach", file: file, line: line)
    }

    /// In sight and free to be tapped, in a moment at the latest. For what is off the screen, iOS 27 fails
    /// the test when it is asked.
    private func inReach(_ element: XCUIElement) -> Bool {
        for _ in 0..<4 {
            let frame = element.exists ? element.frame : .zero
            if !frame.isEmpty, app.frame.contains(CGPoint(x: frame.midX, y: frame.midY)), element.isHittable { return true }
            Thread.sleep(forTimeInterval: 0.25)
        }
        return false
    }

    /// A change in several files says which lines are of which.
    func testChangeInSeveralFiles() {
        open("edit-files")
        XCTAssertTrue(exists("ask-card"))
        shot("77-several-files")
        let names = app.staticTexts.matching(NSPredicate(format: "label ENDSWITH 'codes.ts'"))
        XCTAssertGreaterThan(names.count, 0, "the second file isn't named above its lines")
        XCTAssertTrue(app.staticTexts["C:\\shop\\old.ts"].firstMatch.exists, "the file that goes isn't named")
        XCTAssertTrue(app.staticTexts["  return sum - off;"].firstMatch.exists, "a line runs into the next one")
    }
}

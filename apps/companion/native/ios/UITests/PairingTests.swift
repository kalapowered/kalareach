//
//  Pairing a phone with a real host, through the application's own screens (10.17, 10.36, 10.37,
//  10.38).
//
//  The host is a daemon on this machine that a script runs (`scripts/e2e-pairing-device.sh`). It
//  issues the invitations as pictures of their QR codes, which the script puts in the simulator's
//  photo library; this test presses the page's own controls, chooses the picture in the system's
//  picker and reads what the screen shows. Nothing here reaches the application except through
//  its screens, and every system prompt is answered by the button the person would press. The
//  cases run in the order their names give: a changed secret, then the pairing, then the other
//  service's code.
//
//  The script and this test talk through files in the directory `KR_PAIRING_DIR` names: the host
//  writes a picture, the script says when the picture is in the library (`<picture>.added`), and
//  the test says each phase it wants with `go-<phase>` and the host answers it with `done-<phase>`.
//
//  The paired phone is an owner device (10.52), and the next two cases are the host asking it to
//  confirm: a request of the host's own, and a second device the host would add. The phone's
//  ceremony is Face ID, which the script enrols on the simulator and matches when the test says
//  the system's prompt is wanted (`faceid-wanted`) and until it says it is done (`faceid-done`).
//
//  The last cases use the paired host as a person does. The host is given the four kinds of thing
//  the inbox tells apart and a question from a program whose name imitates the one the host
//  verified (13.01, 11.61); the tabs, the session and the settings over it are walked (13.09); a
//  draft is written and carried across the conversation and the terminal, and across the host
//  being switched off and on again (13.03, 13.13, 13.01); and the host asks the phone to confirm a
//  hand-over of a session to another device (18.15).
//

import XCTest

final class PairingTests: DeviceTestCase {
    private var directory: String { ProcessInfo.processInfo.environment["KR_PAIRING_DIR"] ?? "" }
    /// Where the screenshots go: the script's own folder for them, which it makes for its account alone.
    private var shots: String { ProcessInfo.processInfo.environment["KR_PAIRING_SHOTS"] ?? "" }

    override func setUp() {
        super.setUp()
        XCTAssertFalse(directory.isEmpty, "KR_PAIRING_DIR names no directory")
        XCTAssertFalse(shots.isEmpty, "KR_PAIRING_SHOTS names no directory")
        try? FileManager.default.createDirectory(atPath: shots, withIntermediateDirectories: true)
        // The simulator names the phone after the Mac it runs on: the script's library gives the application
        // the name it chose, so that no picture shows the Mac's.
        if let library = ProcessInfo.processInfo.environment["KR_PAIRING_NAME_LIBRARY"], !library.isEmpty {
            app.launchEnvironment["DYLD_INSERT_LIBRARIES"] = library
        }
    }

    /// Once, before the first case: the script's line in the simulator's log, put there ahead of the
    /// first scan, so that the script can show its search of that log reaches back to the start of
    /// the run. (A line before every case would let a log that begins at the last case hold it.)
    override class func setUp() {
        super.setUp()
        if let marker = ProcessInfo.processInfo.environment["KR_PAIRING_MARKER"], !marker.isEmpty { NSLog("%@", marker) }
    }

    // MARK: The host's files

    private func path(_ name: String) -> String { directory + "/" + name }

    /// The port of the host's other service, which `ready.json` names.
    private func servicePort() -> Int {
        let data = Data(read("ready.json").utf8)
        let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
        return object?["service_port"] as? Int ?? 0
    }

    private func touch(_ name: String) {
        FileManager.default.createFile(atPath: path(name), contents: Data("1\n".utf8))
    }

    private func read(_ name: String) -> String {
        (try? String(contentsOfFile: path(name), encoding: .utf8))?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    }

    /// Waits until the host has written `name`.
    private func waitFor(_ name: String, timeout: TimeInterval = 60) {
        eventually("the host to write \(name)", timeout: timeout) { FileManager.default.fileExists(atPath: path(name)) }
    }

    /// Asks the host for a phase and waits for its picture to be in the library.
    private func begin(_ phase: String, picture: String) {
        touch("go-\(phase)")
        waitFor("\(picture).png.added")
    }

    private func eventually(_ message: String, timeout: TimeInterval = 30, _ condition: () -> Bool) {
        let end = Date().addingTimeInterval(timeout)
        while Date() < end {
            if condition() { return }
            Thread.sleep(forTimeInterval: 0.25)
        }
        // What the screen showed when the wait ended, for whoever reads the failure.
        let labels = app.staticTexts.allElementsBoundByIndex.prefix(40).map { $0.label }.joined(separator: " | ")
        screenshot("timeout")
        XCTFail("timed out waiting for: \(message); the screen shows: \(labels)")
    }

    // MARK: The page

    /// Whether some text of the page contains `text`.
    private func shows(_ text: String) -> Bool {
        app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch.exists
    }

    private func waitToShow(_ text: String, timeout: TimeInterval = 60) {
        eventually("the page to show \(text)", timeout: timeout) { shows(text) }
    }

    private func press(_ name: String, timeout: TimeInterval = 30) {
        let button = app.buttons[name].firstMatch
        XCTAssertTrue(button.waitForExistence(timeout: timeout), "no \(name) button on the page")
        button.tap()
    }

    private func screenshot(_ name: String) {
        let picture = XCUIScreen.main.screenshot().pngRepresentation
        try? picture.write(to: URL(fileURLWithPath: "\(shots)/ios-\(name).png"))
    }

    /// Starts the application where a phone pairs a computer. A phone with no computer paired starts on
    /// the first launch, whose first page offers "Enter code" and whose code page offers the picture;
    /// a phone with a computer starts on its tab bar and pairs another one from Computers, where
    /// "Pair another computer" opens the flow, which offers the same ways in.
    private func openPairing() {
        launch()
        let enter = app.buttons["Enter code"]
        XCTAssertTrue(
            holds(within: 60, { enter.exists || tab(.computers).exists }),
            "neither the first launch nor the shell appeared"
        )
        if enter.exists {
            // A tap that lands while the page is still settling is not answered, so it is made again.
            for _ in 1...3 {
                enter.tap()
                if holds(within: 20, { titled("Enter code").exists && !enter.exists }) { return }
            }
            XCTFail("the first launch never showed the code page")
            return
        }
        openPlace(.computers)
        let another = app.buttons["Pair another computer"]
        XCTAssertTrue(another.waitForExistence(timeout: 30), "Computers has no way to pair another computer")
        for _ in 1...3 {
            another.tap()
            if holds(within: 20, { titled("Pair another computer").exists && !another.exists }) { return }
        }
        XCTFail("the page never showed the pairing screen")
    }

    /// Chooses the newest picture in the system's photo picker. The picker is the system's, drawn in
    /// this application's window; its pictures are images that share one identifier, newest first.
    private func chooseTheNewestPicture() {
        press("Choose a photo")
        let newest = app.images.matching(identifier: "PXGGridLayout-Info").firstMatch
        XCTAssertTrue(newest.waitForExistence(timeout: 30), "the photo picker showed no picture")
        // The grid draws its pictures itself and reports none of them as hittable, so the tap goes to
        // the middle of the picture's box.
        newest.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
    }

    // MARK: Confirming

    /// Opens the Needs you place, where the host's requests wait, and waits until it has drawn: the
    /// requests that need a confirmation, the inbox's words, or its two filters.
    private func openAttention() {
        launch()
        openPlace(.needsYou)
        _ = holds(within: 60) {
            shows("Your hosts need your confirmation") || shows("Reading the inbox") || app.buttons["All"].exists
        }
    }

    /// Presses the confirm button the host's request has, named for the phone's ceremony.
    private func pressConfirm() {
        press("Confirm with Face ID", timeout: 90)
    }

    /// The alert the phone draws before the system's ceremony, which says what is being confirmed.
    private func confirmAlert() -> XCUIElement {
        let alert = app.alerts.matching(NSPredicate(format: "label CONTAINS 'Confirm on this device'")).firstMatch
        XCTAssertTrue(alert.waitForExistence(timeout: 30), "no alert asked the person to confirm")
        return alert
    }

    /// Waits until the review that was under way has ended, which is when the button that starts one
    /// can be pressed again.
    private func waitForTheReviewToEnd() {
        eventually("the review to end") { app.buttons["Confirm with Face ID"].firstMatch.isEnabled }
    }

    /// Goes on from the alert to Face ID, which the script sends a face that does not match, and
    /// cancels the system's sheet once it says the face was not recognised: Face ID was asked, did
    /// not know the person, and confirmed nothing. The first use of Face ID by this application asks
    /// the person once, in a prompt of the system that names the application: it is answered as the
    /// person would be.
    private func continueAndFailFaceID() {
        try? FileManager.default.removeItem(atPath: path("faceid-wanted"))
        try? FileManager.default.removeItem(atPath: path("faceid-done"))
        touch("faceid-nomatch")
        confirmAlert().buttons["Continue"].tap()
        touch("faceid-wanted")
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        let end = Date().addingTimeInterval(90)
        var cancelled = false
        while Date() < end, !cancelled {
            if shows("Confirmed.") {
                XCTFail("confirmed with a face that did not match")
                break
            }
            let question = springboard.alerts.matching(NSPredicate(format: "label CONTAINS 'KalaReach'")).firstMatch
            if question.exists, question.buttons["OK"].exists {
                question.buttons["OK"].tap()
                say("PROMPT answered OK")
                continue
            }
            // The sheet offers "Try Face ID Again" once it has looked at a face and not known it.
            if springboard.buttons["Try Face ID Again"].firstMatch.exists, springboard.buttons["Cancel"].firstMatch.exists {
                screenshot("faceid-sheet")
                springboard.buttons["Cancel"].firstMatch.tap()
                cancelled = true
            }
            Thread.sleep(forTimeInterval: 0.5)
        }
        XCTAssertTrue(cancelled, "the system's Face ID sheet never said the face was not recognised")
        // The review ends with the sheet: where the sheet is still up, it is cancelled again.
        let over = Date().addingTimeInterval(60)
        while Date() < over, !app.buttons["Confirm with Face ID"].firstMatch.isEnabled {
            let still = springboard.buttons["Cancel"].firstMatch
            if still.exists { still.tap() }
            Thread.sleep(forTimeInterval: 1)
        }
        try? FileManager.default.removeItem(atPath: path("faceid-nomatch"))
        touch("faceid-done")
    }

    /// Goes on from the alert to Face ID, which the script then matches. The first use of Face ID
    /// by this application asks the person once, in a prompt of the system that names the
    /// application: it is answered as the person would, and nothing else of the system is touched.
    private func continueToFaceID() {
        try? FileManager.default.removeItem(atPath: path("faceid-wanted"))
        try? FileManager.default.removeItem(atPath: path("faceid-done"))
        confirmAlert().buttons["Continue"].tap()
        touch("faceid-wanted")
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        let end = Date().addingTimeInterval(60)
        while Date() < end {
            if shows("Confirmed.") { break }
            let prompt = springboard.alerts.matching(NSPredicate(format: "label CONTAINS 'KalaReach'")).firstMatch
            if prompt.exists, prompt.buttons["OK"].exists {
                prompt.buttons["OK"].tap()
                say("PROMPT answered OK")
            }
            Thread.sleep(forTimeInterval: 0.5)
        }
        waitToShow("Confirmed.", timeout: 30)
        touch("faceid-done")
    }

    // MARK: Walking the paired host

    /// The text a person writes as the draft, which the host's agent is later sent.
    private let draft = "Check the release notes before tagging"

    private func waitUntil(_ seconds: TimeInterval, _ condition: () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end {
            if condition() { return true }
            Thread.sleep(forTimeInterval: 0.25)
        }
        return condition()
    }

    /// Starts the application on its tab bar and opens `place`.
    private func openShell(_ place: Place) {
        launch()
        XCTAssertTrue(tab(.computers).waitForExistence(timeout: 60), "the shell did not appear")
        openPlace(place)
    }

    /// Whether Needs you lists a row that begins with `kind` and holds `text`: a request that waits is
    /// a card whose Review control says "Review." first, and any other kind is a row of its own.
    private func hasRow(_ kind: String, _ text: String) -> Bool {
        app.buttons.matching(
            NSPredicate(
                format: "(label BEGINSWITH %@ OR label BEGINSWITH %@) AND label CONTAINS %@",
                "\(kind). ", "Review. \(kind). ", text
            )
        ).firstMatch.exists
    }

    /// Presses the control named `name` whatever kind of element the page makes it: a control that
    /// opens a dialog is not always a button to the accessibility tree.
    private func pressControl(_ name: String, timeout: TimeInterval = 30) {
        let control = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", name)).firstMatch
        XCTAssertTrue(control.waitForExistence(timeout: timeout), "no \(name) control on the page")
        control.tap()
    }

    /// Asks the host to be switched off or on, and waits until it says it has been. The host takes
    /// the request away when it is done, so a later request is a new one.
    private func askHost(_ phase: String, timeout: TimeInterval) {
        try? FileManager.default.removeItem(atPath: path("done-\(phase)"))
        touch("go-\(phase)")
        waitFor("done-\(phase)", timeout: timeout)
    }

    /// Presses the button of a computer that is not in use. The card is one button whose label is the
    /// computer's name and facts, and ends with the words that say what it does.
    private func pressUseThisComputer(timeout: TimeInterval = 30) {
        let button = app.buttons.matching(NSPredicate(format: "label CONTAINS 'Use this computer'")).firstMatch
        XCTAssertTrue(button.waitForExistence(timeout: timeout), "no computer to use on the page")
        button.tap()
    }

    /// Opens the first session of the host from the Sessions place, as a person does.
    private func openTheSession() {
        openPlace(.sessions)
        let row = app.buttons.matching(NSPredicate(format: "label CONTAINS 'Session 1'")).firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 90), "the host's session is not listed")
        row.tap()
        XCTAssertTrue(composer.waitForExistence(timeout: 60), "the session shows no composer")
    }

    /// The field a person writes a message in.
    private var composer: XCUIElement {
        let named = app.textViews.matching(NSPredicate(format: "label == 'Message this session' OR placeholderValue == 'Message this session'")).firstMatch
        return named.exists ? named : app.textViews.firstMatch
    }

    private func composerText() -> String { (composer.value as? String) ?? "" }

    private func switchView(_ name: String) {
        let tab = app.buttons.matching(NSPredicate(format: "label == %@", name)).firstMatch
        XCTAssertTrue(tab.waitForExistence(timeout: 30), "no \(name) view")
        tab.tap()
        eventually("the \(name) view to be chosen") { app.buttons.matching(NSPredicate(format: "label == %@", name)).firstMatch.isSelected }
    }

    /// The page's static texts in the tree's order, each with the place in the tree of the element that
    /// holds it, all read from one snapshot of the tree: one round trip to the application, and every
    /// text from the same tree.
    private func pageTexts() -> [(label: String, parent: [Int])] {
        guard let root = try? app.snapshot() else { return [] }
        var found: [(label: String, parent: [Int])] = []
        func walk(_ element: XCUIElementSnapshot, _ place: [Int]) {
            for (index, child) in element.children.enumerated() {
                if child.elementType == .staticText { found.append((child.label, place)) }
                walk(child, place + [index])
            }
        }
        walk(root, [])
        return found
    }

    /// What a host's refusal row says it refused, after the host's name: one title for each request of
    /// a visit (the page's `refusalTitle`). A host under a lapsed bound is admitted and refuses its
    /// requests alike, so its row names the request of the visit that met the refusal: who the host is
    /// over a new connection, and the inbox over one that was open before the bound lapsed.
    static let lapsedTitles = [
        "refused to say who it is",
        "refused to open a session for this device",
        "refused to show its inbox",
    ]

    /// Every title a refusal row can have: the requests' and the one for a connection refused before
    /// any request. A row with none of these is no refusal.
    static let refusalTitles = lapsedTitles + ["did not take this device"]

    /// The texts of the refusal whose own title says that the host named by `prefix` refused, or nil
    /// when `texts` hold none. The tree gives a row's texts one after another under one element: its
    /// kind, the host its head names, then the title, as one text or as the host's name and the rest of
    /// it (one of `lapsedTitles`), then the host's words. So the title's own name is the text before
    /// the rest, the head's the one before that, and a title that names no host leaves the kind where
    /// its name should be. What the row says is its head, its title and the one text after the title,
    /// as long as they stand under the same element: not what some other row says.
    static func refusalRow(_ prefix: String, in texts: [(label: String, parent: [Int])]) -> [String]? {
        for (at, text) in texts.enumerated() {
            guard let rest = lapsedTitles.first(where: { text.label.hasSuffix($0) }) else { continue }
            var first: Int?
            if text.label.trimmingCharacters(in: .whitespaces) == rest {
                if at > 1, texts[at - 1].parent == text.parent, texts[at - 2].parent == text.parent,
                   texts[at - 1].label.hasPrefix(prefix), texts[at - 2].label.hasPrefix(prefix) { first = at - 2 }
            } else if text.label.hasPrefix(prefix) {
                // One text: the head, just before it, names the host too.
                if at > 0, texts[at - 1].parent == text.parent, texts[at - 1].label.hasPrefix(prefix) { first = at - 1 }
            }
            if let first {
                return texts[first...min(at + 1, texts.count - 1)].filter { $0.parent == text.parent }.map { $0.label }
            }
        }
        return nil
    }

    // MARK: The cases

    /// A direct invitation whose secret has one bit changed opens nothing, and the page says so.
    func test1AnInvitationWithAChangedSecretPairsNothing() {
        openPairing()
        begin("control", picture: "control")
        chooseTheNewestPicture()
        waitToShow("Code from a computer on your network")
        press("Pair")
        waitToShow("The code did not work")
        touch("control-done")
        waitFor("done-control")
        XCTAssertEqual(read("control-result.txt"), "candidate_locked=0", "the host locked a candidate on a changed secret")
        say("PAIRING a changed secret locked nothing")
    }

    /// The phone scans the host's invitation, shows the value the host shows, and is paired once the
    /// host approves it.
    func test2AScannedInvitationPairsAndShowsTheHostsValue() {
        openPairing()
        begin("direct", picture: "direct")
        chooseTheNewestPicture()
        waitToShow("Code from a computer on your network")
        screenshot("scanned-summary")
        press("Pair")
        waitToShow("Type this value on your computer")
        waitFor("host-value.txt")
        let host = read("host-value.txt").replacingOccurrences(of: " ", with: "")
        // The page spells the value out for a screen reader, one character at a time.
        let spelled = host.map { String($0) }.joined(separator: " ")
        let first = String(spelled.prefix(7)), second = String(spelled.suffix(7))
        waitToShow("\(first), \(second)", timeout: 10)
        say("PAIRING the phone shows the host's value \(host)")
        screenshot("value")
        touch("approve")
        waitToShow("Paired with", timeout: 120)
        waitFor("done-direct")
        say("PAIRING the phone is paired")
        screenshot("paired")
    }

    /// The phone's side of a pairing whose issuing side is the real `kr pair` command
    /// (`scripts/e2e-pairing-issuer-device.sh ios`, which sets `KR_PAIRING_ISSUER`; every other run of
    /// this class skips the case): the phone scans the invitation the command drew, shows its value,
    /// gives that value to the script as the person reads it off the screen, and is paired once the
    /// command has approved it.
    func testIssuerAnInvitationTheCommandDrewPairsAndShowsItsValue() throws {
        try XCTSkipUnless(
            ProcessInfo.processInfo.environment["KR_PAIRING_ISSUER"] == "1",
            "only the issuing-side script drives this case"
        )
        openPairing()
        waitFor("direct.png.added", timeout: 300)
        chooseTheNewestPicture()
        waitToShow("Code from a computer on your network")
        screenshot("scanned-summary")
        press("Pair")
        // The page spells the value out for a screen reader, one character at a time, in two groups.
        let spelled = app.staticTexts.matching(
            NSPredicate(format: "label MATCHES %@", "([0-9a-fA-F] ){3}[0-9a-fA-F], ([0-9a-fA-F] ){3}[0-9a-fA-F]")
        ).firstMatch
        XCTAssertTrue(spelled.waitForExistence(timeout: 90), "the phone showed no value")
        let value = spelled.label.replacingOccurrences(of: ",", with: "").replacingOccurrences(of: " ", with: "")
        try? Data((value + "\n").utf8).write(to: URL(fileURLWithPath: path("phone-value.txt")))
        say("PAIRING the phone shows the value \(value)")
        screenshot("value")
        waitFor("approve", timeout: 300)
        waitToShow("Paired with", timeout: 120)
        say("PAIRING the phone is paired")
        screenshot("paired")
    }

    /// A code QR that names another service raises the system's alert with that service's name before
    /// anything is contacted: Cancel contacts nothing, and accepting contacts that service once.
    func test3ACodeForAnotherServiceAsksBeforeAnythingIsContacted() {
        openPairing()
        begin("code", picture: "code")
        chooseTheNewestPicture()
        let alert = app.alerts.firstMatch
        XCTAssertTrue(alert.waitForExistence(timeout: 30), "no alert named the other service")
        XCTAssertTrue(alert.label.contains("Use another pairing service"), "the alert is not the question: \(alert.label)")
        screenshot("origin-alert")
        // The alert names the service the code names: the host's other service, on the port it says.
        let service = "https://127.0.0.1:\(servicePort())"
        let named = alert.staticTexts.matching(
            NSPredicate(format: "label CONTAINS %@", "This code belongs to \(service).")
        ).firstMatch
        XCTAssertTrue(named.exists, "the alert does not name \(service)")
        alert.buttons["Cancel"].tap()
        // Cancelling leaves nothing to pair with, and the host has seen no connection.
        eventually("the page to be back at its start") { !shows("Code from a computer") && !shows("Code for a computer") }
        XCTAssertEqual(read("connections.txt"), "0", "a service was contacted before the person agreed")
        say("PAIRING cancelled: no connection")

        chooseTheNewestPicture()
        XCTAssertTrue(alert.waitForExistence(timeout: 30), "no alert the second time")
        alert.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Use '")).firstMatch.tap()
        waitToShow("Code for a computer that pairs through")
        press("Pair")
        eventually("the service to be contacted once") { read("connections.txt") == "1" }
        say("PAIRING accepted: one connection")
        touch("code-done")
        waitFor("done-code")
    }

    /// The host asks its owner to confirm, and the phone is an owner device. The request is listed on
    /// Attention; the alert the phone draws first is cancelled, and then Face ID is shown a face that
    /// does not match and cancelled at the system's sheet. Neither confirms anything, and both leave
    /// the request listed and the invitation behind it refused; then the same request is confirmed
    /// with a face that matches and the host spends that confirmation on the invitation.
    func test4TheHostsRequestIsConfirmedWithFaceID() {
        openAttention()
        touch("go-confirm")
        waitFor("challenge.txt")
        waitToShow("Your hosts need your confirmation", timeout: 90)
        pressConfirm()
        let alert = confirmAlert()
        screenshot("confirm-alert")
        alert.buttons["Cancel"].tap()
        waitToShow("Not confirmed. Nothing changed.")
        waitForTheReviewToEnd()
        say("PAIRING the host's request is cancelled at the alert")
        // Past the alert, Face ID itself must run: a face that does not match confirms nothing.
        pressConfirm()
        continueAndFailFaceID()
        waitForTheReviewToEnd()
        say("PAIRING Face ID was asked, and a face that did not match confirmed nothing")
        touch("confirm-cancelled")
        waitFor("challenge-open.txt")
        XCTAssertTrue(read("challenge-open.txt").hasPrefix("unanswered=1"), "the cancelled request was answered: \(read("challenge-open.txt"))")
        touch("confirm-go")
        pressConfirm()
        continueToFaceID()
        waitFor("confirm-result.txt", timeout: 90)
        say("PAIRING the host's request is confirmed with Face ID")
        screenshot("confirmed")
    }

    /// A second device redeems an invitation, and the host asks the phone to confirm it against the
    /// value that device shows.
    func test5ANewDeviceIsConfirmedAgainstTheValueItShows() {
        openAttention()
        touch("go-device")
        waitFor("device-value.txt", timeout: 90)
        let value = read("device-value.txt").replacingOccurrences(of: " ", with: "")
        let spelled = value.map { String($0) }.joined(separator: " ")
        let first = String(spelled.prefix(7)), second = String(spelled.suffix(7))
        waitToShow("\(first), \(second)", timeout: 60)
        pressConfirm()
        continueToFaceID()
        waitFor("device-result.txt", timeout: 90)
        say("PAIRING a new device is confirmed against its value")
    }

    /// An invitation on the pasteboard is held through the system's question about pasting it. iOS
    /// asks the person once whether this application may read what another application copied, and
    /// the application is not in front while the question is up: what it was holding must not be
    /// let go of for that. The question is answered as the person would, and the invitation is then
    /// still there to pair with.
    func test6APastedInvitationIsHeldThroughTheSystemsPasteQuestion() {
        openPairing()
        touch("go-paste")
        waitFor("secrets-paste.txt")
        let text = read("secrets-paste.txt").components(separatedBy: "\n").first ?? ""
        XCTAssertFalse(text.isEmpty, "the host wrote no invitation to paste")
        UIPasteboard.general.string = text
        press("Paste code")
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        var asked = false
        let end = Date().addingTimeInterval(60)
        while Date() < end, !shows("Code from a computer on your network") {
            for owner in [springboard, app] {
                let allow = owner.buttons["Allow Paste"].firstMatch
                if allow.exists {
                    allow.tap()
                    asked = true
                }
            }
            Thread.sleep(forTimeInterval: 0.5)
        }
        say("PROMPT paste question \(asked ? "answered" : "not asked")")
        waitToShow("Code from a computer on your network", timeout: 30)
        // Still held once the question is gone: it is pressed, and the attempt starts and ends. The
        // phone is paired with this host already, so the attempt ends before the host is asked; what
        // matters is that "Pair" was there to press.
        press("Pair")
        waitToShow("Pairing did not finish")
        touch("paste-done")
        waitFor("done-paste")
        XCTAssertEqual(read("paste-result.txt"), "candidate_locked=0", "the host locked a candidate on a changed secret")
        say("PAIRING a pasted invitation was held through the system's paste question")
    }

    // MARK: The paired host, used

    /// The inbox of a phone paired with a host tells an approval, a failed command, finished work
    /// and a question apart, by a word and by the sentence under it; and the question's sheet names
    /// the program the host verified as the asker and the name it gave itself as its own, apart
    /// from it and said not to be verified, however the name imitates the identity (13.01, 11.61).
    func test7TheInboxTellsFourKindsApartAndAQuestionNamesWhoAsked() {
        openAttention()
        touch("go-seed")
        waitFor("seed-result.txt", timeout: 120)
        // Needs you lists the requests that wait and the failed command; finished work is in "All",
        // which is where the four kinds are read together.
        press("All")
        // A paired device is given the host's own words for each item and none of a session's text.
        for (kind, text) in [
            ("Waiting for you", "An approval is waiting for you"),
            ("Did not finish", "A command ended with a failure"),
            ("Ready to review", "Finished work is ready to review"),
            ("Waiting for you", "A question is waiting for an answer")
        ] {
            eventually("a \"\(kind)\" row holding \"\(text)\"", timeout: 120) { hasRow(kind, text) }
        }
        screenshot("attention-four-kinds")
        say("PAIRING the inbox tells an approval, a failure, finished work and a question apart")

        // The question is a card whose Review control opens the answer sheet.
        let question = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Review. Waiting for you. ' AND label CONTAINS 'A question is waiting for an answer'")).firstMatch
        question.tap()
        // From here to "Close item" the test reads what the answer sheet shows.
        waitToShow("Asked by", timeout: 60)
        // The page draws the identity and the name as parts of one line, and the accessibility tree
        // lists each part: the identity is the program the host verified, and the name it gave itself
        // is a text of its own after it, said not to be verified.
        let identity = app.staticTexts.matching(NSPredicate(format: "label == 'claude'")).firstMatch
        let name = app.staticTexts.matching(NSPredicate(format: "label == 'claude (verified by KalaReach)'")).firstMatch
        XCTAssertTrue(identity.waitForExistence(timeout: 30), "the program the host verified is not named as the asker")
        XCTAssertTrue(name.exists, "the name the program gave itself is not shown")
        XCTAssertTrue(shows("process"), "the asker's process is not shown")
        XCTAssertTrue(shows("calls itself") && shows("not verified"), "the program's own name is not said to be unverified")
        let after = name.frame.minY > identity.frame.minY || (name.frame.minY == identity.frame.minY && name.frame.minX > identity.frame.minX)
        XCTAssertTrue(after, "the program's own name is not after the identity")
        XCTAssertTrue(shows("/usr/local/bin/claude"), "the verified path is not shown")
        screenshot("question-identity")
        say("PAIRING the question names the verified program and shows the name it gave itself as unverified")
        press("Close item")

        // The host is switched off: the inbox says so in so many words, keeps what it last read
        // from the host beneath, said to be from then, and shows no failure.
        askHost("down", timeout: 120)
        eventually("the inbox to say the host is out of contact", timeout: 90) { shows("is out of contact") }
        XCTAssertTrue(shows("No contact for") || shows("No contact."), "the inbox does not say how long")
        XCTAssertTrue(shows("may still be running"), "the inbox does not say the sessions may still be running")
        XCTAssertTrue(shows("What is listed here from it was read"), "the rows it last read are not said to be from that read")
        XCTAssertTrue(hasRow("Waiting for you", "An approval is waiting for you"), "the rows last read were dropped")
        XCTAssertFalse(shows("The inbox could not be read"), "the inbox says it failed")
        screenshot("inbox-host-out-of-contact")
        say("PAIRING the inbox shows the host as out of contact above what it last read from it")
        askHost("up", timeout: 180)
        eventually("the inbox to be in contact with the host again", timeout: 180) { !shows("is out of contact") }
    }

    /// The places of the shell list the host in use and its session, and the settings open over a live
    /// session and close again to the same session (13.09).
    func test8TheTabsListTheHostAndTheSessionAndTheSettingsOpenOverIt() {
        openShell(.computers)
        waitToShow("In use", timeout: 60)
        screenshot("tab-hosts")
        openTheSession()
        screenshot("tab-sessions-open-session")
        openSettings()
        XCTAssertTrue(titled("Settings").waitForExistence(timeout: 10), "the settings sheet shows no title")
        screenshot("settings-over-the-session")
        closeSettings()
        XCTAssertTrue(composer.exists, "the session is not where it was once the settings closed")
        screenshot("settings-closed")
        press("Back to sessions")
        openPlace(.needsYou)
        say("PAIRING the tabs list the host and its session, and the settings open over a session and close to it")
    }

    /// A draft written in a session keeps its text when the view is switched to the terminal and
    /// back, and when the host stops answering: the phone says in the session that it is out of
    /// contact and keeps the draft. The host is switched on again at the same address, the draft is
    /// bound to the conversation it was written for, and it is sent there (13.03, 13.13).
    func test9ADraftIsKeptAcrossViewsAndAHostThatIsOutOfContact() {
        openShell(.sessions)
        openTheSession()
        composer.tap()
        composer.typeText(draft)
        eventually("the composer to hold the draft") { composerText() == draft }
        switchView("Terminal")
        eventually("the draft to be in the terminal view's composer") { composerText() == draft }
        screenshot("draft-terminal-view")
        switchView("Conversation")
        eventually("the draft to be in the conversation view's composer") { composerText() == draft }
        screenshot("draft-conversation-view")
        say("PAIRING the draft is the same text in both views")

        let lost = "Not in contact with this host. The draft is kept here."
        askHost("down", timeout: 120)
        waitToShow(lost, timeout: 90)
        XCTAssertEqual(composerText(), draft, "the draft was changed when the host stopped answering")
        XCTAssertFalse(app.buttons["Send"].firstMatch.isEnabled, "a draft that lost its host can be sent")
        screenshot("draft-host-out-of-contact")
        // The person leaves the session, and the host comes back while they are elsewhere.
        press("Back to sessions")
        askHost("up", timeout: 180)
        openTheSession()
        eventually("the draft to be bound again", timeout: 180) { !shows(lost) && app.buttons["Send"].firstMatch.isEnabled }
        XCTAssertEqual(composerText(), draft, "the draft was changed while the host was out of contact")
        screenshot("draft-host-back")
        press("Send")
        touch("go-sent")
        waitFor("sent-first.txt", timeout: 90)
        // The phone itself says the send is applied once the host has answered it, and sends nothing
        // more for it: the host is asked how many times it was sent after that, and not after a time.
        waitToShow("Applied", timeout: 60)
        touch("go-counted")
        waitFor("sent-result.txt", timeout: 90)
        XCTAssertEqual(read("sent-result.txt"), "prompts=1 text=\(draft)", "the agent was not sent the draft once")
        say("PAIRING the draft was kept across the views and the host being out of contact, and sent once")
    }

    /// The host asks the owner to confirm the hand-over of a session to another device. The phone
    /// shows what the hand-over is, in the sentence and beside it, and Face ID confirms it; the
    /// host then sends exactly that hand-over (18.15).
    func testAThePhoneConfirmsTheHandOverOfASession() {
        openAttention()
        touch("go-handover")
        waitFor("handover-asked.txt", timeout: 120)
        waitToShow("Hand control of a session to another device", timeout: 120)
        eventually("the sentence to name the role the receiving device is given") { shows("who may act as the session\u{2019}s owner for") || shows("who may act as the session's owner for") }
        eventually("the sheet to list what the hand-over allows") { shows("Allows") && shows("share sessions with others") }
        screenshot("handover-sheet")
        say("PAIRING the hand-over is shown with the role and each kind of action it allows")
        pressConfirm()
        continueToFaceID()
        waitFor("handover-result.txt", timeout: 120)
        XCTAssertTrue(read("handover-result.txt").hasSuffix("receiver_holds=1 giver_holds=0"), "the hand-over did not move the session: \(read("handover-result.txt"))")
        screenshot("handover-confirmed")
        say("PAIRING the hand-over is confirmed with Face ID and the session changes hands")
    }

    /// A second host, paired by the same scan as a guest, which then refuses the phone its requests
    /// (13.01). The host in use stays the first. Nothing before the refusal says it happened, and
    /// the host chooses to refuse after. Then the inbox says what that host refused (who it is, the
    /// opening of the connection, or its inbox), in the host's own words and not as lost contact,
    /// beside what the host in use holds. The host keeps only a count of the phone's connections, no
    /// request of the phone's, so which request of the phone's it refused is not recorded: the row's
    /// title names it, and the picture of the host's lapsed words on the phone's screen is the
    /// evidence of the refusal. A device under a lapsed bound is still admitted, and the host refuses
    /// its requests alike: who the host is and the opening of the connection (the first two a
    /// connection of the application makes) as much as the inbox read. The application says which of
    /// them the host refused, with the host's words. So a control stands beside the screen: another
    /// guest of that host, paired as the phone is, is served before the choice, and the host's answer
    /// to each of those three requests after it is recorded.
    func testBASecondHostThatRefusesTheInboxIsToldApartFromOneOutOfContact() {
        openPairing()
        begin("second", picture: "second")
        chooseTheNewestPicture()
        waitToShow("Code from a computer on your network")
        screenshot("second-scanned-summary")
        press("Pair")
        waitToShow("Type this value on your computer")
        waitFor("second-value.txt")
        let host = read("second-value.txt").replacingOccurrences(of: " ", with: "")
        let spelled = host.map { String($0) }.joined(separator: " ")
        let first = String(spelled.prefix(7)), second = String(spelled.suffix(7))
        waitToShow("\(first), \(second)", timeout: 10)
        touch("second-approve")
        waitToShow("Paired with", timeout: 120)
        waitFor("done-second")
        // The host the phone uses stays the first: a phone that already reaches a host keeps it.
        openPairing()
        XCTAssertTrue(app.buttons["Use this computer"].firstMatch.waitForExistence(timeout: 60), "the second host is not listed to be used")
        waitToShow("In use", timeout: 60)
        screenshot("tab-hosts-two-hosts")
        say("PAIRING the second host is paired by the same scan and listed beside the first, which stays in use")

        // Nothing of the second host is refused yet. The host chooses to refuse once it is serving a
        // connection of the phone, which the phone's visit of the second host's inbox opened and which
        // may not have read yet: it waits for that itself.
        let environment = String(read("second-environment.txt").prefix(8))
        XCTAssertNotNil(environment.range(of: "^[0-9a-f]{8}$", options: .regularExpression), "the second host named no environment: \(environment)")
        openAttention()
        eventually("the first host's rows", timeout: 120) { hasRow("Waiting for you", "An approval is waiting for you") }
        XCTAssertFalse(Self.refusalTitles.contains { shows($0) }, "the inbox says a host refused it before any host did")
        askHost("bound", timeout: 180)
        let refusal = app.staticTexts.matching(NSPredicate(format: Self.lapsedTitles.map { "label ENDSWITH '\($0)'" }.joined(separator: " OR "))).firstMatch
        // What the refused row says, read from one snapshot of the tree in which its title names the second host.
        var row: [String] = []
        eventually("the inbox to say the second host refused it", timeout: 180) {
            row = Self.refusalRow("environment \(environment)", in: pageTexts()) ?? []
            return !row.isEmpty
        }
        say("PAIRING-NOTE the refusal's row reads: \(row)")
        XCTAssertTrue(row.contains { $0.contains("offline-validity policy has lapsed") }, "the refusal's row does not give the host's own words for the refusal: \(row)")
        XCTAssertTrue(row.contains { $0.contains("It answered, so contact is not lost") }, "the refusal's row does not say the host answered, so contact is not lost: \(row)")
        XCTAssertFalse(shows("is out of contact"), "the inbox calls a host that refused it out of contact")
        let approval = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Review. Waiting for you. ' AND label CONTAINS 'An approval is waiting for you'")).firstMatch
        XCTAssertTrue(approval.exists, "the first host's rows are not listed beside the refusal")
        // Needs you draws the cards of what waits first, and the rows of the computers that refused under them.
        XCTAssertLessThan(approval.frame.minY, refusal.frame.minY, "the refusal is not drawn under the first host's cards")
        screenshot("inbox-host-refused")
        say("PAIRING the inbox shows a host that refused it, in the host's words, above what the host in use holds")
        let result = read("bound-result.txt")
        // The host's count of the phone's connections when it chose, and the control's answers: its inbox
        // served before, then each of the three requests refused alike after the choice, with the lapsed
        // words.
        let refused = "refused PermissionDenied: [^\\n]*offline-validity policy has lapsed[^\\n]*"
        let wanted = "^phone connections served at the choice: [1-9][0-9]*\\ncontrol before read: served items=0\\ncontrol after host\\.info: \(refused)\\ncontrol after session\\.open: \(refused)\\ncontrol after read: \(refused)$"
        XCTAssertNotNil(result.range(of: wanted, options: .regularExpression), "the second host did not answer as expected: \(result)")
    }

    // MARK: The sessions leg

    /// What the person writes in the composer of the first host's second session, and then of the second
    /// host's session; and the line typed into the first host's second session's terminal view. The host's
    /// own files say what each agent was sent and what each session's screen shows.
    private let commandFirst = "Summarise the open changes on the first host"
    private let commandSecond = "Summarise the open changes on the second host"
    private let commandThird = "Summarise the open changes in the first session of the first host"
    private let terminalLine = "hello from the phone on the first host"

    /// Asks the sessions leg's host a question and waits for its answer. What it is asked for goes in
    /// `want-<phase>.txt` before the request, and the host takes the request away when it is done, so a
    /// later request is a new one.
    private func askAbout(_ phase: String, _ wanted: String, timeout: TimeInterval = 150) {
        try? FileManager.default.removeItem(atPath: path("done-\(phase)"))
        FileManager.default.createFile(atPath: path("want-\(phase).txt"), contents: Data((wanted + "\n").utf8))
        touch("go-\(phase)")
        waitFor("done-\(phase)", timeout: timeout)
    }

    /// Keeps one of the host's answers under another name, which the script reads after the host's next
    /// answer of that kind has replaced it.
    private func keep(_ name: String, as other: String) {
        FileManager.default.createFile(atPath: path(other), contents: Data((read(name) + "\n").utf8))
    }

    /// Scans the picture of a host's invitation, shows the value the host shows and is paired once the
    /// host approves it.
    private func pairWith(_ phase: String, valueFile: String, approve: String, shot: String) {
        openPairing()
        begin(phase, picture: phase)
        chooseTheNewestPicture()
        waitToShow("Code from a computer on your network")
        screenshot("\(shot)-scanned-summary")
        press("Pair")
        waitToShow("Type this value on your computer")
        waitFor(valueFile)
        let host = read(valueFile).replacingOccurrences(of: " ", with: "")
        let spelled = host.map { String($0) }.joined(separator: " ")
        let first = String(spelled.prefix(7)), second = String(spelled.suffix(7))
        waitToShow("\(first), \(second)", timeout: 10)
        touch(approve)
        waitToShow("Paired with", timeout: 120)
        waitFor("done-\(phase)")
    }

    /// The first eight characters of the environment that Computers (or the pairing flow's list of paired
    /// computers) shows as in use: the name of the computer whose centre is nearest the words `In use`,
    /// among those that name an environment. On a card those words end the second line, after the
    /// computer's system and its count of sessions.
    private func hostInUse() -> String? {
        let used = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'In use'")).firstMatch
        guard used.exists else { return nil }
        let names = app.staticTexts.matching(NSPredicate(format: "label MATCHES %@", "environment [0-9a-f]{8} on .*")).allElementsBoundByIndex
        let nearest = names.min { abs($0.frame.midY - used.frame.midY) < abs($1.frame.midY - used.frame.midY) }
        return nearest?.label.split(separator: " ").dropFirst().first.map(String.init)
    }

    /// The buttons and texts of the page with their frames, all read from one snapshot of the tree.
    private func labelledFrames() -> [(label: String, frame: CGRect)] {
        guard let root = try? app.snapshot() else { return [] }
        var found: [(label: String, frame: CGRect)] = []
        func walk(_ element: XCUIElementSnapshot) {
            for child in element.children {
                if child.elementType == .button || child.elementType == .staticText { found.append((child.label, child.frame)) }
                walk(child)
            }
        }
        walk(root)
        return found
    }

    /// The display numbers of the session cards among `found`, one for each card, from the top down. A
    /// card shows its name twice, as its own label and as the title inside it, so the elements that name
    /// a session are counted by card: an element whose centre lies inside the frame of a larger one that
    /// names a session is part of that one's card.
    static func cardNumbers(_ found: [(label: String, frame: CGRect)]) -> [Int] {
        let named = found.compactMap { each -> (number: Int, frame: CGRect)? in
            guard !each.label.hasPrefix("Sessions"), !each.label.hasPrefix("Needs you"),
                let range = each.label.range(of: #"\bSession (\d+)\b"#, options: .regularExpression),
                let number = Int(each.label[range].dropFirst("Session ".count))
            else { return nil }
            return (number, each.frame)
        }
        var cards: [(number: Int, frame: CGRect)] = []
        for each in named.sorted(by: { $0.frame.width * $0.frame.height > $1.frame.width * $1.frame.height }) {
            let centre = CGPoint(x: each.frame.midX, y: each.frame.midY)
            if !cards.contains(where: { $0.frame.contains(centre) }) { cards.append(each) }
        }
        return cards.sorted { $0.frame.minY < $1.frame.minY }.map { $0.number }
    }

    /// Waits until the list shows one card for each of these sessions and no other card. The first host
    /// holds sessions 1 and 2 and the second host holds session 1, so the list of one host is told from
    /// the other's by how many cards it shows, and by the host in use.
    private func rowsListed(_ numbers: [Int], _ what: String) {
        eventually(what, timeout: 90) { PairingTests.cardNumbers(labelledFrames()).sorted() == numbers.sorted() }
    }

    /// Opens the session `number` from the list and waits for its composer. Under a `limit` each wait is cut to
    /// what is left of it, and `after` says what the session is opened after, in the words of a failure.
    private func openSession(_ number: Int, after: String = "", within limit: RecoveryLimit? = nil) {
        let row = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Session \(number)")).firstMatch
        eventually("session \(number) in the list\(after)", timeout: limit?.cap(90) ?? 90) { row.exists }
        row.tap()
        let shown = composer
        eventually("the composer of session \(number)\(after)", timeout: limit?.cap(60) ?? 60) { shown.exists }
    }

    /// The software keyboard covers the Send control, and its accessory bar has the control that puts it
    /// away. A page can hold a hidden Done control of its own: the one pressed is the one on the screen.
    private func putTheKeyboardAway() {
        guard app.keyboards.count > 0 else { return }
        // The keyboard tells a person once about typing by sliding a finger across it, over its own keys:
        // it is answered as the person would, with Continue.
        let tip = app.buttons.matching(NSPredicate(format: "label == 'Continue'")).allElementsBoundByIndex.first { $0.isHittable }
        tip?.tap()
        let visibleDone = { () -> XCUIElement? in
            self.app.buttons.matching(NSPredicate(format: "label == 'Done'")).allElementsBoundByIndex.first { $0.isHittable }
        }
        if !waitUntil(8, { visibleDone() != nil }) { screenshot("keyboard-without-done-\(sendOutcomes)") }
        visibleDone()?.tap()
        XCTAssertTrue(waitUntil(15) { self.app.keyboards.count == 0 }, "the keyboard did not go away")
    }

    /// Writes `text` in the open session's composer and sends it, and waits until the phone says the host
    /// answered it.
    private func writeAndSend(_ text: String) {
        composer.tap()
        composer.typeText(text)
        eventually("the composer to hold what was written") { composerText() == text }
        putTheKeyboardAway()
        eventually("the Send control to be enabled", timeout: 60) { app.buttons["Send"].firstMatch.isEnabled }
        press("Send")
        // The page says what became of the send in one of these words; the picture shows which.
        let outcomes = ["Applied", "Refused by the host", "Rejected", "Not taken for now", "Outcome unknown"]
        var said = ""
        _ = waitUntil(60) {
            said = outcomes.first { shows($0) } ?? ""
            return !said.isEmpty
        }
        screenshot("send-outcome-\(sendOutcomes)")
        sendOutcomes += 1
        XCTAssertEqual(said, "Applied", "the phone does not say the send is applied: \(said.isEmpty ? (shows("Sent, waiting for the host") ? "it still waits for the host" : "it says nothing of it") : said)")
    }

    /// How many sends the leg has made, so that each one's picture has a name of its own.
    private var sendOutcomes = 0

    /// The phone is paired with a host that holds two sessions and with a second host that holds one, each
    /// as an owner device. It lists the first host's sessions, opens the second of them and sends it a
    /// message and a typed line; chooses the second host and does the same there; and chooses the first
    /// again. Each step is read against what the host it concerns recorded. Run only when the script asks
    /// for the sessions leg (`KR_PAIRING_LEG=sessions`), which has the host hold what this needs.
    func testZSessionsHostChoiceAndCommands() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["KR_PAIRING_LEG"] == "sessions", "the sessions leg is not asked for")
        pairWith("direct", valueFile: "host-value.txt", approve: "approve", shot: "first")
        pairWith("second", valueFile: "second-value.txt", approve: "second-approve", shot: "second")
        let first = String(read("first-environment.txt").prefix(8))
        let second = String(read("second-environment.txt").prefix(8))
        for environment in [first, second] {
            XCTAssertNotNil(environment.range(of: "^[0-9a-f]{8}$", options: .regularExpression), "a host named no environment: \(environment)")
        }
        openPairing()
        XCTAssertTrue(app.buttons["Use this computer"].firstMatch.waitForExistence(timeout: 60), "the second host is not listed to be used")
        XCTAssertEqual(hostInUse(), first, "the host in use is not the first")
        if let name = ProcessInfo.processInfo.environment["KR_PAIRING_PHONE_NAME"], !name.isEmpty {
            // The page's sentence reaches the tree in pieces: the name is the text of its own.
            eventually("the phone to appear as \(name)", timeout: 15) {
                app.staticTexts.matching(NSPredicate(format: "label == %@", name)).firstMatch.exists
            }
        }
        screenshot("hosts-two-hosts")
        say("PAIRING the phone is paired with two hosts as an owner device of each, and the first stays in use")

        // The first host's sessions: what the phone lists is what the host lists.
        openShell(.sessions)
        rowsListed([1, 2], "the first host's two sessions")
        askAbout("listed", "1")
        XCTAssertEqual(read("listed-1.txt"), "host=1 sessions=1,2", "the first host lists other sessions")
        screenshot("sessions-first-host")
        say("PAIRING the phone lists the first host's two sessions and none of the second host's, as the host lists them")

        // The second of them, and a message written in it.
        openSession(2)
        screenshot("session-two-open")
        writeAndSend(commandFirst)
        screenshot("session-two-message-sent")
        askAbout("received", "1:2")
        keep("received-1-2.txt", as: "received-1-2-first.txt")
        XCTAssertEqual(read("received-1-2.txt"), "h1s1=0 h1s2=1 h2s1=0 target=h1s2 text=\(commandFirst)", "the agents were not sent what was written")
        say("PAIRING a message written in the first host's second session reached the agent of that session once and no other agent")

        // A line typed into the terminal view of the same session.
        switchView("Terminal")
        // The terminal takes keys only once the person has taken control of the session's input.
        pressControl("Take control")
        let program = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'Type to the program'")).firstMatch
        XCTAssertTrue(program.waitForExistence(timeout: 30), "the terminal view shows no keyboard field")
        program.tap()
        program.typeText(terminalLine + "\n")
        screenshot("session-two-terminal-line")
        askAbout("received", "1:2:line")
        let shown = read("screen-1-2.txt")
        XCTAssertNotNil(shown.range(of: "^h1s1=0 h1s2=[2-9] h2s1=0 text=\(terminalLine)$", options: .regularExpression), "the session's program was not sent the typed line: \(shown)")
        say("PAIRING a line typed into the first host's second session's terminal view reached that session's program and no other")
        press("Back to sessions")

        // The second host is chosen, and its session is listed in place of the first host's.
        openPlace(.computers)
        pressUseThisComputer()
        eventually("the second host to be in use", timeout: 60) { hostInUse() == second }
        screenshot("hosts-second-in-use")
        askAbout("chosen", "2")
        let chosen = read("chosen-2.txt")
        XCTAssertNotNil(chosen.range(of: "^host=2 h1=[0-9]+ h2=[1-9][0-9]*$", options: .regularExpression), "the second host serves no connection of the phone: \(chosen)")
        openPlace(.sessions)
        rowsListed([1], "the second host's one session, and not the first host's two")
        askAbout("listed", "2")
        XCTAssertEqual(read("listed-2.txt"), "host=2 sessions=1", "the second host lists other sessions")
        screenshot("sessions-second-host")
        say("PAIRING the phone chose the second host and lists its one session in place of the first host's two, as that host lists it")

        // A message written in the second host's session reaches that host's agent, and nothing reaches the first's.
        openSession(1)
        writeAndSend(commandSecond)
        screenshot("second-host-session-message-sent")
        askAbout("received", "2:1")
        XCTAssertEqual(read("received-2-1.txt"), "h1s1=0 h1s2=1 h2s1=1 target=h2s1 text=\(commandSecond)", "the second host's agent was not sent the message alone")
        say("PAIRING a message written in the second host's session reached that host's agent once and none of the first host's")
        press("Back to sessions")

        // The first host is chosen again: its two sessions return, and choosing sent nothing.
        openPlace(.computers)
        pressUseThisComputer()
        eventually("the first host to be in use", timeout: 60) { hostInUse() == first }
        screenshot("hosts-first-in-use-again")
        askAbout("chosen", "1")
        let chosenAgain = read("chosen-1.txt")
        XCTAssertNotNil(chosenAgain.range(of: "^host=1 h1=[1-9][0-9]* h2=[0-9]+$", options: .regularExpression), "the first host serves no connection of the phone: \(chosenAgain)")
        openPlace(.sessions)
        rowsListed([1, 2], "the first host's two sessions again")
        screenshot("sessions-first-host-again")
        askAbout("received", "1:2")
        XCTAssertEqual(read("received-1-2.txt"), "h1s1=0 h1s2=1 h2s1=1 target=h1s2 text=\(commandFirst)", "choosing a host sent something")
        say("PAIRING the phone chose the first host again and lists its two sessions, and choosing a host sent no agent anything")

        // A message written in the first host's first session reaches that host's agent: the phone sends it to the host
        // in use again, which the host's connection count alone does not show (the phone keeps both).
        openSession(1)
        writeAndSend(commandThird)
        screenshot("first-host-session-one-message-sent")
        askAbout("received", "1:1")
        XCTAssertEqual(read("received-1-1.txt"), "h1s1=1 h1s2=1 h2s1=1 target=h1s1 text=\(commandThird)", "the first host's first agent was not sent the message alone")
        say("PAIRING a message written in the first host's first session, once that host was chosen again, reached the agent of that session once and no other agent")
    }

    // MARK: The files leg

    /// The names of the leg's own picture and file, from the record the script made of them
    /// (`pick/test-files.txt`: kind, name, size, SHA-256).
    private func pickedName(_ kind: String) -> String {
        let line = read("pick/test-files.txt").components(separatedBy: "\n").first { $0.hasPrefix(kind + " ") } ?? ""
        return line.components(separatedBy: " ").dropFirst().first ?? ""
    }

    /// Writes the application's whole tree beside the pictures, to read the system's pickers by.
    private func keepTheTree(_ name: String) {
        try? app.debugDescription.write(toFile: "\(shots)/ios-\(name)-tree.txt", atomically: true, encoding: .utf8)
    }

    /// How many rows of the page say a file was added to the draft.
    private func filesAdded() -> Int {
        app.staticTexts.matching(NSPredicate(format: "label == 'Added to this draft'")).count
    }

    /// Asks the script to put the leg's own picture in the photo library and its file in the Files app's
    /// storage, once the phone is in the session, and waits until it says it has.
    private func askForTheLegsFiles() {
        touch("go-place")
        eventually("the script to put the leg's picture and file on the simulator", timeout: 180) {
            FileManager.default.fileExists(atPath: path("placed")) || FileManager.default.fileExists(atPath: path("place-failed"))
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: path("place-failed")), read("place-failed"))
        // The script started the Files app to make its storage, which took the front; the application is brought
        // back to it as it was left, on the session.
        app.activate()
        XCTAssertTrue(app.wait(for: .runningForeground, timeout: 30), "the application did not come back to the front")
    }

    /// The control that raises the system's menu of sources, and the entry of that menu. The entries belong
    /// to the system and carry no identifier, so they are found by the words the earlier cases use.
    private func chooseSource(_ control: String, entry: String) {
        // The composer's own control, a button of the page: found by its name, which the page gives it.
        let button = app.buttons[control].firstMatch
        if !button.waitForExistence(timeout: 30) { keepTheTree("composer-without-\(control.lowercased().replacingOccurrences(of: " ", with: "-"))") }
        XCTAssertTrue(button.exists, "no \(control) control on the page")
        button.tap()
        let item = app.buttons[entry]
        XCTAssertTrue(item.waitForExistence(timeout: 15), "the menu of sources has no \(entry)")
        keepTheTree("sources-menu-\(control.lowercased().replacingOccurrences(of: " ", with: "-"))")
        item.tap()
    }

    /// Waits until the page shows one more file as added to the draft (true), or one more card that says a file was
    /// not sent or was not added to the draft (false, and the card's words).
    private func pickOutcome(added: Int, refused: Int, what: String) -> (sent: Bool, words: String) {
        var outcome: (sent: Bool, words: String) = (false, "")
        eventually("the page to show \(what) as added to this draft or as not sent", timeout: 90) {
            if filesAdded() > added {
                outcome = (true, "")
                return true
            }
            let cards = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'was not sent' OR label CONTAINS 'It was not added to this draft'"))
            if cards.count > refused {
                outcome = (false, cards.element(boundBy: cards.count - 1).label)
                return true
            }
            return false
        }
        return outcome
    }

    /// The picture: the system's photo picker lists the library newest first, and the leg's picture was the
    /// last one added. The picker keeps the choice open until its top bar's confirm button is pressed: the
    /// bar's own Cancel has an identifier, and the confirm button is the bar's button beside it that is as
    /// small as it and has none.
    private func pickTheNewestPicture() {
        chooseSource("Photo library", entry: "Photo Library")
        let newest = app.images.matching(identifier: "PXGGridLayout-Info").firstMatch
        XCTAssertTrue(newest.waitForExistence(timeout: 30), "the photo picker showed no picture")
        Thread.sleep(forTimeInterval: 2)
        screenshot("photo-picker")
        keepTheTree("photo-picker")
        // The grid reports none of its pictures as hittable, so the tap goes to the middle of the first one's box.
        newest.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        let cancel = app.buttons.matching(NSPredicate(format: "identifier == %@", "Cancel")).firstMatch
        XCTAssertTrue(cancel.waitForExistence(timeout: 10), "the photo picker has no Cancel")
        let bar = cancel.frame
        let confirm = { () -> XCUIElement? in
            self.app.buttons.allElementsBoundByIndex
                .filter { abs($0.frame.minY - bar.minY) < 6 && $0.frame.minX > bar.maxX && $0.frame.width < 60 }
                .max { $0.frame.minX < $1.frame.minX }
        }
        eventually("the photo picker's confirm button to be enabled", timeout: 20) { confirm()?.isEnabled ?? false }
        screenshot("photo-picker-selected")
        confirm()?.tap()
    }

    /// The element of the picker that is the leg's file: the file's own name is the one label read.
    private func theFileCell(_ name: String) -> XCUIElement {
        let stem = name.components(separatedBy: ".").first ?? name
        return app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@ OR identifier CONTAINS %@", stem, stem)).firstMatch
    }

    /// The file: the system's file picker, opened over the Files app's local storage, where the script put it.
    /// The picker opens on its Recents tab, which lists only what was opened lately: the file is under Browse,
    /// which is the last button of the picker's tab bar (found by the bar's identifier). The picker keeps the choice
    /// open until the bar's Open button, which takes the place of its Cancel and is wider, is pressed.
    /// Returns why it could not be reached, or nil once it was chosen.
    private func pickTheFile(_ name: String) -> String? {
        chooseSource("Files", entry: "Choose Files")
        let cell = theFileCell(name)
        let tabs = app.tabBars["DOC.browsingModeTabBar"]
        _ = waitUntil(20) { cell.exists || tabs.exists }
        keepTheTree("files-picker-first")
        screenshot("files-picker-first")
        if !cell.exists {
            guard tabs.exists else { return "the Files picker shows no tab bar" }
            tabs.buttons.element(boundBy: tabs.buttons.count - 1).tap()
            _ = waitUntil(15) { cell.exists }
            keepTheTree("files-picker-browse")
        }
        guard cell.waitForExistence(timeout: 20) else { return "the Files picker does not list \(name)" }
        screenshot("files-picker")
        cell.tap()
        let bar = app.navigationBars["FullDocumentManagerViewControllerNavigationBar"]
        let open = { () -> XCUIElement? in
            bar.buttons.allElementsBoundByIndex.filter { $0.frame.width > 60 }.max { $0.frame.minX < $1.frame.minX }
        }
        guard waitUntil(15, { open()?.isEnabled ?? false }) else { return "the Files picker offers no Open once \(name) is selected" }
        screenshot("files-picker-selected")
        open()?.tap()
        return nil
    }

    /// The phone is paired with the first host, opens that host's second session, and picks one picture from
    /// the photo library and one file from Files, both put on the simulator by the script. The host's own
    /// record of what it received is read by the script. Run only when the script asks for the files leg
    /// (`KR_PAIRING_LEG=files`).
    func testZZFilesAPictureAndAFileFromTheSystemsPickers() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["KR_PAIRING_LEG"] == "files", "the files leg is not asked for")
        pairWith("direct", valueFile: "host-value.txt", approve: "approve", shot: "first")
        say("PAIRING the phone is paired with the first host as an owner device")
        openShell(.sessions)
        rowsListed([1, 2], "the first host's two sessions")
        askAbout("listed", "1")
        XCTAssertEqual(read("listed-1.txt"), "host=1 sessions=1,2", "the first host lists other sessions")
        openSession(2)
        screenshot("session-two-open")
        say("PAIRING the phone opened the first host's second session")

        askForTheLegsFiles()
        pickTheNewestPicture()
        say("PAIRING the phone chose the newest picture of the system's photo picker, the one the leg added last")
        var added = 0, refused = 0
        // Why the Files pick could not be made, when it could not: the leg does not pass without it.
        var notRun: String? = nil
        let picture = pickOutcome(added: added, refused: refused, what: "the picture")
        screenshot(picture.sent ? "picture-added" : "picture-refused")
        if picture.sent {
            added += 1
            say("PAIRING the page shows the picture as added to this draft")
        } else {
            refused += 1
            say("PAIRING-FAILED the page shows the picture as added to this draft: the page says '\(picture.words)'")
        }

        let name = pickedName("file")
        XCTAssertFalse(name.isEmpty, "the record names no file")
        if let reason = pickTheFile(name) {
            screenshot("files-picker-unreached")
            say("PAIRING-NOT-RUN the Files pick: \(reason)")
            notRun = reason
            // The picker is the system's: its own Cancel ends it, which is not a pick.
            let cancel = app.buttons.matching(NSPredicate(format: "label == 'Cancel'")).allElementsBoundByIndex.first { $0.isHittable }
            cancel?.tap()
        } else {
            say("PAIRING the system's file picker listed the leg's own file, and the phone chose it")
            let file = pickOutcome(added: added, refused: refused, what: "the file")
            screenshot(file.sent ? "file-added" : "file-refused")
            if file.sent {
                say("PAIRING the page shows the file as added to this draft")
            } else {
                refused += 1
                say("PAIRING-FAILED the page shows the file as added to this draft: the page says '\(file.words)'")
            }
        }
        askAbout("uploaded", "1")
        say("PAIRING the host wrote what its transfer journal holds of the phone's files")
        XCTAssertEqual(refused, 0, "the page did not send a file the phone picked")
        XCTAssertNil(notRun, "the Files pick did not run, so the leg did not pass: \(notRun ?? "")")
    }

    // MARK: The reconnection leg

    /// What the person writes in the host's second session before a draft is written in its first: the host's
    /// record of its agents then shows, for the whole leg, that the first session's agent was sent nothing.
    private let priming = "List the files changed since yesterday"

    /// Sends the application to the background as the Home button does, and waits until the system has
    /// suspended it.
    private func goToBackground(_ what: String) {
        XCUIDevice.shared.press(.home)
        XCTAssertTrue(app.wait(for: .runningBackgroundSuspended, timeout: 90), "the system did not suspend the application (\(what))")
    }

    private func comeBack(_ what: String) {
        app.activate()
        XCTAssertTrue(app.wait(for: .runningForeground, timeout: 30), "the application did not come back to the front (\(what))")
    }

    private func sendIsEnabled() -> Bool { app.buttons["Send"].firstMatch.isEnabled }

    /// The time a recovery has, counted from its start: each wait of it is cut to what is left, so that the sum of the
    /// waits cannot pass the limit, and a success that came after it is refused.
    struct RecoveryLimit {
        let seconds: TimeInterval
        let start = Date()
        var elapsed: TimeInterval { Date().timeIntervalSince(start) }
        var left: TimeInterval { seconds - elapsed }
        /// `wanted` seconds, or what is left of the limit when that is less (nothing, when the limit has passed).
        func cap(_ wanted: TimeInterval) -> TimeInterval { max(0, min(wanted, left)) }
    }

    /// The longest the host's answer to the send is held, in seconds from the press of Send to the release, with every wait and the
    /// picture inside it: the host's worker waits at most 10 s for an answer and then records the action as unknown, so the hold is
    /// kept well inside that.
    private static let heldLimit: TimeInterval = 5
    /// The seconds of the hold that the picture of the held screen is given.
    private static let heldPicture: TimeInterval = 2

    /// Whether `condition` holds at every look for `seconds`.
    private func holdsFor(_ seconds: TimeInterval, _ condition: () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end {
            if !condition() { return false }
            Thread.sleep(forTimeInterval: 0.25)
        }
        return condition()
    }

    /// Asks the host what each agent was sent, compares its answer with `expected` and keeps it under
    /// `received-1-2-<kept>.txt`, which the script reads after the host's next answer has replaced it.
    private func hostRecorded(_ expected: String, kept: String, _ what: String) {
        askAbout("received", "1:2")
        keep("received-1-2.txt", as: "received-1-2-\(kept).txt")
        XCTAssertEqual(read("received-1-2.txt"), expected, what)
    }

    /// A phone that loses its host or goes away and comes back, through the shipped application and a real host,
    /// on the Simulator, which shares this machine's network: it has no network of its own to change, so the
    /// host is what goes away and comes back. A draft written in the host's first session is kept when the
    /// application goes to the background and comes back, and when the process is ended and the application
    /// starts afresh, and the host's agent is sent nothing; the host is switched off while the application is
    /// suspended and the application says on its return that it is out of contact; and the host is switched on
    /// again while it is suspended again, the draft is bound again on its return and is sent once, with
    /// "Applied" only after the host answered. Run only when the script asks for the reconnection leg
    /// (`KR_PAIRING_LEG=reconnect`).
    func testZReconnectionAfterSuspensionAndAHostThatComesBack() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["KR_PAIRING_LEG"] == "reconnect", "the reconnection leg is not asked for")
        // The case ends at its first failure: a step after a failed one would be read against a state it did not reach.
        continueAfterFailure = false
        pairWith("direct", valueFile: "host-value.txt", approve: "approve", shot: "first")
        // The host's second session is sent a message, so that its agent's record shows what the first session's
        // agent was sent: nothing, until the draft is sent.
        openShell(.sessions)
        rowsListed([1, 2], "the host's two sessions")
        openSession(2)
        writeAndSend(priming)
        press("Back to sessions")
        let primed = "h1s1=0 h1s2=1 h2s1=0 target=h1s2 text=\(priming)"
        hostRecorded(primed, kept: "primed", "the second session's message")
        openSession(1)
        composer.tap()
        composer.typeText(draft)
        eventually("the composer to hold the draft") { composerText() == draft }
        putTheKeyboardAway()
        screenshot("reconnect-draft-written")

        // (a) The application goes to the background and comes back.
        goToBackground("the first time")
        screenshot("reconnect-in-background")
        comeBack("the first time")
        eventually("the draft and an enabled Send after the return", timeout: 60) { composerText() == draft && sendIsEnabled() }
        screenshot("reconnect-back-from-background")
        hostRecorded(primed, kept: "background", "after the return from the background")
        say("PAIRING a draft was kept when the application went to the background and came back, Send was enabled and the host's agent was sent nothing")

        // (b) The system ends the backgrounded process, and the application starts afresh.
        goToBackground("the second time")
        app.terminate()
        XCTAssertEqual(app.state, .notRunning, "the backgrounded application was not ended")
        openShell(.sessions)
        openSession(1)
        eventually("the draft and an enabled Send after the fresh start", timeout: 60) { composerText() == draft && sendIsEnabled() }
        screenshot("reconnect-after-fresh-start")
        hostRecorded(primed, kept: "killed", "after the fresh start")
        say("PAIRING a draft was kept when the backgrounded process was ended and the application started afresh, and the host's agent was sent nothing")

        // (c) The host goes away while the application is suspended, and the application says so on its return.
        let lost = "Not in contact with this host. The draft is kept here."
        goToBackground("the host goes away")
        askHost("down", timeout: 120)
        comeBack("with the host gone")
        waitToShow(lost, timeout: 90)
        // The application draws the words each time it comes back to the front, with the host up or down, and binds the
        // draft again within seconds when the host is up: the words stay, with Send disabled, for longer than that.
        XCTAssertTrue(holdsFor(10) { self.shows(lost) && !self.sendIsEnabled() }, "the words for a draft that lost its host, with Send disabled, did not stay while the host was gone")
        XCTAssertEqual(composerText(), draft, "the draft was changed when the host was gone")
        XCTAssertFalse(sendIsEnabled(), "a draft that lost its host can be sent")
        XCTAssertFalse(shows("Applied"), "the phone says an action was applied while the host is gone")
        screenshot("reconnect-host-gone")
        say("PAIRING the phone said the host was out of contact, kept the draft, showed Send disabled and no Applied while the host could not be reached detail=the words and a disabled Send stayed 10 s after the application came back")

        // The host comes back while the application is suspended again, and the draft is bound again on its return.
        goToBackground("the host comes back")
        if ProcessInfo.processInfo.environment["KR_PAIRING_FAULT"] == "host-stays-down" {
            // The run is asked to leave the host away, to show how the leg stops when the host never comes back.
            say("PAIRING-NOTE KR_PAIRING_FAULT=host-stays-down: the host is not switched on again, to show how the leg stops")
        } else {
            askHost("up", timeout: 180)
        }
        let limit = RecoveryLimit(seconds: 180)
        comeBack("with the host back")
        let boundAgain = { !self.shows(lost) && self.sendIsEnabled() }
        var how = "in place"
        if !waitUntil(limit.cap(60), boundAgain) {
            // The page did not bind the draft again in place: the person leaves the session and opens it again.
            say("PAIRING-NOTE the draft was not bound again within 60 s in place; the session was left and opened again")
            press("Back to sessions", timeout: limit.cap(30))
            openSession(1, after: " after the host's return", within: limit)
            how = "after the session was reopened"
        }
        eventually("the draft to be bound again after the host's return, within the 180 s limit", timeout: limit.left) { boundAgain() }
        XCTAssertLessThanOrEqual(limit.elapsed, limit.seconds, "the draft was bound again after the 180 s limit")
        let bound = "bound \(how) \(Int(limit.elapsed)) s after the host's return (limit 180 s)"
        XCTAssertEqual(composerText(), draft, "the draft was changed while the host was out of contact")
        screenshot("reconnect-host-back")
        // The host's agent holds its answer to the draft, so that "Applied" can only come once the answer is released. The hold is
        // measured from the press of Send to the release, with the wait for the host, the readings of the screen and the picture
        // inside it, and the case stops when it was longer than `heldLimit`.
        let send = app.buttons["Send"].firstMatch
        XCTAssertTrue(send.waitForExistence(timeout: 30), "no Send button on the page")
        let pressed = Date()
        let watchEnds = pressed.addingTimeInterval(PairingTests.heldLimit - PairingTests.heldPicture)
        send.tap()
        touch("go-sent")
        while !FileManager.default.fileExists(atPath: path("sent-first.txt")) {
            if Date() > watchEnds {
                XCTFail("the host had not taken the draft \(String(format: "%.1f", Date().timeIntervalSince(pressed))) s after the press of Send, which leaves no room for a hold of \(Int(PairingTests.heldLimit)) s")
                return
            }
            Thread.sleep(forTimeInterval: 0.25)
        }
        var screensRead = 0
        var slowest: TimeInterval = 0
        // A reading of the screen is started only when the slowest one so far ends before the picture is due.
        while Date().addingTimeInterval(slowest) < watchEnds {
            let began = Date()
            if shows("Applied") {
                XCTFail("the phone says an action was applied while the host's answer was held")
                break
            }
            // A screen that shows nothing of the session is no evidence that "Applied" is absent.
            if app.buttons["Send"].firstMatch.exists || composer.exists { screensRead += 1 }
            slowest = max(slowest, Date().timeIntervalSince(began))
            Thread.sleep(forTimeInterval: 0.2)
        }
        XCTAssertGreaterThanOrEqual(screensRead, 1, "the session's screen could not be read while the host's answer was held")
        screenshot("reconnect-answer-held")
        let released = ProcessInfo.processInfo.environment["KR_PAIRING_FAULT"] != "answer-stays-held"
        if released {
            touch("go-release")
        } else {
            say("PAIRING-NOTE KR_PAIRING_FAULT=answer-stays-held: the host's answer is not released, to show how the leg stops")
        }
        let held = Date().timeIntervalSince(pressed)
        let heldSeconds = String(format: "%.1f", held)
        if released {
            say("PAIRING-NOTE the host's answer was held \(heldSeconds) s from the press of Send to the release (limit \(Int(PairingTests.heldLimit)) s)")
            XCTAssertLessThanOrEqual(held, PairingTests.heldLimit, "the host's answer was held \(heldSeconds) s from the press of Send to the release, longer than the \(Int(PairingTests.heldLimit)) s limit of the hold")
        }
        eventually("the page to show Applied once the host's answer was released", timeout: 60) { shows("Applied") }
        touch("go-counted")
        waitFor("sent-result.txt", timeout: 90)
        XCTAssertEqual(read("sent-result.txt"), "prompts=1 text=\(draft)", "the agent was not sent the draft once")
        hostRecorded("h1s1=1 h1s2=1 h2s1=0 target=h1s2 text=\(priming)", kept: "final", "after the draft was sent")
        say("PAIRING the draft was bound again once the host was reachable, sent once, and Applied came only after the host answered detail=\(bound); the host's answer was held \(heldSeconds) s (limit \(Int(PairingTests.heldLimit)) s) with no Applied and then released")
    }

    // MARK: The images leg

    /// The file the host lists that the page draws, and the four it can only name, each with the reason
    /// its chip gives: a thumbnail that is not a picture, one whose header names another size than the
    /// host claims, one over the byte limit of a thumbnail, and a picture of the right size that is cut
    /// short, which the page's own check finds and a decoder would draw as far as it goes.
    private let drawnFile = "sunrise.png"
    private let chipReasons = [
        "notpng.png": "not a PNG",
        "wrongsize.png": "size differs from its claim",
        "toolarge.png": "too large",
        "cut.png": "could not be shown",
    ]

    /// A picture the page drew, named by its file: an image of the page's accessibility tree.
    private func drawn(_ name: String) -> XCUIElement {
        app.images.matching(NSPredicate(format: "label == %@", name)).firstMatch
    }

    /// A text of the page with exactly this label.
    private func text(_ label: String) -> XCUIElement {
        app.staticTexts.matching(NSPredicate(format: "label == %@", label)).firstMatch
    }

    /// A file the page only names: a chip is text of the file's name and the reason, and no image of
    /// that name is on the page.
    private func chip(_ name: String) -> XCUIElement {
        text("\(name), \(chipReasons[name] ?? "no reason")")
    }

    /// The system's browser, which a link of a message opens when it is tapped.
    private var browser: XCUIApplication { XCUIApplication(bundleIdentifier: "com.apple.mobilesafari") }

    /// The phone is paired with a host whose first session was sent five files and whose agent said a
    /// message with a link. It opens that session: the link is there and has opened nothing, the list of
    /// the session's pictures shows the one picture the page could verify as a picture named by its file,
    /// and each of the other four as a chip of its file's name and the reason it is not drawn; and the
    /// link opens the browser only once it is tapped. Run only when the script asks for the images leg
    /// (`KR_PAIRING_LEG=images`), which has the host hold what this needs.
    func testZImagesList() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["KR_PAIRING_LEG"] == "images", "the images leg is not asked for")
        pairWith("direct", valueFile: "host-value.txt", approve: "approve", shot: "first")
        say("PAIRING the phone is paired with the host as an owner device")

        // The host is given the files and the message, and says what it lists for the session.
        askAbout("pictures", "seed")
        XCTAssertNotNil(
            read("pictures-seed.txt").range(of: "^good=sunrise\\.png chips=notpng\\.png,wrongsize\\.png,toolarge\\.png,cut\\.png link=https://127\\.0\\.0\\.1:[0-9]+/guide$", options: .regularExpression),
            "the host did not say it was given the files: \(read("pictures-seed.txt"))")
        askAbout("pictures", "listed")
        XCTAssertEqual(
            read("pictures-listed.txt"), "names=cut.png,notpng.png,sunrise.png,toolarge.png,wrongsize.png presented=5 previews=5 next=none",
            "the host lists other files than it was given")

        // The session, and the message of its agent, whose link has opened nothing.
        openShell(.sessions)
        rowsListed([1, 2], "the host's two sessions")
        openSession(1)
        let link = app.buttons.matching(NSPredicate(format: "label CONTAINS 'the release guide'")).firstMatch
        XCTAssertTrue(link.waitForExistence(timeout: 90), "the agent's message with its link is not in the conversation")
        screenshot("images-message-with-link")
        askAbout("pictures", "link")
        keep("pictures-link.txt", as: "pictures-link-before.txt")
        XCTAssertEqual(read("pictures-link-before.txt"), "connections=0", "the link's service was reached before the link was tapped")
        XCTAssertEqual(app.state, .runningForeground, "the application was not in front before the link was tapped")
        XCTAssertNotEqual(browser.state, .runningForeground, "the browser was in front before the link was tapped")
        say("PAIRING the agent's message shows its link, and nothing opened it: the application stays in front and the link's service has taken no connection")

        // The pictures of the session: one drawn and named by its file, and four chips.
        press("Pictures in this session")
        eventually("the list to show the picture \(drawnFile)", timeout: 90) { drawn(drawnFile).exists }
        eventually("the list to show a chip with its reason for each other file", timeout: 30) { chipReasons.keys.allSatisfy { chip($0).exists } }
        screenshot("images-list")
        XCTAssertTrue(drawn(drawnFile).exists, "the verified thumbnail is not drawn as a picture named by its file")
        XCTAssertFalse(text(drawnFile).exists, "the drawn picture's caption is read as text of its own as well as the picture's name")
        for name in chipReasons.keys {
            XCTAssertFalse(drawn(name).exists, "\(name) is drawn as a picture, though its thumbnail is not one the page may draw")
        }
        let images = app.images.matching(NSPredicate(format: "label IN %@", [drawnFile] + Array(chipReasons.keys))).count
        XCTAssertEqual(images, 1, "the list shows \(images) pictures of the five files, not one")
        say("PAIRING the list of the session's pictures draws the thumbnail it could verify, named by its file and read once")
        say("PAIRING each thumbnail the page could not verify as a picture is a chip of its file's name and the reason, and is not drawn")

        // The link is still untapped, with the pictures listed: the count is read again here, since the
        // first reading was made before the list opened.
        askAbout("pictures", "link")
        keep("pictures-link.txt", as: "pictures-link-before-tap.txt")
        XCTAssertEqual(read("pictures-link-before-tap.txt"), "connections=0", "the link's service was reached while the pictures were listed, before the link was tapped")
        XCTAssertEqual(app.state, .runningForeground, "the application was not in front just before the link was tapped")
        XCTAssertNotEqual(browser.state, .runningForeground, "the browser was in front just before the link was tapped")
        say("PAIRING with the pictures listed and the link still untapped, the application is in front and the browser is not, and the link's service has taken no connection")

        // The link opens only once it is tapped.
        link.tap()
        XCTAssertTrue(browser.wait(for: .runningForeground, timeout: 60), "the browser did not open when the link was tapped")
        screenshot("images-link-opened")
        eventually("the link's service to take the browser's connection", timeout: 60) {
            askAbout("pictures", "link")
            return read("pictures-link.txt").range(of: "^connections=[1-9][0-9]*$", options: .regularExpression) != nil
        }
        say("PAIRING the link opened the browser once it was tapped, and reached the link's service")
    }
}

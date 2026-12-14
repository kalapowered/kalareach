#if !targetEnvironment(simulator)
#error("Simulator only")
#endif
import XCTest

final class SafariReturnTests: XCTestCase {
    @MainActor func testCloseRestoresTheOriginalScreen() throws {
        continueAfterFailure = false
        let app = XCUIApplication()
        let port = try XCTUnwrap(ProcessInfo.processInfo.environment["KR_K4_PORT"])
        XCTAssertNotNil(UInt16(port))
        app.launchArguments = ["-ProbePort", port, "-AppleLanguages", "(en)", "-AppleLocale", "en_US"]
        app.launch()
        let origin = app.staticTexts["origin"]
        let open = app.buttons["open"]
        let choice = app.switches["choice"]
        let confirm = app.buttons["confirm"]
        let status = app.staticTexts["status"]
        let marker = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "K4B-6D17-FA42")).firstMatch
        let close = app.buttons["Close"]
        func capture(_ name: String) {
            let image = XCTAttachment(data: XCUIScreen.main.screenshot().pngRepresentation, uniformTypeIdentifier: "public.png")
            image.name = name + ".png"
            image.lifetime = .keepAlways
            add(image)
        }
        func waitFor(_ condition: () -> Bool) -> Bool {
            let limit = ProcessInfo.processInfo.systemUptime + 20
            repeat {
                RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1))
                if condition() { return true }
            } while ProcessInfo.processInfo.systemUptime < limit
            return false
        }
        XCTAssertTrue(waitFor { app.state == .runningForeground && origin.exists && open.isHittable })
        XCTAssertEqual(choice.value as? String, "0")
        XCTAssertFalse(marker.exists)
        choice.tap()
        XCTAssertEqual(choice.value as? String, "1")
        XCTAssertEqual(status.label, "Ready")
        let originalFrame = origin.frame
        capture("01-original")
        open.tap()
        let pageVisible = waitFor {
            marker.exists && marker.isHittable && close.exists && close.isEnabled && close.isHittable &&
                app.frame.contains(marker.frame) && app.state == .runningForeground
        }
        if !pageVisible {
            capture("failed-page")
            print("K4 foreground \(app.state.rawValue) marker \(marker.exists) Close \(close.exists)")
            print("K4 buttons \(app.buttons.allElementsBoundByIndex.map { $0.label })")
        }
        XCTAssertTrue(pageVisible, "The local page and Close must both be visible")
        XCTAssertFalse(open.exists && open.isHittable)
        XCTAssertEqual(app.buttons.matching(NSPredicate(format: "label == %@", "Close")).count, 1)
        let rect = close.frame
        XCTAssertTrue(app.frame.contains(rect))
        XCTAssertGreaterThanOrEqual(min(rect.width, rect.height), 44)
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 4))
        XCTAssertEqual(app.state, .runningForeground)
        XCTAssertTrue(marker.exists && marker.isHittable && close.exists && close.isEnabled && close.isHittable)
        XCTAssertEqual(close.frame, rect)
        XCTAssertEqual(app.alerts.count + app.sheets.count, 0)
        let point = CGPoint(x: rect.midX, y: rect.midY)
        let centre = close.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        XCTAssertEqual(centre.screenPoint, point)
        capture("02-page")
        print("K4 local page visible. Close frame \(rect) marker \(marker.frame)")
        print("K4 measured centre \(point)")
        centre.tap()
        var sample = 0
        let returned = waitFor {
            sample += 1
            let front = app.state == .runningForeground
            let markerVisible = app.descendants(matching: .any)
                .matching(NSPredicate(format: "label == %@", "K4B-6D17-FA42")).count
            let closeCount = app.buttons.matching(NSPredicate(format: "label == %@", "Close")).count
            let original = origin.exists
            let interactive = open.exists && open.isHittable && confirm.exists && confirm.isHittable
            if [1, 6, 24].contains(sample) {
                print("K4 sample \(sample) front \(front) marker \(markerVisible) close \(closeCount) original \(original) interactive \(interactive)")
                print("K4 buttons \(app.buttons.allElementsBoundByIndex.map { $0.label }) sheets \(app.sheets.count) alerts \(app.alerts.count)")
                if sample == 6 { capture("after-close") }
            }
            return front && markerVisible == 0 && closeCount == 0 && original && interactive
        }
        if !returned {
            capture("failed-return")
            print("K4 final hierarchy \(app.debugDescription)")
        }
        XCTAssertTrue(returned, "Close did not restore the original screen")
        XCTAssertEqual(choice.value as? String, "1")
        XCTAssertEqual(status.label, "Ready")
        XCTAssertEqual(originalFrame, origin.frame)
        confirm.tap()
        XCTAssertTrue(waitFor { status.label == "Returned once" })
        XCTAssertEqual(choice.value as? String, "1")
        capture("03-returned")
        print("K4 Close returned to the original foreground screen with the same selection")
    }
}

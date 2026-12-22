import XCTest

/// Screenshots every Record proposal on the Studio sample, in portrait and landscape.
@MainActor final class RecordProposalsUITests: XCTestCase {
  private static let proposals = ["monitor", "javity", "janker", "cojex"]

  override func setUp() {
    continueAfterFailure = true
  }

  override func tearDown() {
    XCUIDevice.shared.orientation = .portrait
  }

  private func capture(_ name: String) {
    let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
    attachment.name = "RecordProposal-" + name
    attachment.lifetime = .keepAlways
    add(attachment)
  }

  private func launchRecord(_ proposal: String, extra: [String] = []) -> XCUIApplication {
    XCUIDevice.shared.orientation = .portrait
    let app = XCUIApplication()
    app.launchArguments = ["-Studio", "success", "-RecordProposal", proposal, "-RecordFullScreen", "NO"] + extra
    app.launch()
    let tab = app.tabBars.buttons["Record"].firstMatch
    XCTAssertTrue(tab.waitForExistence(timeout: 10))
    tab.tap()
    XCTAssertTrue(app.buttons["record.proposal"].firstMatch.waitForExistence(timeout: 5))
    return app
  }

  private func rotate(_ orientation: UIDeviceOrientation) {
    XCUIDevice.shared.orientation = orientation
    sleep(2)
  }

  func testEveryProposal() {
    for proposal in Self.proposals {
      _ = launchRecord(proposal)
      sleep(2)
      capture("\(proposal)-portrait")
      rotate(.landscapeLeft)
      capture("\(proposal)-landscape")
    }
  }

  func testSwitcher() {
    let app = launchRecord("janker")
    app.buttons["record.proposal"].firstMatch.tap()
    let monitor = app.buttons["Monitor"].firstMatch
    XCTAssertTrue(monitor.waitForExistence(timeout: 5))
    capture("switcher-menu")
    monitor.tap()
    XCTAssertTrue(app.buttons["record.movie"].firstMatch.waitForExistence(timeout: 5))
  }

  func testJanker() {
    let photo = ["-JankerRecordMode", "photo", "-JankerGrid", "NO"]
    var app = launchRecord("janker", extra: photo)
    XCTAssertTrue(app.buttons["janker.shutter"].waitForExistence(timeout: 5))
    sleep(2)

    // A camera value chooses what the ring turns; a tap on the ring's right half steps it up.
    let shutterSpeed = app.buttons["janker.value.shutter"]
    shutterSpeed.tap()
    XCTAssertTrue(shutterSpeed.isSelected)
    let ring = app.descendants(matching: .any)["janker.ring"].firstMatch
    ring.coordinate(withNormalizedOffset: CGVector(dx: 0.94, dy: 0.5)).tap()
    XCTAssertTrue(shutterSpeed.wait(for: \.label, toEqual: "Shutter 1/500", timeout: 5))
    // Turning the ring a quarter clockwise steps it on.
    let start = ring.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.04))
    start.press(forDuration: 0.05, thenDragTo: ring.coordinate(withNormalizedOffset: CGVector(dx: 0.96, dy: 0.5)))
    XCTAssertNotEqual(shutterSpeed.label, "Shutter 1/500")
    capture("janker-photo-dial-portrait")
    app.buttons["record.fullScreen"].tap()
    sleep(1)
    capture("janker-photo-fullscreen-portrait")
    app.buttons["record.fullScreen"].tap()
    rotate(.landscapeLeft)
    capture("janker-photo-dial-landscape")

    // The Q menu sets film simulation and self-timer from the camera's own values.
    app = launchRecord("janker", extra: photo)
    let quick = app.buttons["janker.quick"]
    XCTAssertTrue(quick.waitForExistence(timeout: 5))
    quick.tap()
    XCTAssertTrue(app.descendants(matching: .any)["janker.quickMenu"].firstMatch.waitForExistence(timeout: 5))
    app.buttons["janker.quick.film"].tap()
    app.buttons["janker.option.CLASSIC CHROME"].tap()
    XCTAssertTrue(app.buttons["janker.film"].label.contains("CLASSIC CHROME"))
    // With Q open the ring turns the selected setting: one step back from CLASSIC CHROME.
    let quickRing = app.descendants(matching: .any)["janker.ring"].firstMatch
    quickRing.coordinate(withNormalizedOffset: CGVector(dx: 0.06, dy: 0.5)).tap()
    XCTAssertFalse(app.buttons["janker.film"].label.contains("CLASSIC CHROME"))
    quickRing.coordinate(withNormalizedOffset: CGVector(dx: 0.94, dy: 0.5)).tap()
    XCTAssertTrue(app.buttons["janker.film"].label.contains("CLASSIC CHROME"))
    app.buttons["janker.quick.timer"].tap()
    app.buttons["janker.option.10 Sec"].tap()
    XCTAssertEqual(app.buttons["janker.shutter"].value as? String, "Self-timer 10 sec")
    sleep(1)
    capture("janker-quick-portrait")
    rotate(.landscapeLeft)
    capture("janker-quick-landscape")
    quick.tap()
    sleep(1)
    capture("janker-film-landscape")
    rotate(.portrait)
    capture("janker-film-portrait")

    let video = [
      "-JankerRecordMode", "video", "-JankerVideoPeaking", "YES", "-JankerVideoZebras", "YES",
      "-JankerGrid", "YES",
    ]
    app = launchRecord("janker", extra: video)
    XCTAssertTrue(app.descendants(matching: .any)["janker.scope.waveform"].firstMatch.waitForExistence(timeout: 5))
    sleep(2)
    capture("janker-video-portrait")
    app.buttons["janker.shutter"].tap()
    XCTAssertTrue(app.buttons["Stop Recording"].waitForExistence(timeout: 5))
    sleep(2)
    capture("janker-video-recording-portrait")
    rotate(.landscapeLeft)
    capture("janker-video-recording-landscape")
    app.buttons["janker.shutter"].tap()
  }
}

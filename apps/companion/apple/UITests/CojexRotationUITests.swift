import UIKit
import XCTest

@MainActor final class CojexRotationUITests: XCTestCase {
  func testRecallTargetsWhileRecording() throws {
    let device = XCUIDevice.shared
    device.orientation = .portrait
    defer { device.orientation = .portrait }
    let app = XCUIApplication()
    app.launchArguments = ["-Studio", "success", "-RecordProposal", "cojex"]
    app.launch()
    let record = app.tabBars.buttons["Record"].firstMatch
    XCTAssertTrue(record.waitForExistence(timeout: 10))
    record.tap()
    let finder = app.descendants(matching: .any)["record.viewfinder"].firstMatch
    XCTAssertTrue(finder.waitForExistence(timeout: 5))
    let a = app.buttons["record.target.A"]
    let b = app.buttons["record.target.B"]
    let color = app.buttons["record.cojex.falseColor"]
    color.tap()
    XCTAssertTrue(color.isSelected)
    color.tap()
    XCTAssertFalse(color.isSelected)
    a.tap()
    finder.coordinate(withNormalizedOffset: CGVector(dx: 0.25, dy: 0.5)).tap()
    XCTAssertEqual(a.value as? String, "4, 4")
    b.tap()
    finder.coordinate(withNormalizedOffset: CGVector(dx: 0.75, dy: 0.5)).tap()
    XCTAssertEqual(b.value as? String, "10, 4")
    XCTAssertTrue(b.isSelected)
    device.orientation = .landscapeLeft
    XCTAssertTrue(a.wait(for: \.isHittable, toEqual: true, timeout: 5))
    let movie = app.buttons["record.movie"]
    movie.tap()
    XCTAssertTrue(movie.wait(for: \.label, toEqual: "Stop recording", timeout: 5))
    a.tap()
    XCTAssertTrue(a.isSelected)
    XCTAssertFalse(b.isSelected)
    app.buttons["record.cojex.unlock"].tap()
    XCTAssertFalse(a.isSelected)
    b.tap()
    XCTAssertTrue(b.isSelected)
    XCTAssertEqual(b.value as? String, "10, 4")
    movie.tap()
    XCTAssertTrue(movie.wait(for: \.label, toEqual: "Record video", timeout: 5))
  }

  func testStudioPictureSurvivesRotation() async throws {
    let device = XCUIDevice.shared
    device.orientation = .portrait
    defer { device.orientation = .portrait }

    let app = XCUIApplication()
    app.launchArguments = ["-Studio", "success", "-RecordProposal", "cojex"]
    app.launch()
    let record = app.tabBars.buttons["Record"].firstMatch
    XCTAssertTrue(record.waitForExistence(timeout: 10))
    record.tap()
    let finder = app.descendants(matching: .any)["record.viewfinder"].firstMatch
    XCTAssertTrue(finder.waitForExistence(timeout: 5))

    for orientation in [UIDeviceOrientation.portrait, .landscapeLeft, .portrait] {
      device.orientation = orientation
      let deadline = ContinuousClock.now + .seconds(5)
      var visible = false
      repeat {
        try await Task.sleep(for: .milliseconds(200))
        let frame = app.frame
        guard (frame.width > frame.height) == orientation.isLandscape,
              finder.exists, !finder.frame.isEmpty else { continue }
        visible = Self.hasScene(finder.screenshot().image)
      } while !visible && ContinuousClock.now < deadline
      XCTAssertTrue(visible, "Missing Studio picture after rotating to \(orientation)")
      // The Gijón Studio source is 1536 × 1024. No header, rail or safe-area
      // inset should reduce the aspect-fit rectangle, even mid-rotation.
      let display = app.frame
      let width = min(display.width, display.height * 1.5)
      XCTAssertEqual(finder.frame.width, width, accuracy: 1)
      XCTAssertEqual(finder.frame.height, width / 1.5, accuracy: 1)
      XCTAssertEqual(finder.frame.midX, display.midX, accuracy: 1)
      if orientation.isLandscape {
        XCTAssertEqual(finder.frame.midY, display.midY, accuracy: 1)
      }
      let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
      shot.name = "Cojex-\(orientation.isLandscape ? "landscape" : "portrait")"
      shot.lifetime = .keepAlways
      add(shot)
    }
  }

  // The focus marks still draw on a black Metal surface. The Studio scene has a
  // bright sky across much of the frame, well beyond those few overlay pixels.
  private static func hasScene(_ image: UIImage) -> Bool {
    guard let source = image.cgImage,
          let gray = CGContext(data: nil, width: 16, height: 16, bitsPerComponent: 8,
                               bytesPerRow: 16, space: CGColorSpaceCreateDeviceGray(),
                               bitmapInfo: CGImageAlphaInfo.none.rawValue),
          let data = gray.data else { return false }
    gray.draw(source, in: CGRect(x: 0, y: 0, width: 16, height: 16))
    let pixels = UnsafeBufferPointer(start: data.assumingMemoryBound(to: UInt8.self), count: 256)
    return pixels.filter { $0 > 80 }.count > pixels.count / 5
  }
}

import Foundation
import XCTest

@testable import FujiMod

@MainActor final class ImageCapturePTPTests: XCTestCase {
  private func response(_ command: Data, code: UInt8 = 1) -> Data {
    Data([12, 0, 0, 0, 3, 0, code, 0x20]) + command[8..<12]
  }

  func testAttachedSessionAndIndependentEvent() async throws {
    var ids = [UInt8]()
    let camera = ImageCapturePTP(nextID: 7) { command, payload, complete in
      XCTAssertNil(payload)
      ids.append(command[8])
      if command[8] == 7 {
        XCTAssertEqual(command, Data([12, 0, 0, 0, 1, 0, 4, 0x10, 7, 0, 0, 0]))
        complete(Data([1, 0, 0, 0, 2, 0, 1, 0]), self.response(command), nil)
      } else {
        XCTAssertEqual(command, Data([24, 0, 0, 0, 1, 0, 0x1b, 0x10, 8, 0, 0, 0,
                                     5, 0, 0, 0, 9, 0, 0, 0, 3, 0, 0, 0]))
        complete(Data([7, 6, 5]), self.response(command), nil)
      }
      complete(Data(), Data(), ImageCapturePTP.Failure.invalidReply)
    }
    let stores = try await camera.storage()
    XCTAssertEqual(stores, [0x10002])
    camera.receive(event: Data([1, 2]))
    camera.receive(event: Data([16, 0, 0, 0, 4, 0, 2, 0x40, 7, 0, 0, 0, 5, 0, 0, 0]))
    let part = try await camera.read(handle: 5, offset: 9, length: 3)
    XCTAssertEqual(part, Data([7, 6, 5]))
    XCTAssertEqual(ids, [7, 8])
    camera.disconnect()
    var events = [ImageCapturePTP.Event]()
    for await event in camera.events { events.append(event) }
    XCTAssertEqual(events.count, 1)
    XCTAssertEqual(events.first?.code, 0x4002)
    XCTAssertEqual(events.first?.transaction, 7)
    XCTAssertEqual(events.first?.params, [5])
  }

  func testRefusedPreviewReturnsPriority() async {
    var writes = [Data]()
    var priority: UInt8 = 1
    let camera = ImageCapturePTP(nextID: 1) { command, payload, complete in
      switch command[6] {
      case 0x15:
        let mode = command[12] == 0x6e
        complete(Data([mode ? 5 : priority, 0]), self.response(command), nil)
      case 0x16:
        XCTAssertEqual(command[12..<16], Data([7, 0xd2, 0, 0]))
        guard let payload, let value = payload.first else { XCTFail(); return }
        writes.append(payload)
        priority = value
        complete(Data(), self.response(command), nil)
      case 0x1c:
        complete(Data(), self.response(command, code: 5), nil)
      default:
        XCTFail("Unexpected operation \(command[6])")
        complete(Data(), Data(), ImageCapturePTP.Failure.invalidReply)
      }
    }
    do { _ = try await camera.tetherPreview(); XCTFail() }
    catch { XCTAssertTrue(String(describing: error).contains("0x2005")) }
    XCTAssertEqual(writes, [Data([2, 0]), Data([1, 0])])
  }

  func testRAWDevelopmentSavesBeforeAcknowledgment() async throws {
    let destination = URL.temporaryDirectory.appending(path: UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: destination) }
    let raf = Data("FUJIFILMCCD-RAW ".utf8) + Data(repeating: 3, count: 512)
    let jpeg = Data([0xff, 0xd8, 0xff, 0xd9])
    var profile = Data(repeating: 0, count: 0x201 + 4 * 32)
    profile[0] = 32
    var started = false
    var acknowledged = false
    let camera = ImageCapturePTP(nextID: 2) { command, payload, complete in
      var data = Data()
      switch UInt16(command[6]) | UInt16(command[7]) << 8 {
      case 0x1001:
        // Empty operations and events, two RAW properties, no format lists.
        data = Data(repeating: 0, count: 19)
        data += Data([2, 0, 0, 0, 0x83, 0xd1, 0x85, 0xd1])
        data += Data(repeating: 0, count: 8)
        for word in ["FUJIFILM", "X-T5", "1.00"] {
          data.append(UInt8(word.utf16.count + 1))
          data += word.data(using: .utf16LittleEndian)!
          data += Data([0, 0])
        }
      case 0x1015:
        data = command[12] == 0x6e ? Data([6]) : profile
      case 0x900c:
        XCTAssertEqual(payload?[4], 2)
        XCTAssertEqual(payload?[5], 0xf8)
      case 0x900d:
        XCTAssertEqual(payload, raf)
      case 0x1016 where command[12] == 0x85:
        if let payload { profile = payload }
      case 0x1016:
        XCTAssertEqual(command[12], 0x83)
        XCTAssertEqual(payload, Data([1, 0]))
        started = true
      case 0x1007:
        data = started ? Data([1, 0, 0, 0, 4, 0, 0, 0]) : Data([0, 0, 0, 0])
      case 0x1009:
        XCTAssertEqual(command[12], 4)
        data = jpeg
      case 0x100b:
        XCTAssertEqual(command[12], 4)
        XCTAssertEqual(try? Data(contentsOf: destination), jpeg)
        acknowledged = true
      default: XCTFail("Unexpected RAW command")
      }
      complete(data, self.response(command), nil)
    }
    let saved = try await camera.develop(raf: raf, settingsJSON: Data("{}".utf8), destination: destination)
    XCTAssertEqual(saved.format, "JPEG")
    XCTAssertEqual(saved.bytes, jpeg.count)
    XCTAssertTrue(acknowledged)
  }

  func testRejectOversizeReplyBeforePassingItToRust() async {
    let camera = ImageCapturePTP(nextID: 1) { command, _, complete in
      complete(Data(count: (4 << 20) + 1), self.response(command), nil)
    }
    do { _ = try await camera.thumbnail(handle: 123); XCTFail() }
    catch { XCTAssertEqual(error as? ImageCapturePTP.Failure, .invalidReply) }
  }

  func testCancelPendingCommand() async {
    let started = expectation(description: "Submitted")
    let camera = ImageCapturePTP(nextID: 1, timeout: 3) { _, _, _ in started.fulfill() }
    let task = Task { try await camera.storage() }
    await fulfillment(of: [started], timeout: 1)
    task.cancel()
    do { _ = try await task.value; XCTFail() }
    catch { XCTAssertEqual(error as? ImageCapturePTP.Failure, .disconnected) }
  }

  func testWrongTransactionRetiresSession() async {
    var attempts = 0
    let camera = ImageCapturePTP(nextID: 4) { command, _, complete in
      attempts += 1
      var response = self.response(command)
      response[8] = 3
      complete(Data([1]), response, nil)
    }
    do { _ = try await camera.thumbnail(handle: 1); XCTFail() }
    catch { XCTAssertTrue(String(describing: error).contains("unexpected managed response")) }
    do { _ = try await camera.storage(); XCTFail() }
    catch { XCTAssertEqual(error as? ImageCapturePTP.Failure, .disconnected) }
    XCTAssertEqual(attempts, 1)
  }

  func testTimeoutAndLateCompletion() async {
    var late: ImageCapturePTP.Completion?
    let camera = ImageCapturePTP(nextID: 1, timeout: 0.2) { _, _, complete in late = complete }
    do { _ = try await camera.identify(); XCTFail() }
    catch { XCTAssertEqual(error as? ImageCapturePTP.Failure, .timeout) }
    XCTAssertNotNil(late)
    late?(Data(), Data(), nil)
    do { _ = try await camera.storage(); XCTFail() }
    catch { XCTAssertEqual(error as? ImageCapturePTP.Failure, .disconnected) }
  }

  func testRemovalWakesPendingCommand() async {
    let started = expectation(description: "Submitted")
    let camera = ImageCapturePTP(nextID: 1, timeout: 3) { _, _, _ in started.fulfill() }
    let task = Task { try await camera.storage() }
    await fulfillment(of: [started], timeout: 1)
    camera.disconnect()
    do { _ = try await task.value; XCTFail() }
    catch { XCTAssertEqual(error as? ImageCapturePTP.Failure, .disconnected) }
  }

  #if os(iOS) && !targetEnvironment(simulator)
  func testAttachedX70() async throws {
    try XCTSkipUnless(ProcessInfo.processInfo.environment["COMPANION_TEST_X70_USB"] == "1")
    let connection = ImageCaptureConnection()
    defer { connection.close() }
    let camera = try await connection.open(nextID: 1)
    let device = try await camera.identify()
    XCTAssertEqual(device.manufacturer.uppercased(), "FUJIFILM")
    XCTAssertTrue(device.model.uppercased().contains("X70"))
  }
  #endif
}

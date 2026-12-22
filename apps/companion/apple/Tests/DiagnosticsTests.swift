import UIKit
import XCTest

@testable import FujiMod

@MainActor final class DiagnosticsTests: XCTestCase {
  func testRejectedUploadIsPreservedAndRetriedIndependently() throws {
    let rejected = Diagnostics.Record(id: "a", t: 1, build: 27, source: "sim", event: "Connect.failure",
                                      fields: ["code": -42], message: "Shortcut failed")
    let next = Diagnostics.Record(id: "b", t: 2, build: 27, source: "sim", event: "idle.Probe",
                                  fields: ["report_adc_start": 601])
    var pending = [rejected, next]
    Diagnostics.finish(&pending, batch: [rejected, next], status: 400, now: 10)
    XCTAssertEqual(pending.count, 2)
    Diagnostics.finish(&pending, batch: [rejected], status: 400, now: 20)
    let disk = try JSONEncoder().encode(pending)
    pending = try JSONDecoder().decode([Diagnostics.Record].self, from: disk)
    XCTAssertEqual(pending.filter { ($0.retryAfter ?? 0) <= 30 }.map(\.id), ["b"])
    Diagnostics.finish(&pending, batch: [next], status: 204, now: 40)
    XCTAssertEqual(pending.first?.retryAfter, 60_020)
    let fields = try XCTUnwrap(pending.first?.wire["fields"] as? [String: Any])
    XCTAssertEqual(fields["message"] as? String, "Shortcut failed")
    XCTAssertEqual(fields["code"] as? Int, -42)
    Diagnostics.finish(&pending, batch: [rejected], status: 503, now: 60_021)
    XCTAssertEqual(pending.count, 1)
    Diagnostics.finish(&pending, batch: [rejected], status: 204, now: 65_000)
    XCTAssertTrue(pending.isEmpty)
    XCTAssertEqual(Diagnostics.failureMessage(status: 400, data: Data("Invalid event".utf8), error: nil),
                   "HTTP 400 · Invalid event")
  }

  func testIdleProbeIsSavedLocallyWithPhoneBatteryFields() async throws {
    let recordedAt = Int64(Date().timeIntervalSince1970 * 1000)
    Diagnostics.shared.record("idle.Probe", ["record": 17], at: recordedAt)

    for _ in 0..<40 {
      if let row = ConnectionLog.shared.history.first(where: { $0.signal.timeMs == recordedAt }) {
        XCTAssertEqual(row.signal.event, "receiver.idle.Probe")
        XCTAssertEqual(row.fields["record"], 17)
        XCTAssertNotNil(row.fields["phoneBatteryPermille"])
        XCTAssertNotNil(row.fields["phoneChargeState"])
        XCTAssertEqual(row.fields["phoneBatteryElapsedMs"], -1)
        return
      }
      try await Task.sleep(for: .milliseconds(25))
    }
    XCTFail("Idle probe was not added to the local connection log")
  }

  func testPhoneStateRecordsOnlyChanges() throws {
    // The simulator reads real interfaces; a read failure would throw.
    let interfaces = try PhoneState.interfaces()
    XCTAssertGreaterThanOrEqual(interfaces.bridges, 0)
    var records = [(String, [String: Int], String?)]()
    let monitor = PhoneStateMonitor(record: { records.append(($0, $1, $2)) })
    monitor.start()
    defer { monitor.stop() }
    XCTAssertEqual(records.count, 1)
    XCTAssertEqual(records[0].0, "phone.State")
    XCTAssertEqual(Set(records[0].1.keys),
      ["hosting", "bridges", "protectedData", "batteryPermille", "batteryState", "lowPower", "thermal",
       "appState"])
    XCTAssertEqual(records[0].1["thermal"], ProcessInfo.processInfo.thermalState.rawValue)
    NotificationCenter.default.post(name: ProcessInfo.thermalStateDidChangeNotification, object: nil)
    XCTAssertEqual(records.count, 1)
    XCTAssertNil(records[0].2)
    NotificationCenter.default.post(name: UIDevice.batteryLevelDidChangeNotification, object: nil)
    XCTAssertEqual(records.count, 1)
    NotificationCenter.default.post(name: UIApplication.protectedDataWillBecomeUnavailableNotification, object: nil)
    XCTAssertEqual(records.count, 2)
    XCTAssertEqual(records[1].1["protectedData"], 0)
  }
}
